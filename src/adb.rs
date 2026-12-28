use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SERVER_JAR_BYTES: &[u8] = include_bytes!("../assets/droidagent-server.jar");
pub const REMOTE_JAR_PATH: &str = "/data/local/tmp/droidagent-server.jar";

#[derive(Debug, Clone, Serialize)]
pub struct DeviceEntry {
    pub serial: String,
    pub state: String,
    pub kind: String,
    pub model: String,
    pub product: String,
}

pub fn find_adb() -> Result<PathBuf> {
    if let Ok(p) = env::var("ADB_PATH") {
        let pb = PathBuf::from(&p);
        if pb.is_file() {
            return Ok(pb);
        }
    }
    let exe_name = if cfg!(windows) { "adb.exe" } else { "adb" };
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join(exe_name);
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    let mut candidates = Vec::new();
    if let Ok(local) = env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("Android")
                .join("Sdk")
                .join("platform-tools")
                .join(exe_name),
        );
    }
    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(sdk) = env::var(env_key) {
            candidates.push(PathBuf::from(sdk).join("platform-tools").join(exe_name));
        }
    }
    if let Ok(home) = env::var("HOME") {
        candidates.push(
            PathBuf::from(&home)
                .join("Android/Sdk/platform-tools")
                .join(exe_name),
        );
        candidates.push(
            PathBuf::from(&home)
                .join("Library/Android/sdk/platform-tools")
                .join(exe_name),
        );
    }
    for c in candidates {
        if c.is_file() {
            return Ok(c);
        }
    }
    Err(anyhow!(
        "adb not found. Install Android SDK platform-tools or set ADB_PATH."
    ))
}

pub fn list_devices(adb: &Path) -> Result<Vec<DeviceEntry>> {
    let out = Command::new(adb)
        .args(["devices", "-l"])
        .stdin(Stdio::null())
        .output()
        .context("failed to run adb devices -l")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut res = Vec::new();
    for line in text.lines().skip(1) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let serial = parts[0].to_string();
        let state = parts[1].to_string();
        let mut model = String::new();
        let mut product = String::new();
        for tok in &parts[2..] {
            if let Some((k, v)) = tok.split_once(':') {
                match k {
                    "model" => model = v.to_string(),
                    "product" => product = v.to_string(),
                    _ => {}
                }
            }
        }
        let kind = if serial.starts_with("emulator-") {
            "emulator"
        } else if serial.contains(':') {
            "wifi"
        } else {
            "usb"
        }
        .to_string();
        res.push(DeviceEntry {
            serial,
            state,
            kind,
            model,
            product,
        });
    }
    Ok(res)
}

pub fn pick_free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

pub struct ServerSession {
    pub adb: PathBuf,
    pub serial: String,
    pub model: String,
    pub video_port: u16,
    pub ctrl_port: u16,
    pub display_id: u32,
    pub width: u32,
    pub height: u32,
    child: Mutex<Option<Child>>,
}

