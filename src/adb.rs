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
}

impl Drop for ServerSession {
    fn drop(&mut self) {
        self.force_cleanup();
    }
}
