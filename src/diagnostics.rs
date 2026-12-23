use crate::video::VideoMeta;
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppMode {
    GameCanvas,
    Compose,
    Flutter,
    AndroidViews,
}

impl AppMode {
    pub fn badge(self) -> &'static str {
        match self {
            AppMode::GameCanvas => "GAME",
            AppMode::Compose => "COMPOSE",
            AppMode::Flutter => "FLUTTER",
            AppMode::AndroidViews => "VIEWS",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PerfVitals {
    pub total_frames: u64,
    pub janky_frames: u64,
    pub jank_pct: f32,
    pub p50_ms: f32,
    pub p90_ms: f32,
    pub p95_ms: f32,
    pub p99_ms: f32,
    pub missed_vsync: u64,
    pub slow_ui_thread: u64,
    pub slow_bitmap_uploads: u64,
    pub slow_draw_commands: u64,
    pub total_pss_mb: f32,
    pub java_heap_mb: f32,
    pub native_heap_mb: f32,
    pub graphics_mb: f32,
    pub thermal_status: String,
    pub live_fps: f32,
    pub bitrate_kbps: u32,
    pub decoder_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub ts: String,
    pub level: char, // 'F', 'E', 'W', 'I', 'D', 'V'
    pub tag: String,
    pub msg: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LogSummary {
    pub pid: String,
    pub error_count: usize,
    pub warn_count: usize,
    pub crash_detected: bool,
    pub anr_detected: bool,
    pub skipped_frames_count: usize,
    pub engine_hint: Option<String>,
    pub entries: Vec<LogEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UxIssue {
    pub severity: String, // "error" | "warn" | "info"
    pub code: String,
    pub title: String,
    pub detail: String,
    pub bounds: Option<[i32; 4]>,
    pub selector: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppEnv {
    pub package: String,
    pub activity: String,
    pub mode: AppMode,
    pub engine_hint: Option<String>,
    pub density_dpi: u32,
    pub dark_mode: Option<bool>,
    pub locale: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnoseReport {
    pub env: AppEnv,
    pub perf: PerfVitals,
    pub logs: LogSummary,
    pub ux_issues: Vec<UxIssue>,
    pub node_count: usize,
    pub clickable_count: usize,
    pub rid_count: usize,
}

/// Lightweight node tuple parsed from UiEngine compact JSON `[idx, text, desc, rid, cls, [l,t,r,b], flags]`.
#[derive(Debug, Clone)]
pub struct ParsedNode {
    pub idx: usize,
    pub text: String,
    pub desc: String,
    pub rid: String,
    pub cls: String,
    pub bounds: [i32; 4],
    pub flags: u64,
}

pub fn parse_ui_nodes(ui_tree: &Value) -> Vec<ParsedNode> {
    let mut out = Vec::new();
    let Some(arr) = ui_tree.get("nodes").and_then(|v| v.as_array()) else {
        return out;
    };
    for n in arr {
        let Some(a) = n.as_array() else { continue };
        if a.len() < 7 {
            continue;
        }
        let Some(ba) = a[5].as_array() else { continue };
        if ba.len() != 4 {
            continue;
        }
        let bounds = [
            ba[0].as_i64().unwrap_or(0) as i32,
            ba[1].as_i64().unwrap_or(0) as i32,
            ba[2].as_i64().unwrap_or(0) as i32,
            ba[3].as_i64().unwrap_or(0) as i32,
        ];
        out.push(ParsedNode {
            idx: a[0].as_u64().unwrap_or(0) as usize,
            text: a[1].as_str().unwrap_or("").to_string(),
            desc: a[2].as_str().unwrap_or("").to_string(),
            rid: a[3].as_str().unwrap_or("").to_string(),
            cls: a[4].as_str().unwrap_or("").to_string(),
            bounds,
            flags: a[6].as_u64().unwrap_or(0),
        });
    }
    out
}

/// Collect foreground app/game context, gfxinfo frame pacing, meminfo, thermal & PID-filtered logcat
/// in ONE single batched `adb shell` round-trip (~60-110 ms, zero root!).
pub fn collect_device_telemetry(
    adb: &Path,
    serial: &str,
    hint_pkg: Option<&str>,
    meta: &VideoMeta,
    ui_tree: &Value,
    rgba_opt: Option<(usize, usize, &[u8])>,
) -> DiagnoseReport {
    let safe_pkg = hint_pkg
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_')
        .collect::<String>();

    let script = format!(
        r#"PKG="{safe_pkg}"
if [ -z "$PKG" ]; then
  PKG=$(dumpsys window displays 2>/dev/null | grep -m1 'mCurrentFocus=' | sed -E 's/.* ([a-zA-Z0-9_.]+)\/.*/\1/')
fi
echo "===FOCUS==="
dumpsys window displays 2>/dev/null | grep -m1 'mCurrentFocus='
dumpsys activity activities 2>/dev/null | grep -E 'topResumedActivity=|mResumedActivity:' | head -n 2
echo "===ENV==="
wm density 2>/dev/null | tail -n 1
settings get secure ui_night_mode 2>/dev/null
getprop persist.sys.locale 2>/dev/null
getprop ro.product.locale 2>/dev/null
echo "===PID==="
PID=$(pidof -s "$PKG" 2>/dev/null)
echo "$PID"
echo "===GFX==="
if [ -n "$PKG" ]; then
  dumpsys gfxinfo "$PKG" 2>/dev/null | grep -E 'Total frames rendered|Janky frames|percentile:|Number Missed|Number Slow|Number High' | head -n 16
fi
echo "===MEM==="
if [ -n "$PKG" ]; then
  dumpsys meminfo "$PKG" 2>/dev/null | grep -E 'Native Heap |Dalvik Heap |Graphics |GL mtrack|EGL mtrack|TOTAL PSS:|TOTAL   ' | head -n 14
fi
echo "===THERMAL==="
dumpsys thermalservice 2>/dev/null | grep -E 'Current Status|Thermal Status' | head -n 3
echo "===LOGCAT==="
if [ -n "$PID" ]; then
  logcat -d -t 160 -v time --pid="$PID" 2>/dev/null
elif [ -n "$PKG" ]; then
  logcat -d -t 200 -v time *:W 2>/dev/null | grep -i -E "$PKG|AndroidRuntime|Unity|godot|Unreal|Choreographer|OpenGL|Vulkan|FATAL" | tail -n 60
else
  logcat -d -t 80 -v time *:W 2>/dev/null
fi"#
    );

    let raw = Command::new(adb)
        .args(["-s", serial, "shell", &script])
        .stdin(std::process::Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    let mut sections = std::collections::HashMap::<&str, Vec<&str>>::new();
    let mut cur = "";
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix("===").and_then(|s| s.strip_suffix("===")) {
            cur = name;
            continue;
        }
        sections.entry(cur).or_default().push(line);
    }

    // 1. Focus package + Activity
    let (mut pkg, activity) = parse_focus(sections.get("FOCUS").map(|v| v.as_slice()).unwrap_or(&[]));
    if pkg.is_empty() {
        pkg = ui_tree
            .get("pkg")
            .and_then(|v| v.as_str())
            .unwrap_or(&safe_pkg)
            .to_string();
    }

    // 2. Environment (DPI, Dark mode, Locale)
    let env_lines = sections.get("ENV").map(|v| v.as_slice()).unwrap_or(&[]);
    let density_dpi = env_lines
        .first()
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|d| *d >= 120 && *d <= 960)
        .unwrap_or(420);
    let dark_mode = env_lines.get(1).and_then(|l| match l.trim() {
        "2" => Some(true),
        "1" => Some(false),
        _ => None,
    });
    let locale = env_lines
        .get(2)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| env_lines.get(3).map(|s| s.trim()).filter(|s| !s.is_empty()))
        .unwrap_or("en-US")
        .to_string();

    // 3. Perf vitals (gfxinfo + meminfo + thermal)
    let mut perf = parse_gfxinfo(sections.get("GFX").map(|v| v.as_slice()).unwrap_or(&[]));
    parse_meminfo(
        sections.get("MEM").map(|v| v.as_slice()).unwrap_or(&[]),
        &mut perf,
    );
    perf.thermal_status = parse_thermal(
        sections
            .get("THERMAL")
            .map(|v| v.as_slice())
            .unwrap_or(&[]),
    );
    perf.live_fps = meta.fps;
    perf.bitrate_kbps = meta.bitrate_kbps;
    perf.decoder_name = meta.decoder_name.clone();

    // 4. PID & Logcat
    let pid = sections
        .get("PID")
        .and_then(|v| v.first())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let logs = parse_logcat(
        &pid,
        sections.get("LOGCAT").map(|v| v.as_slice()).unwrap_or(&[]),
    );

    // 5. Mode detection (Game/Canvas vs Compose vs Flutter vs Views)
    let nodes = parse_ui_nodes(ui_tree);
    let likely_compose = ui_tree
        .get("likely_compose")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let rid_count = ui_tree
        .get("rid_count")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| nodes.iter().filter(|n| !n.rid.is_empty()).count() as u64)
        as usize;
    let clickable_count = nodes.iter().filter(|n| (n.flags & 1) != 0).count();

    let (mode, engine_hint) = detect_app_mode(&activity, &nodes, likely_compose, &logs);

    let dev_w = meta.device_width.max(1);
    let dev_h = meta.device_height.max(1);

    // 6. Deterministic UX & Stability Audit (< 10ms, zero LLM tokens!)
    let mut ux_issues = run_ux_audit(
        &nodes,
        mode,
        likely_compose,
        rid_count,
        rgba_opt,
        dev_w as i32,
        dev_h as i32,
        density_dpi,
    );

    // Add performance & crash alerts into unified issue list
    if logs.crash_detected {
        ux_issues.insert(
            0,
            UxIssue {
                severity: "error".into(),
                code: "app_crash".into(),
                title: "Crash / Fatal exception in logcat".into(),
                detail: "FATAL EXCEPTION or native crash signal detected in foreground app logs."
                    .into(),
                bounds: None,
                selector: None,
            },
        );
    }
    if logs.anr_detected {
        ux_issues.insert(
            0,
            UxIssue {
                severity: "error".into(),
                code: "app_anr".into(),
                title: "ANR (Application Not Responding) detected".into(),
                detail: "Main UI thread blocked long enough to trigger ANR.".into(),
                bounds: None,
                selector: None,
            },
        );
    }
    if perf.total_frames >= 30 && perf.jank_pct >= 12.0 {
        ux_issues.push(UxIssue {
            severity: "warn".into(),
            code: "high_jank".into(),
            title: format!("High frame jank ({:.1}%)", perf.jank_pct),
            detail: format!(
                "{} of {} frames janky (p90={:.1}ms, p95={:.1}ms, p99={:.1}ms, slow UI={})",
                perf.janky_frames,
                perf.total_frames,
                perf.p90_ms,
                perf.p95_ms,
                perf.p99_ms,
                perf.slow_ui_thread
            ),
            bounds: None,
            selector: None,
        });
    }
    if logs.skipped_frames_count > 0 {
        ux_issues.push(UxIssue {
            severity: "warn".into(),
            code: "choreographer_skip".into(),
            title: format!("Choreographer skipped frames ({}x)", logs.skipped_frames_count),
            detail: "Main thread did heavy work causing dropped VSync frames.".into(),
            bounds: None,
            selector: None,
        });
    }

    DiagnoseReport {
        env: AppEnv {
            package: pkg,
            activity,
            mode,
            engine_hint,
            density_dpi,
            dark_mode,
            locale,
            width: dev_w,
            height: dev_h,
        },
        perf,
        logs,
        ux_issues,
        node_count: nodes.len(),
        clickable_count,
        rid_count,
    }
}

fn parse_focus(lines: &[&str]) -> (String, String) {
    for l in lines {
        // Match tokens like `com.pkg/.MainActivity` or `com.pkg/com.pkg.Activity`
        for tok in l.split_whitespace() {
            let clean = tok.trim_matches(|c| c == '}' || c == '{' || c == ',');
            if let Some((p, a)) = clean.split_once('/') {
                if p.contains('.')
                    && !p.contains('=')
                    && !a.is_empty()
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
                {
                    return (p.to_string(), a.to_string());
                }
            }
        }
    }
    (String::new(), String::new())
}

fn parse_first_u64(s: &str) -> Option<u64> {
    s.split(|c: char| !c.is_ascii_digit())
        .find(|tok| !tok.is_empty())
        .and_then(|tok| tok.parse::<u64>().ok())
}

fn parse_first_f32(s: &str) -> Option<f32> {
    s.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|tok| !tok.is_empty() && tok.chars().any(|c| c.is_ascii_digit()))
        .and_then(|tok| tok.parse::<f32>().ok())
}

fn parse_gfxinfo(lines: &[&str]) -> PerfVitals {
    let mut p = PerfVitals::default();
    for l in lines {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("Total frames rendered:") {
            p.total_frames = parse_first_u64(rest).unwrap_or(0);
        } else if let Some(rest) = t.strip_prefix("Janky frames:") {
            p.janky_frames = parse_first_u64(rest).unwrap_or(0);
            if let Some(pct_part) = rest.split('(').nth(1) {
                p.jank_pct = parse_first_f32(pct_part).unwrap_or(0.0);
            }
        } else if let Some(rest) = t.strip_prefix("50th percentile:") {
            p.p50_ms = parse_first_f32(rest).unwrap_or(0.0);
        } else if let Some(rest) = t.strip_prefix("90th percentile:") {
            p.p90_ms = parse_first_f32(rest).unwrap_or(0.0);
        } else if let Some(rest) = t.strip_prefix("95th percentile:") {
            p.p95_ms = parse_first_f32(rest).unwrap_or(0.0);
        } else if let Some(rest) = t.strip_prefix("99th percentile:") {
            p.p99_ms = parse_first_f32(rest).unwrap_or(0.0);
        } else if let Some(rest) = t.strip_prefix("Number Missed Vsync:") {
            p.missed_vsync = parse_first_u64(rest).unwrap_or(0);
        } else if let Some(rest) = t.strip_prefix("Number Slow UI thread:") {
            p.slow_ui_thread = parse_first_u64(rest).unwrap_or(0);
        } else if let Some(rest) = t.strip_prefix("Number Slow bitmap uploads:") {
            p.slow_bitmap_uploads = parse_first_u64(rest).unwrap_or(0);
        } else if let Some(rest) = t.strip_prefix("Number Slow issue draw commands:") {
            p.slow_draw_commands = parse_first_u64(rest).unwrap_or(0);
        }
    }
    if p.jank_pct == 0.0 && p.total_frames > 0 && p.janky_frames > 0 {
        p.jank_pct = (p.janky_frames as f32 / p.total_frames as f32) * 100.0;
    }
    p
}

fn parse_meminfo(lines: &[&str], p: &mut PerfVitals) {
    let mut gfx_kb: u64 = 0;
    for l in lines {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("TOTAL PSS:") {
            if let Some(kb) = parse_first_u64(rest) {
                p.total_pss_mb = (kb as f32 / 1024.0 * 10.0).round() / 10.0;
            }
        } else if t.starts_with("TOTAL") && p.total_pss_mb == 0.0 {
            if let Some(kb) = parse_first_u64(t) {
                p.total_pss_mb = (kb as f32 / 1024.0 * 10.0).round() / 10.0;
            }
        } else if t.starts_with("Native Heap") {
            if let Some(kb) = parse_first_u64(t) {
                p.native_heap_mb = (kb as f32 / 1024.0 * 10.0).round() / 10.0;
            }
        } else if t.starts_with("Dalvik Heap") {
            if let Some(kb) = parse_first_u64(t) {
                p.java_heap_mb = (kb as f32 / 1024.0 * 10.0).round() / 10.0;
            }
        } else if t.starts_with("Graphics") {
            if let Some(kb) = parse_first_u64(t) {
                p.graphics_mb = (kb as f32 / 1024.0 * 10.0).round() / 10.0;
            }
        } else if t.starts_with("GL mtrack") || t.starts_with("EGL mtrack") {
            if let Some(kb) = parse_first_u64(t) {
                gfx_kb += kb;
            }
        }
    }
    if p.graphics_mb == 0.0 && gfx_kb > 0 {
        p.graphics_mb = (gfx_kb as f32 / 1024.0 * 10.0).round() / 10.0;
    }
}

fn parse_thermal(lines: &[&str]) -> String {
    for l in lines {
        if let Some((_, val)) = l.split_once(':') {
            let v = val.trim();
            return match v {
                "0" => "NONE".into(),
                "1" => "LIGHT".into(),
                "2" => "MODERATE".into(),
                "3" => "SEVERE".into(),
                "4" => "CRITICAL".into(),
                "5" => "EMERGENCY".into(),
                other => other.to_string(),
            };
        }
    }
    "OK".into()
}

fn parse_logcat(pid: &str, lines: &[&str]) -> LogSummary {
    let mut sum = LogSummary {
        pid: pid.to_string(),
        ..Default::default()
    };
    let mut parsed_all = Vec::new();

    for l in lines {
        let t = l.trim();
        if t.is_empty() || t.starts_with("---------") {
            continue;
        }
        // Format `-v time`: `12-23 10:50:12.345 E/TagName( 1234): message`
        let parts: Vec<&str> = t.splitn(3, ' ').collect();
        if parts.len() < 3 {
            continue;
        }
        let ts = parts[1].to_string();
        let rest = parts[2].trim_start();
        let mut chars = rest.chars();
        let level = chars.next().unwrap_or('I');
        if chars.next() != Some('/') {
            continue;
        }
        let after_lvl = chars.as_str();
        let (tag_pid, msg) = match after_lvl.split_once("): ") {
            Some((tp, m)) => (tp, m),
            None => match after_lvl.split_once(": ") {
                Some((tp, m)) => (tp, m),
                None => (after_lvl, ""),
            },
        };
        let tag = tag_pid.split('(').next().unwrap_or(tag_pid).trim().to_string();
        let msg_s = msg.trim().to_string();

        if tag.eq_ignore_ascii_case("Unity") || msg_s.contains("UnityEngine") {
            sum.engine_hint = Some("Unity".into());
        } else if tag.eq_ignore_ascii_case("godot") || tag.contains("Godot") {
            sum.engine_hint = Some("Godot".into());
        } else if tag.contains("UE4") || tag.contains("Unreal") {
            sum.engine_hint = Some("Unreal".into());
        } else if tag.eq_ignore_ascii_case("flutter") {
            sum.engine_hint = Some("Flutter".into());
        }

        if msg_s.contains("FATAL EXCEPTION")
            || msg_s.contains("Fatal signal")
            || tag == "AndroidRuntime" && level == 'E'
        {
            sum.crash_detected = true;
        }
        if msg_s.contains("ANR in ") || msg_s.contains("Input dispatching timed out") {
            sum.anr_detected = true;
        }
        if tag == "Choreographer" && msg_s.contains("Skipped") {
            sum.skipped_frames_count += 1;
        }

        match level {
            'E' | 'F' => sum.error_count += 1,
            'W' => sum.warn_count += 1,
            _ => {}
        }

        parsed_all.push(LogEntry {
            ts,
            level,
            tag,
            msg: msg_s,
        });
    }

    // Prioritize high-signal entries (E/F/W + Choreographer + Unity/Godot/Flutter), keep last 40
    let mut hi: Vec<LogEntry> = parsed_all
        .iter()
        .filter(|e| {
            matches!(e.level, 'E' | 'F' | 'W')
                || e.tag == "Choreographer"
                || e.tag.eq_ignore_ascii_case("Unity")
                || e.tag.eq_ignore_ascii_case("godot")
                || e.tag.eq_ignore_ascii_case("flutter")
        })
        .cloned()
        .collect();
    if hi.is_empty() {
        hi = parsed_all;
    }
    if hi.len() > 40 {
        hi = hi.split_off(hi.len() - 40);
    }
    sum.entries = hi;
    sum
}

fn detect_app_mode(
    activity: &str,
    nodes: &[ParsedNode],
    likely_compose: bool,
    logs: &LogSummary,
) -> (AppMode, Option<String>) {
    let act_l = activity.to_lowercase();
    if act_l.contains("unity") || logs.engine_hint.as_deref() == Some("Unity") {
        return (AppMode::GameCanvas, Some("Unity".into()));
    }
    if act_l.contains("godot") || logs.engine_hint.as_deref() == Some("Godot") {
        return (AppMode::GameCanvas, Some("Godot".into()));
    }
    if act_l.contains("unreal") || act_l.contains("ue4") || logs.engine_hint.as_deref() == Some("Unreal") {
        return (AppMode::GameCanvas, Some("Unreal".into()));
    }
    if act_l.contains("flutter")
        || logs.engine_hint.as_deref() == Some("Flutter")
        || nodes.iter().any(|n| n.cls.contains("Flutter"))
    {
        return (AppMode::Flutter, Some("Flutter".into()));
    }
    let has_surface = nodes
        .iter()
        .any(|n| n.cls.contains("SurfaceView") || n.cls.contains("GLSurfaceView"));
    if act_l.contains("gameactivity")
        || act_l.contains("nativeactivity")
        || act_l.contains("sdlactivity")
        || (nodes.len() <= 4 && has_surface)
        || (nodes.len() <= 2 && !activity.is_empty())
    {
        return (AppMode::GameCanvas, logs.engine_hint.clone().or(Some("Canvas / SurfaceView".into())));
    }
    if likely_compose {
        return (AppMode::Compose, Some("Jetpack Compose".into()));
    }
    (AppMode::AndroidViews, None)
}

#[allow(clippy::too_many_arguments)]
pub fn run_ux_audit(
    nodes: &[ParsedNode],
    mode: AppMode,
    likely_compose: bool,
    rid_count: usize,
    rgba_opt: Option<(usize, usize, &[u8])>,
    dev_w: i32,
    dev_h: i32,
    density_dpi: u32,
) -> Vec<UxIssue> {
    let mut issues = Vec::new();
    let dp_scale = (density_dpi as f32 / 160.0).max(1.0);

    // 1. Check frozen/black screen on raw pixels
    if let Some((rw, rh, rgba)) = rgba_opt {
        if rw >= 64 && rh >= 64 && rgba.len() >= rw * rh * 4 {
            let mut min_l = 255u8;
            let mut max_l = 0u8;
            let step_y = (rh / 32).max(1);
            let step_x = (rw / 32).max(1);
            for y in (0..rh).step_by(step_y) {
                for x in (0..rw).step_by(step_x) {
                    let p = (y * rw + x) * 4;
                    let l = ((rgba[p] as u16 * 77 + rgba[p + 1] as u16 * 150 + rgba[p + 2] as u16 * 29) >> 8) as u8;
                    min_l = min_l.min(l);
                    max_l = max_l.max(l);
                }
            }
            if max_l.saturating_sub(min_l) < 6 {
                issues.push(UxIssue {
                    severity: "error".into(),
                    code: "blank_screen".into(),
                    title: if max_l < 16 { "Black / blank screen detected".into() } else { "Solid uniform screen detected".into() },
                    detail: format!("Pixel luma range is [{min_l}..{max_l}] — app may have failed to render or stalled."),
                    bounds: None,
                    selector: None,
                });
            }
        }
    }

    if mode == AppMode::GameCanvas {
        issues.push(UxIssue {
            severity: "info".into(),
            code: "game_canvas_mode".into(),
            title: "Game / Canvas rendering detected".into(),
            detail: "Sparse Android UI tree — use Coordinate Grid + Motion 2x2 Storyboard + Vitals/Logcat for accurate AI testing.".into(),
            bounds: None,
            selector: None,
        });
        return issues;
    }

    let mut small_targets = 0usize;
    let mut unlabeled_clicks = 0usize;
    let mut low_contrast = 0usize;
    let mut clipped = 0usize;
    let mut clickable_boxes: Vec<([i32; 4], String)> = Vec::new();

    for n in nodes {
        let [l, t, r, b] = n.bounds;
        let w = r - l;
        let h = b - t;
        if w <= 2 || h <= 2 {
            continue;
        }
        let w_dp = w as f32 / dp_scale;
        let h_dp = h as f32 / dp_scale;
        let clickable = (n.flags & 1) != 0;
        let sel = make_selector(n);

        // 2. Small touch target (< 44dp on either axis vs 48dp Material guideline)
        if clickable && (w_dp < 44.0 || h_dp < 44.0) && w_dp > 6.0 && h_dp > 6.0 && small_targets < 4 {
            small_targets += 1;
            issues.push(UxIssue {
                severity: "warn".into(),
                code: "small_touch_target".into(),
                title: format!("Small touch target ({:.0}×{:.0}dp < 48dp)", w_dp, h_dp),
                detail: format!("{} at [{},{},{},{}] — hard to tap accurately.", sel, l, t, r, b),
                bounds: Some(n.bounds),
                selector: Some(sel.clone()),
            });
        }

        // 3. Unlabeled clickable icon (no text, desc, or rid)
        if clickable && n.text.is_empty() && n.desc.is_empty() && n.rid.is_empty() && unlabeled_clicks < 3 {
            unlabeled_clicks += 1;
            issues.push(UxIssue {
                severity: "info".into(),
                code: "missing_a11y_label".into(),
                title: format!("Unlabeled clickable {}", short_cls(&n.cls)),
                detail: format!("Node #{} at [{},{},{},{}] has no text, contentDescription, or testTag/rid.", n.idx, l, t, r, b),
                bounds: Some(n.bounds),
                selector: Some(sel.clone()),
            });
        }

        // 4. Text truncation / offscreen clipping
        if (!n.text.is_empty() || clickable) && clipped < 3 {
            let truncated = n.text.ends_with('…') || n.text.ends_with("...");
            let offscreen = l < -4 || t < -4 || r > dev_w + 4 || b > dev_h + 4;
            if truncated || offscreen {
                clipped += 1;
                issues.push(UxIssue {
                    severity: "warn".into(),
                    code: if truncated { "text_truncated".into() } else { "clipped_offscreen".into() },
                    title: if truncated {
                        format!("Truncated text: \"{}\"", truncate_str(&n.text, 28))
                    } else {
                        format!("Element clipped off-screen: {}", sel)
                    },
                    detail: format!("Bounds [{},{},{},{}] on {}×{} display.", l, t, r, b, dev_w, dev_h),
                    bounds: Some(n.bounds),
                    selector: Some(sel.clone()),
                });
            }
        }

        // 5. Safe area overlap (clickable inside status bar or bottom gesture pill)
        let status_bar_px = (22.0 * dp_scale) as i32;
        let nav_bar_px = (14.0 * dp_scale) as i32;
        if clickable && (t < status_bar_px || b > dev_h - nav_bar_px) && h_dp < 120.0 {
            issues.push(UxIssue {
                severity: "warn".into(),
                code: "safe_area_overlap".into(),
                title: format!("Control near system bar: {}", sel),
                detail: format!("Bounds [{},{},{},{}] may collide with status bar or gesture nav.", l, t, r, b),
                bounds: Some(n.bounds),
                selector: Some(sel.clone()),
            });
        }

        // 6. WCAG text contrast check using real VRAM/RAM pixels!
        if !n.text.is_empty() && w >= 20 && h >= 14 && w <= dev_w && h <= (dev_h / 3) && low_contrast < 3 {
            if let Some((rw, rh, rgba)) = rgba_opt {
                if let Some(ratio) = estimate_box_contrast(rgba, rw, rh, dev_w, dev_h, n.bounds) {
                    if ratio < 3.2 {
                        low_contrast += 1;
                        issues.push(UxIssue {
                            severity: "warn".into(),
                            code: "low_contrast_text".into(),
                            title: format!("Low contrast ({:.1}:1): \"{}\"", ratio, truncate_str(&n.text, 22)),
                            detail: format!("Measured WCAG contrast {:.1}:1 (< 4.5:1 recommended) at [{},{},{},{}].", ratio, l, t, r, b),
                            bounds: Some(n.bounds),
                            selector: Some(sel.clone()),
                        });
                    }
                }
            }
        }

        if clickable && w_dp < 280.0 && h_dp < 200.0 {
            clickable_boxes.push((n.bounds, sel));
        }
    }

    // 7. Overlapping clickable controls (excluding parent-child containment)
    let mut overlaps = 0usize;
    'outer: for i in 0..clickable_boxes.len() {
        for j in (i + 1)..clickable_boxes.len() {
            let a = clickable_boxes[i].0;
            let b = clickable_boxes[j].0;
            let ix1 = a[0].max(b[0]);
            let iy1 = a[1].max(b[1]);
            let ix2 = a[2].min(b[2]);
            let iy2 = a[3].min(b[3]);
            if ix2 > ix1 && iy2 > iy1 {
                let inter = (ix2 - ix1) as i64 * (iy2 - iy1) as i64;
                let area_a = (a[2] - a[0]) as i64 * (a[3] - a[1]) as i64;
                let area_b = (b[2] - b[0]) as i64 * (b[3] - b[1]) as i64;
                let min_a = area_a.min(area_b).max(1);
                // Ignore clean parent-child containment (> 92% contained)
                if inter * 100 / min_a > 35 && inter * 100 / min_a < 92 {
                    overlaps += 1;
                    issues.push(UxIssue {
                        severity: "warn".into(),
                        code: "overlapping_clickables".into(),
                        title: "Overlapping clickable controls".into(),
                        detail: format!("{} overlaps {} ({}% area).", clickable_boxes[i].1, clickable_boxes[j].1, inter * 100 / min_a),
                        bounds: Some([ix1, iy1, ix2, iy2]),
                        selector: Some(clickable_boxes[i].1.clone()),
                    });
                    if overlaps >= 2 {
                        break 'outer;
                    }
                }
            }
        }
    }

    // 8. Compose testTagsAsResourceId hint
    if likely_compose && rid_count == 0 && nodes.len() >= 4 {
        issues.push(UxIssue {
            severity: "info".into(),
            code: "compose_missing_testtags".into(),
            title: "Compose testTags not exposed as resourceId".into(),
            detail: "Add Modifier.semantics { testTagsAsResourceId = true } on root + Modifier.testTag(...) for rock-solid AI selectors.".into(),
            bounds: None,
            selector: None,
        });
    }

    issues
}

/// Estimate WCAG relative luminance contrast inside a text node bounding box.
fn estimate_box_contrast(
    rgba: &[u8],
    rw: usize,
    rh: usize,
    dev_w: i32,
    dev_h: i32,
    bounds: [i32; 4],
) -> Option<f32> {
    let sx = rw as f32 / dev_w.max(1) as f32;
    let sy = rh as f32 / dev_h.max(1) as f32;
    let x1 = ((bounds[0] as f32 * sx).round() as isize).clamp(0, rw as isize - 1) as usize;
    let y1 = ((bounds[1] as f32 * sy).round() as isize).clamp(0, rh as isize - 1) as usize;
    let x2 = ((bounds[2] as f32 * sx).round() as isize).clamp(0, rw as isize - 1) as usize;
    let y2 = ((bounds[3] as f32 * sy).round() as isize).clamp(0, rh as isize - 1) as usize;
    if x2 <= x1 + 4 || y2 <= y1 + 4 {
        return None;
    }

    let step_x = ((x2 - x1) / 14).max(1);
    let step_y = ((y2 - y1) / 10).max(1);
    let mut lumas = Vec::with_capacity(160);
    for y in (y1..y2).step_by(step_y) {
        for x in (x1..x2).step_by(step_x) {
            let p = (y * rw + x) * 4;
            if p + 2 < rgba.len() {
                lumas.push(wcag_rel_luma(rgba[p], rgba[p + 1], rgba[p + 2]));
            }
        }
    }
    if lumas.len() < 8 {
        return None;
    }
    lumas.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Background = median pixel inside box; foreground stroke = furthest 2% tail (since thin glyph strokes cover ~3-8% of box area)
    let bg = lumas[lumas.len() / 2];
    let lo_idx = (lumas.len() / 50).min(lumas.len() - 1);
    let hi_idx = lumas.len().saturating_sub(1 + lo_idx);
    let fg = if (lumas[hi_idx] - bg).abs() >= (bg - lumas[lo_idx]).abs() {
        lumas[hi_idx]
    } else {
        lumas[lo_idx]
    };
    let (hi, lo) = if fg >= bg { (fg, bg) } else { (bg, fg) };
    Some((hi + 0.05) / (lo + 0.05))
}

fn wcag_rel_luma(r: u8, g: u8, b: u8) -> f32 {
    let lin = |c: u8| {
        let s = c as f32 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

fn make_selector(n: &ParsedNode) -> String {
    if !n.rid.is_empty() {
        format!("rid=\"{}\"", n.rid)
    } else if !n.text.is_empty() {
        format!("text=\"{}\"", truncate_str(&n.text, 24))
    } else if !n.desc.is_empty() {
        format!("desc=\"{}\"", truncate_str(&n.desc, 24))
    } else {
        format!("#{} {}", n.idx, short_cls(&n.cls))
    }
}

fn short_cls(cls: &str) -> &str {
    cls.rsplit('.').next().unwrap_or(cls)
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Format a crisp, high-signal Markdown diagnostic packet ready to paste into Claude / Codex / Antigravity!
pub fn format_ai_review_markdown(
    rep: &DiagnoseReport,
    screenshot_path: Option<&str>,
    storyboard_path: Option<&str>,
) -> String {
    let mut md = String::with_capacity(2048);
    let theme = match rep.env.dark_mode {
        Some(true) => "Dark",
        Some(false) => "Light",
        None => "Auto",
    };
    let engine = rep
        .env
        .engine_hint
        .as_deref()
        .unwrap_or(rep.env.mode.badge());
    md.push_str(&format!(
        "# Android Review Packet — `{}`\n",
        if rep.env.package.is_empty() { "unknown" } else { &rep.env.package }
    ));
    md.push_str(&format!(
        "- **Mode:** `{}` ({engine}) | **Activity:** `{}`\n",
        rep.env.mode.badge(),
        if rep.env.activity.is_empty() { "-" } else { &rep.env.activity }
    ));
    md.push_str(&format!(
        "- **Display:** `{}×{}` @ `{}dpi` | **Theme:** {theme} | **Locale:** `{}`\n",
        rep.env.width, rep.env.height, rep.env.density_dpi, rep.env.locale
    ));
    md.push_str(&format!(
        "- **Perf & Vitals:** live `{:.1} fps` | Jank `{:.1}%` (`{}/{}` frames, p50={:.0}ms p90={:.0}ms p95={:.0}ms p99={:.0}ms) | RAM PSS `{:.1} MB` (Graphics `{:.1} MB`, Native `{:.1} MB`) | Thermal `{}`\n",
        rep.perf.live_fps,
        rep.perf.jank_pct,
        rep.perf.janky_frames,
        rep.perf.total_frames,
        rep.perf.p50_ms,
        rep.perf.p90_ms,
        rep.perf.p95_ms,
        rep.perf.p99_ms,
        rep.perf.total_pss_mb,
        rep.perf.graphics_mb,
        rep.perf.native_heap_mb,
        rep.perf.thermal_status
    ));
    md.push_str(&format!(
        "- **Stability & UI:** crashes=`{}` | ANR=`{}` | logcat errors=`{}` warns=`{}` | UI nodes=`{}` (clickable=`{}`, rid/testTag=`{}`)\n",
        rep.logs.crash_detected,
        rep.logs.anr_detected,
        rep.logs.error_count,
        rep.logs.warn_count,
        rep.node_count,
        rep.clickable_count,
        rep.rid_count
    ));
    if let Some(p) = screenshot_path {
        md.push_str(&format!("- **Screenshot:** `{p}`\n"));
    }
    if let Some(p) = storyboard_path {
        md.push_str(&format!("- **Motion 2×2 Storyboard:** `{p}`\n"));
    }

    if !rep.ux_issues.is_empty() {
        md.push_str("\n## Detected UX & Performance Findings\n");
        for i in &rep.ux_issues {
            md.push_str(&format!(
                "- **[{}]** `{}` — {}: {}\n",
                i.severity.to_uppercase(),
                i.code,
                i.title,
                i.detail
            ));
        }
    } else {
        md.push_str("\n## Detected UX & Performance Findings\n- No automated UX or jank issues detected on this screen.\n");
    }

    let errs: Vec<&LogEntry> = rep
        .logs
        .entries
        .iter()
        .filter(|e| matches!(e.level, 'E' | 'F' | 'W') || e.tag == "Choreographer")
        .rev()
        .take(15)
        .collect();
    if !errs.is_empty() {
        md.push_str("\n## Recent App Logcat (Errors / Warnings)\n```\n");
        for e in errs.into_iter().rev() {
            md.push_str(&format!("{} {}/{}: {}\n", e.ts, e.level, e.tag, truncate_str(&e.msg, 180)));
        }
        md.push_str("```\n");
    }

    md.push_str("\n> Please inspect the attached screen/vitals/logs and list concrete bugs, performance bottlenecks, UX improvements, and exact code fixes.\n");
    md
}