impl ServerSession {
    pub fn start(
        requested_serial: Option<&str>,
        display_id: u32,
        max_size: u32,
        bit_rate: u32,
        max_fps: u32,
    ) -> Result<Self> {
        let adb = find_adb()?;
        let devs = list_devices(&adb)?;
        let (serial, model) = match requested_serial {
            Some(s) if !s.is_empty() => {
                let m = devs
                    .iter()
                    .find(|d| d.serial == s)
                    .map(|d| d.model.replace('_', "-"))
                    .unwrap_or_default();
                (s.to_string(), m)
            }
            _ => devs
                .into_iter()
                .find(|d| d.state == "device")
                .map(|d| (d.serial, d.model.replace('_', "-")))
                .ok_or_else(|| anyhow!("No authorized Android device or emulator found."))?,
        };

        // Clean up any orphaned previous droidagent server so UiAutomation slot is free
        let _ = Command::new(&adb)
            .args(["-s", &serial, "shell", "pkill -f dev.droidagent.Main 2>/dev/null || true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        // Write embedded 23 KB server JAR to temp file & push to device
        let tmp_jar = env::temp_dir().join("droidagent-server.jar");
        fs::write(&tmp_jar, SERVER_JAR_BYTES).context("failed to stage droidagent-server.jar")?;

        let push_status = Command::new(&adb)
            .args(["-s", &serial, "push"])
            .arg(&tmp_jar)
            .arg(REMOTE_JAR_PATH)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .context("failed to run adb push")?;
        if !push_status.status.success() {
            return Err(anyhow!(
                "adb push failed: {}",
                String::from_utf8_lossy(&push_status.stderr)
            ));
        }

        let tag = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            % 1_000_000;
        let video_sock = format!("da_v_{tag}");
        let ctrl_sock = format!("da_c_{tag}");
        let video_port = pick_free_port()?;
        let ctrl_port = pick_free_port()?;

        let mut child = Command::new(&adb)
            .args([
                "-s",
                &serial,
                "shell",
                "-n",
                &format!("CLASSPATH={REMOTE_JAR_PATH}"),
                "app_process",
                "/",
                "dev.droidagent.Main",
                &format!("--video-socket={video_sock}"),
                &format!("--ctrl-socket={ctrl_sock}"),
                &format!("--display-id={display_id}"),
                &format!("--max-size={max_size}"),
                &format!("--bit-rate={bit_rate}"),
                &format!("--max-fps={max_fps}"),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("failed to launch droidagent-server via app_process")?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to capture server stdout"))?;
        let mut reader = BufReader::new(stdout);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut width = 1080u32;
        let mut height = 2340u32;
        let mut ready = false;
        let mut recent = Vec::new();

        while Instant::now() < deadline {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        recent.push(trimmed.to_string());
                    }
                    if trimmed.contains("DROIDAGENT_READY") {
                        for tok in trimmed.split_whitespace() {
                            if let Some(v) = tok.strip_prefix("width=") {
                                width = v.parse().unwrap_or(width);
                            } else if let Some(v) = tok.strip_prefix("height=") {
                                height = v.parse().unwrap_or(height);
                            }
                        }
                        ready = true;
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        if !ready {
            let _ = child.kill();
            return Err(anyhow!(
                "droidagent-server failed to start:\n{}",
                recent.join("\n")
            ));
        }

        // Drain remaining stdout in a background thread so server never blocks on pipe buffer
        std::thread::spawn(move || {
            let mut sink = String::new();
            while reader.read_line(&mut sink).unwrap_or(0) > 0 {
                sink.clear();
            }
        });

        for (port, sock) in [(video_port, &video_sock), (ctrl_port, &ctrl_sock)] {
            let fwd = Command::new(&adb)
                .args([
                    "-s",
                    &serial,
                    "forward",
                    &format!("tcp:{port}"),
                    &format!("localabstract:{sock}"),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()?;
            if !fwd.status.success() {
                let _ = child.kill();
                return Err(anyhow!(
                    "adb forward failed: {}",
                    String::from_utf8_lossy(&fwd.stderr)
                ));
            }
        }

        Ok(Self {
            adb,
            serial,
            model,
            video_port,
            ctrl_port,
            display_id,
            width,
            height,
            child: Mutex::new(Some(child)),
        })
    }

    pub fn force_cleanup(&self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        for port in [self.video_port, self.ctrl_port] {
            let _ = Command::new(&self.adb)
                .args(["-s", &self.serial, "forward", "--remove", &format!("tcp:{port}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    pub fn launch_app(&self, package: &str) -> bool {
        Command::new(&self.adb)
            .args([
                "-s",
                &self.serial,
                "shell",
                "monkey",
                "-p",
                package,
                "-c",
                "android.intent.category.LAUNCHER",
                "1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Push a local video or image onto the device (default `/sdcard/DCIM/droidagent/`),
    /// refresh its mtime so it sorts first in gallery pickers, and trigger media scanner.
    pub fn push_media(
        &self,
        local_path: &Path,
        remote_dir: &str,
        scan: bool,
    ) -> Result<serde_json::Value> {
        self.push_media_with_progress(local_path, remote_dir, scan, |_, _| {})
    }

    /// Push media with live byte-accurate progress callback `(fraction 0.0..=1.0, stage_label)`.
    pub fn push_media_with_progress<F>(
        &self,
        local_path: &Path,
        remote_dir: &str,
        scan: bool,
        on_progress: F,
    ) -> Result<serde_json::Value>
    where
        F: Fn(f32, &str),
    {
        if !local_path.is_file() {
            return Err(anyhow!("Local file not found: {}", local_path.display()));
        }
        let file_name = local_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("Invalid UTF-8 file name"))?;
        let clean_name: String = file_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let clean_dir = remote_dir.trim_end_matches('/');
        if !clean_dir.starts_with("/sdcard/") && !clean_dir.starts_with("/storage/") {
            return Err(anyhow!(
                "remote_dir must be under /sdcard/ or /storage/ (got {clean_dir})"
            ));
        }
        let remote_path = format!("{clean_dir}/{clean_name}");
        let meta_len = fs::metadata(local_path).map(|m| m.len()).unwrap_or(0);

        on_progress(0.03, "Preparing folder...");
        let _ = Command::new(&self.adb)
            .args(["-s", &self.serial, "shell", "mkdir", "-p", clean_dir])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        on_progress(0.06, "Uploading to phone...");
        let mut child = Command::new(&self.adb)
            .args(["-s", &self.serial, "push"])
            .arg(local_path)
            .arg(&remote_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("failed to run adb push")?;

        // Poll remote byte count while adb push streams so UI gets true 0..94% progress
        let mut last_frac = 0.06_f32;
        loop {
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    let mut err_buf = String::new();
                    if let Some(mut se) = child.stderr.take() {
                        use std::io::Read;
                        let _ = se.read_to_string(&mut err_buf);
                    }
                    return Err(anyhow!("adb push failed: {}", err_buf.trim()));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(110));
            if meta_len > 0 {
                if let Ok(out) = Command::new(&self.adb)
                    .args(["-s", &self.serial, "shell", &format!("stat -c %s '{remote_path}' 2>/dev/null")])
                    .stdin(Stdio::null())
                    .output()
                {
                    let cur: u64 = String::from_utf8_lossy(&out.stdout)
                        .trim()
                        .parse()
                        .unwrap_or(0);
                    if cur > 0 {
                        let frac = (cur as f32 / meta_len as f32).clamp(last_frac, 0.94);
                        last_frac = frac;
                        on_progress(frac, "Uploading to phone...");
                    }
                }
            }
        }

        // Touch file so gallery apps (TikTok / Instagram / Photos) list it at the very top
        on_progress(0.96, "Scanning gallery...");
        let _ = Command::new(&self.adb)
            .args(["-s", &self.serial, "shell", &format!("touch '{remote_path}'")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        let mut scanned = false;
        if scan {
            let bc = Command::new(&self.adb)
                .args([
                    "-s",
                    &self.serial,
                    "shell",
                    "am",
                    "broadcast",
                    "-a",
                    "android.intent.action.MEDIA_SCANNER_SCAN_FILE",
                    "-d",
                    &format!("file://{remote_path}"),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            scanned = bc.map(|s| s.success()).unwrap_or(false);
        }

        on_progress(1.0, "Saved to Gallery");
        Ok(serde_json::json!({
            "ok": true,
            "local_path": local_path.display().to_string(),
            "remote_path": remote_path,
            "bytes": meta_len,
            "scanned": scanned,
        }))
    }

    /// Query screen wakefulness + battery info, wake the display, and optionally keep USB awake.
    pub fn wake_screen(&self, stay_awake: bool) -> Result<(bool, bool, Option<u32>, Option<f32>)> {
        let state_out = Command::new(&self.adb)
            .args([
                "-s",
                &self.serial,
                "shell",
                "dumpsys power | grep -m1 -E 'mWakefulness=|Display Power:'; dumpsys battery | grep -E 'level:|temperature:' | head -n 4",
            ])
            .stdin(Stdio::null())
            .output()
            .context("failed to query device power state")?;
        let text = String::from_utf8_lossy(&state_out.stdout);
        let was_awake = text.contains("mWakefulness=Awake") || text.contains("state=ON");

        let mut battery_pct: Option<u32> = None;
        let mut battery_temp_c: Option<f32> = None;
        for line in text.lines() {
            let t = line.trim();
            if let Some(v) = t.strip_prefix("level:") {
                battery_pct = v.trim().parse().ok();
            } else if let Some(v) = t.strip_prefix("temperature:") {
                battery_temp_c = v.trim().parse::<f32>().ok().map(|raw| (raw / 10.0 * 10.0).round() / 10.0);
            }
        }

        if !was_awake {
            let _ = Command::new(&self.adb)
                .args(["-s", &self.serial, "shell", "input", "keyevent", "224"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if stay_awake {
            let _ = Command::new(&self.adb)
                .args(["-s", &self.serial, "shell", "svc", "power", "stayon", "usb"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }

        let after_out = Command::new(&self.adb)
            .args([
                "-s",
                &self.serial,
                "shell",
                "dumpsys power | grep -m1 -E 'mWakefulness=|Display Power:'",
            ])
            .stdin(Stdio::null())
            .output()
            .ok();
        let awake = after_out
            .map(|o| {
                let s = String::from_utf8_lossy(&o.stdout);
                s.contains("mWakefulness=Awake") || s.contains("state=ON")
            })
            .unwrap_or(true);

        Ok((was_awake, awake, battery_pct, battery_temp_c))
    }

    /// List installed Android packages (user apps by default, optionally filtered by substring).
    pub fn list_apps(&self, query: Option<&str>, include_system: bool) -> Result<Vec<String>> {
        let cmd = if include_system {
            "pm list packages"
        } else {
            "pm list packages -3"
        };
        let out = Command::new(&self.adb)
            .args(["-s", &self.serial, "shell", cmd])
            .stdin(Stdio::null())
            .output()
            .context("failed to list installed apps")?;
        let needle = query.unwrap_or("").trim().to_lowercase();
        let mut pkgs: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().strip_prefix("package:"))
            .map(|s| s.trim().to_string())
            .filter(|p| needle.is_empty() || p.to_lowercase().contains(&needle))
            .collect();
        pkgs.sort();
        Ok(pkgs)
    }

    /// Read recent active notifications (useful for upload-complete, login, or OTP alerts).
    pub fn read_notifications(
        &self,
        package_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>> {
        let out = Command::new(&self.adb)
            .args(["-s", &self.serial, "shell", "dumpsys", "notification", "--noredact"])
            .stdin(Stdio::null())
            .output()
            .context("failed to read notifications")?;
        let raw = String::from_utf8_lossy(&out.stdout);
        Ok(parse_notifications_dump(&raw, package_filter, limit.clamp(1, 50)))
    }
}

/// Extract clean structured `{package, title, text}` records from `dumpsys notification --noredact`.
pub fn parse_notifications_dump(
    raw: &str,
    package_filter: Option<&str>,
    limit: usize,
) -> Vec<serde_json::Value> {
    let filter_l = package_filter
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let mut out = Vec::new();
    let mut cur_pkg = String::new();
    let mut cur_title = String::new();
    let mut cur_text = String::new();

    let flush = |pkg: &mut String,
                 title: &mut String,
                 text: &mut String,
                 out: &mut Vec<serde_json::Value>| {
        if !pkg.is_empty() && (!title.is_empty() || !text.is_empty()) {
            let match_ok = filter_l
                .as_ref()
                .map(|f| pkg.to_lowercase().contains(f))
                .unwrap_or(true);
            if match_ok {
                out.push(serde_json::json!({
                    "package": pkg.as_str(),
                    "title": title.as_str(),
                    "text": text.as_str(),
                }));
            }
        }
        pkg.clear();
        title.clear();
        text.clear();
    };

    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("NotificationRecord(") {
            flush(&mut cur_pkg, &mut cur_title, &mut cur_text, &mut out);
            if out.len() >= limit {
                break;
            }
            if let Some(after) = t.split("pkg=").nth(1) {
                cur_pkg = after
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches(|c| c == ')' || c == ',')
                    .to_string();
            }
        } else if let Some(rest) = t.strip_prefix("android.title=") {
            cur_title = extract_notification_value(rest);
        } else if let Some(rest) = t.strip_prefix("android.text=") {
            cur_text = extract_notification_value(rest);
        } else if let Some(rest) = t.strip_prefix("android.bigText=") {
            if cur_text.is_empty() {
                cur_text = extract_notification_value(rest);
            }
        }
    }
    if out.len() < limit {
        flush(&mut cur_pkg, &mut cur_title, &mut cur_text, &mut out);
    }
    out
}

fn extract_notification_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "null" {
        return String::new();
    }
    // Strip wrappers like `String (Hello world)` -> `Hello world`
    if let Some(inner) = trimmed
        .strip_prefix("String (")
        .or_else(|| trimmed.strip_prefix("SpannableString ("))
    {
        return inner.strip_suffix(')').unwrap_or(inner).trim().to_string();
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notifications_with_filter_and_limit() {
        let sample = r#"
NotificationRecord(0x111: pkg=com.zhiliaoapp.musically user=UserHandle{0} id=1)
    android.title=String (Video uploaded)
    android.text=String (Your draft is ready to review)
NotificationRecord(0x222: pkg=com.google.android.gm user=UserHandle{0} id=2)
    android.title=SpannableString (Security alert)
    android.text=null
    android.bigText=String (New sign-in detected)
"#;
        let all = parse_notifications_dump(sample, None, 10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["package"], "com.zhiliaoapp.musically");
        assert_eq!(all[0]["title"], "Video uploaded");
        assert_eq!(all[1]["text"], "New sign-in detected");

        let only_tt = parse_notifications_dump(sample, Some("musically"), 10);
        assert_eq!(only_tt.len(), 1);
        assert_eq!(only_tt[0]["title"], "Video uploaded");
    }
}

impl Drop for ServerSession {
    fn drop(&mut self) {
        self.force_cleanup();
    }
}
