use crate::adb::{find_adb, list_devices};
use crate::control::AgentRuntime;
use crate::policy::Policy;
use crate::web::{launch_desktop_window, start_web_server};
use anyhow::{anyhow, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn tools_schema() -> Value {
    json!([
        {
            "name": "android_diagnose",
            "description": "FLAGSHIP 1-CALL APP & GAME REVIEW TOOL: returns complete context to review/debug an Android app or game — auto-detects Game/Canvas vs Compose/Views/Flutter, live FPS + gfxinfo Jank/p95 + meminfo PSS/Graphics + thermal, PID-filtered logcat errors/crashes/Choreographer, deterministic UX & WCAG contrast audit, formatted Markdown summary, inline JPEG screenshot (with auto coordinate grid in Game mode!), and optional 2x2 Motion Storyboard.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "package": { "type": "string", "description": "Optional package override (defaults to foreground app)" },
                    "include_image": { "type": "boolean", "default": true },
                    "draw_grid": { "type": "boolean", "description": "Overlay numbered A1..D8 pixel coordinate grid (auto-enabled in Game mode)" },
                    "include_motion": { "type": "boolean", "default": false, "description": "Also attach a 2x2 timestamped Motion Storyboard (great for games & animations)" },
                    "motion_interval_ms": { "type": "integer", "default": 320 },
                    "include_ui": { "type": "boolean", "default": true },
                    "quality": { "type": "integer", "default": 78 },
                    "max_size": { "type": "integer", "default": 1080 }
                }
            }
        },
        {
            "name": "android_motion_storyboard",
            "description": "Capture 4 live frames over time and return ONE inline 2x2 timestamped JPEG storyboard — lets AI judge game physics, animations, transitions, flicker, and input responsiveness.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "interval_ms": { "type": "integer", "default": 320, "description": "Milliseconds between each of the 4 captured frames (120..1200)" },
                    "quality": { "type": "integer", "default": 76 },
                    "tile_max_dim": { "type": "integer", "default": 540 }
                }
            }
        },
        {
            "name": "android_logcat",
            "description": "Fetch recent high-signal logcat entries (crashes, ANR, errors, warnings, Choreographer skipped frames, Unity/Godot/Flutter tags) filtered strictly to the foreground app PID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "package": { "type": "string", "description": "Optional package override" }
                }
            }
        },
        {
            "name": "android_perf_vitals",
            "description": "Return live frame pacing (gfxinfo jank %, p50/p90/p95/p99 ms, slow UI/GPU), memory (PSS, Java/Native/Graphics MB), thermal state, and stream FPS/bitrate.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "package": { "type": "string", "description": "Optional package override" }
                }
            }
        },
        {
            "name": "android_ux_audit",
            "description": "Run fast deterministic UX & Layout audit: small touch targets (<48dp), WCAG low-contrast text, truncated/clipped text, overlapping clickables, safe-area collisions, blank screen, and Compose testTag coverage.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "android_observe",
            "description": "Capture current Android screen as an INLINE JPEG image decoded directly from the live 60 FPS H.264 stream (~10ms) + warm displayId-isolated compact UI tree.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "settle_quiet_ms": { "type": "integer", "default": 0 },
                    "quality": { "type": "integer", "default": 75 },
                    "max_size": { "type": "integer", "default": 1080 },
                    "max_nodes": { "type": "integer", "default": 250 },
                    "draw_grid": { "type": "boolean", "default": false },
                    "include_ui": { "type": "boolean", "default": true },
                    "include_image": { "type": "boolean", "default": true }
                }
            }
        },
        {
            "name": "android_tap_element",
            "description": "PREFERRED over raw coordinates! Semantically finds a visible UI element by text, desc, rid/testTag, or cls on-device and taps its center.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "desc": { "type": "string" },
                    "rid": { "type": "string" },
                    "cls": { "type": "string" },
                    "exact": { "type": "boolean", "default": false },
                    "clickable_only": { "type": "boolean", "default": false },
                    "index": { "type": "integer", "default": 0 },
                    "timeout_ms": { "type": "integer", "default": 2500 }
                }
            }
        },
        {
            "name": "android_type_into",
            "description": "Set text atomically on an editable field matched by rid/desc/text (or focused field) via ACTION_SET_TEXT with key-event fallback.",
            "inputSchema": {
                "type": "object",
                "required": ["value"],
                "properties": {
                    "value": { "type": "string" },
                    "rid": { "type": "string" },
                    "desc": { "type": "string" },
                    "text": { "type": "string" }
                }
            }
        },
        {
            "name": "android_wait_for",
            "description": "Wait until an element matching text/rid/desc appears (replaces blind sleep).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "rid": { "type": "string" },
                    "desc": { "type": "string" },
                    "timeout_ms": { "type": "integer", "default": 8000 }
                }
            }
        },
        {
            "name": "android_handle_dialog",
            "description": "Detect and safely handle Android system permission/alert dialogs (Allow / While using / Don't allow / OK / Cancel) in EN/RU.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["allow", "deny", "dismiss"], "default": "allow" },
                    "tap": { "type": "boolean", "default": true }
                }
            }
        },
        {
            "name": "android_assert_state",
            "description": "Deterministic verifier checking real foreground package, visible text, or resource_id/testTag.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "expect_package": { "type": "string" },
                    "expect_text": { "type": "string" },
                    "expect_rid": { "type": "string" }
                }
            }
        },
        {
            "name": "android_compose_audit",
            "description": "Audit current screen AI-testability (checks resource_ids / Jetpack Compose testTagsAsResourceId exposure).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "android_save_clip",
            "description": "Dump last N seconds (up to 30s) of raw H.264 video straight from the RAM ring buffer in <1ms.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "seconds": { "type": "integer", "default": 15 }
                }
            }
        },
        {
            "name": "android_open_mirror",
            "description": "Open the live 60 FPS GPU WebCodecs desktop mirror & AI Studio window attached to this active session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "port": { "type": "integer", "default": 8765 },
                    "browser_tab": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "android_tap",
            "description": "Tap raw pixel coordinates (x, y). Pass expect_frame_id to guard against STALE_SCREEN, or humanize=true for natural micro-jitter.",
            "inputSchema": {
                "type": "object",
                "required": ["x", "y"],
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "duration_ms": { "type": "integer", "default": 40 },
                    "expect_frame_id": { "type": "integer" },
                    "humanize": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "android_long_press",
            "description": "Long-press at pixel coordinates (x, y) (default 850ms) for context menus, previews, or drag handles.",
            "inputSchema": {
                "type": "object",
                "required": ["x", "y"],
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "duration_ms": { "type": "integer", "default": 850 }
                }
            }
        },
        {
            "name": "android_scroll",
            "description": "ARTEMIS-style cardinal scroll (up, down, left, right) anchored away from edge-back gestures so feeds, sound pickers, and galleries never skip items.",
            "inputSchema": {
                "type": "object",
                "required": ["direction"],
                "properties": {
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "distance": { "type": "number", "default": 0.45, "description": "Fraction of screen size to scroll (0.15..0.85)" },
                    "duration_ms": { "type": "integer", "default": 550 },
                    "times": { "type": "integer", "default": 1 },
                    "humanize": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "android_swipe",
            "description": "Swipe from (x1, y1) to (x2, y2). Pass humanize=true for natural jitter.",
            "inputSchema": {
                "type": "object",
                "required": ["x1", "y1", "x2", "y2"],
                "properties": {
                    "x1": { "type": "integer" },
                    "y1": { "type": "integer" },
                    "x2": { "type": "integer" },
                    "y2": { "type": "integer" },
                    "duration_ms": { "type": "integer", "default": 300 },
                    "expect_frame_id": { "type": "integer" },
                    "humanize": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "android_set_clipboard",
            "description": "Copy UTF-8 text (Cyrillic, multiline captions, emoji, #hashtags) straight into the Android clipboard, with optional immediate paste (KEYCODE_PASTE). Eliminates Telegram Saved Messages.",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "paste": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "android_send_post",
            "description": "1-call social/media handoff: pushes a local video/image to /sdcard/DCIM/droidagent/ (so it appears first in gallery), copies caption + hashtags to the Android clipboard, and optionally launches the target app (e.g. TikTok/Instagram/YouTube).",
            "inputSchema": {
                "type": "object",
                "required": ["media_path"],
                "properties": {
                    "media_path": { "type": "string", "description": "Local path to video/image file (.mp4, .mov, .png, .jpg)" },
                    "caption": { "type": "string", "default": "" },
                    "hashtags": { "type": "string", "default": "" },
                    "launch_package": { "type": "string", "description": "Optional app package to launch right after staging media + clipboard" },
                    "remote_dir": { "type": "string", "default": "/sdcard/DCIM/droidagent" }
                }
            }
        },
        {
            "name": "android_push_media",
            "description": "Push a local video/image (e.g. .mp4, .png, .jpg) to the phone gallery (/sdcard/DCIM/droidagent/), refresh timestamp, and trigger Android media scanner so it appears first in TikTok/Instagram/Gallery.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Local path to video/image file on host" },
                    "remote_dir": { "type": "string", "default": "/sdcard/DCIM/droidagent" },
                    "scan": { "type": "boolean", "default": true }
                }
            }
        },
        {
            "name": "android_wake_screen",
            "description": "Wake the device screen if asleep, report battery/thermal state, optionally enable USB stay-awake and perform a simple swipe-to-unlock gesture.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "stay_awake": { "type": "boolean", "default": false },
                    "swipe_unlock": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "android_list_apps",
            "description": "List installed Android app package names (user apps by default) with optional substring filter so agents never guess package IDs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "include_system": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "android_read_notifications",
            "description": "Read recent active notifications (title/text/package) — useful for upload-complete notices, OTPs, or login/error alerts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "package": { "type": "string" },
                    "limit": { "type": "integer", "default": 15 }
                }
            }
        },
        {
            "name": "android_wait_for_change",
            "description": "Wait until the screen actually transitions (frame_id advances) and optionally settles quietly — replaces blind sleep calls after uploads, navigation, or picker actions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timeout_ms": { "type": "integer", "default": 4000 },
                    "settle_quiet_ms": { "type": "integer", "default": 200 }
                }
            }
        },
        {
            "name": "android_type",
            "description": "Type or replace text in the focused Android input field.",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "clear": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "android_key",
            "description": "Press an Android key (home, back, enter, delete, app_switch, tab, escape, or numeric keycode).",
            "inputSchema": {
                "type": "object",
                "required": ["key"],
                "properties": { "key": { "type": ["string", "integer"] } }
            }
        },
        {
            "name": "android_launch_app",
            "description": "Launch an installed Android app by package name (enforced by allow/deny/confirm policy) and wait until its foreground window settles.",
            "inputSchema": {
                "type": "object",
                "required": ["package"],
                "properties": {
                    "package": { "type": "string" },
                    "wait_ready_ms": { "type": "integer", "default": 2500, "description": "Max ms to wait for the target app UI to appear in foreground (0 to return immediately)" }
                }
            }
        },
        {
            "name": "android_device_info",
            "description": "Return connected device serial, model, SDK level, resolution, FPS, bitrate, frame_id, and pause state.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "android_list_devices",
            "description": "List connected USB/Wi-Fi devices and emulators.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "android_pause",
            "description": "Pause agent input actions (Human Takeover).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "android_resume",
            "description": "Resume agent input actions after pause.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

struct McpState {
    rt: Option<Arc<AgentRuntime>>,
    mirror_url: Option<String>,
}

impl McpState {
    async fn ensure_runtime(&mut self) -> Result<Arc<AgentRuntime>> {
        if let Some(ref rt) = self.rt {
            if !rt.is_disconnected() {
                return Ok(rt.clone());
            }
            // Underlying on-device server or socket died (USB flicker, adb restart, parallel session):
            // drop dead runtime cleanly and auto-reconnect!
            self.rt = None;
            self.mirror_url = None;
        }
        let policy = match std::env::var("DROIDAGENT_POLICY") {
            Ok(p) if !p.is_empty() => Policy::from_toml(&PathBuf::from(p))?,
            _ => Policy::from_env(),
        };
        let serial = std::env::var("DROIDAGENT_SERIAL").ok();
        let display_id = std::env::var("DROIDAGENT_DISPLAY_ID")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let rt = AgentRuntime::start(serial.as_deref(), display_id, 0, 8_000_000, 60, policy).await?;
        let _ = rt.video.wait_first_frame(Duration::from_secs(3)).await;
        self.rt = Some(rt.clone());
        Ok(rt)
    }

    async fn dispatch_with_reconnect(&mut self, name: &str, args: Value) -> Result<Vec<Value>> {
        match self.dispatch(name, args.clone()).await {
            Ok(v) => Ok(v),
            Err(e) if is_transport_error(&e) => {
                // Auto-heal once if socket dropped (e.g. os error 10053/10054, BrokenPipe, EOF)
                self.rt = None;
                self.mirror_url = None;
                self.dispatch(name, args).await
            }
            Err(e) => Err(e),
        }
    }

    async fn dispatch(&mut self, name: &str, args: Value) -> Result<Vec<Value>> {
        if name == "android_list_devices" {
            let adb = find_adb()?;
            let devs = list_devices(&adb)?;
            return Ok(vec![json!({
                "type": "text",
                "text": serde_json::to_string(&json!({ "devices": devs }))?
            })]);
        }

        let rt = self.ensure_runtime().await?;

        if name == "android_diagnose" {
            let pkg = args.get("package").and_then(|v| v.as_str()).map(|s| s.to_string());
            let include_img = args.get("include_image").and_then(|v| v.as_bool()).unwrap_or(true);
            let include_ui = args.get("include_ui").and_then(|v| v.as_bool()).unwrap_or(true);
            let include_motion = args.get("include_motion").and_then(|v| v.as_bool()).unwrap_or(false);
            let motion_ms = args.get("motion_interval_ms").and_then(|v| v.as_u64()).unwrap_or(320);
            let quality = args.get("quality").and_then(|v| v.as_u64()).unwrap_or(78) as u8;
            let max_size = args.get("max_size").and_then(|v| v.as_u64()).unwrap_or(1080) as u32;

            let (report, ui_tree) = rt.diagnose(pkg, include_ui).await?;
            let auto_grid = args
                .get("draw_grid")
                .and_then(|v| v.as_bool())
                .unwrap_or(report.env.mode == crate::diagnostics::AppMode::GameCanvas);
            let md = crate::diagnostics::format_ai_review_markdown(&report, None, None);

            let mut payload = json!({
                "markdown_summary": md,
                "report": report,
                "grid_overlay": auto_grid,
            });
            if include_ui && report.env.mode != crate::diagnostics::AppMode::GameCanvas {
                payload["ui_tree"] = ui_tree;
            }
            let mut content = vec![json!({ "type": "text", "text": payload.to_string() })];

            if include_img {
                if let Ok((jpeg, _)) = rt.video.grab_jpeg_with_grid(quality, max_size, auto_grid) {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
                    content.push(json!({
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/jpeg"
                    }));
                }
            }
            if include_motion {
                if let Ok((sb_jpg, _, _, _)) = rt
                    .video
                    .capture_motion_storyboard_jpeg(motion_ms, 74, 520)
                    .await
                {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&sb_jpg);
                    content.push(json!({
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/jpeg"
                    }));
                }
            }
            return Ok(content);
        }

        if name == "android_motion_storyboard" {
            let interval_ms = args.get("interval_ms").and_then(|v| v.as_u64()).unwrap_or(320);
            let quality = args.get("quality").and_then(|v| v.as_u64()).unwrap_or(76) as u8;
            let tile_max = args.get("tile_max_dim").and_then(|v| v.as_u64()).unwrap_or(540) as u32;
            let (jpeg, w, h, fids) = rt
                .video
                .capture_motion_storyboard_jpeg(interval_ms, quality, tile_max)
                .await?;
            let meta = json!({
                "ok": true,
                "layout": "2x2",
                "interval_ms": interval_ms,
                "width": w,
                "height": h,
                "frame_ids": fids,
                "bytes": jpeg.len()
            });
            let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
            return Ok(vec![
                json!({ "type": "text", "text": meta.to_string() }),
                json!({ "type": "image", "data": b64, "mimeType": "image/jpeg" }),
            ]);
        }

        if name == "android_observe" {
            let quiet = args
                .get("settle_quiet_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if quiet > 0 {
                let _ = rt.video.wait_stable(quiet, 1500).await;
            }
            let quality = args.get("quality").and_then(|v| v.as_u64()).unwrap_or(75) as u8;
            let max_size = args.get("max_size").and_then(|v| v.as_u64()).unwrap_or(1080) as u32;
            let max_nodes = args.get("max_nodes").and_then(|v| v.as_u64()).unwrap_or(250) as u32;
            let draw_grid = args.get("draw_grid").and_then(|v| v.as_bool()).unwrap_or(false);
            let include_ui = args.get("include_ui").and_then(|v| v.as_bool()).unwrap_or(true);
            let include_img = args
                .get("include_image")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);

            let (jpeg, meta) = if include_img {
                rt.video.grab_jpeg_with_grid(quality, max_size, draw_grid)?
            } else {
                (Vec::new(), rt.video.meta())
            };
            let ui_tree = if include_ui {
                rt.ui_dump(max_nodes, 25).await?
            } else {
                json!({})
            };
            let summary = json!({
                "frame_id": meta.frame_id,
                "width": meta.device_width,
                "height": meta.device_height,
                "fps": meta.fps,
                "changed_ratio": meta.changed_ratio,
                "screenshot_bytes": jpeg.len(),
                "ui_tree": ui_tree,
            });
            let mut content = vec![json!({ "type": "text", "text": summary.to_string() })];
            if include_img {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
                content.push(json!({
                    "type": "image",
                    "data": b64,
                    "mimeType": "image/jpeg"
                }));
            }
            return Ok(content);
        }

        let res: Value = match name {
            "android_tap_element" => rt.tap_element(args).await?,
            "android_type_into" => rt.type_into(args).await?,
            "android_wait_for" => {
                let timeout_ms = args
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(8000);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let mut out = json!({ "ok": false, "found": false, "count": 0, "matches": [] });
                while Instant::now() < deadline {
                    let r = rt.rpc("node.find", args.clone()).await?;
                    if r.get("count").and_then(|v| v.as_u64()).unwrap_or(0) > 0 {
                        out = json!({
                            "ok": true,
                            "found": true,
                            "count": r.get("count"),
                            "matches": r.get("matches")
                        });
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
                out
            }
            "android_handle_dialog" => {
                let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("allow");
                let tap = args.get("tap").and_then(|v| v.as_bool()).unwrap_or(true);
                rt.handle_dialog(act, tap).await?
            }
            "android_assert_state" => {
                let tree = rt.ui_dump(300, 25).await?;
                let pkg = tree.get("pkg").and_then(|v| v.as_str()).unwrap_or("");
                let nodes = tree
                    .get("nodes")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut checks = serde_json::Map::new();
                if let Some(ep) = args.get("expect_package").and_then(|v| v.as_str()) {
                    checks.insert("package_match".into(), json!(pkg == ep));
                }
                if let Some(et) = args.get("expect_text").and_then(|v| v.as_str()) {
                    let needle = et.to_lowercase();
                    let found = nodes.iter().any(|n| {
                        n.as_array()
                            .map(|a| {
                                a.get(1)
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_lowercase()
                                    .contains(&needle)
                                    || a.get(2)
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_lowercase()
                                        .contains(&needle)
                            })
                            .unwrap_or(false)
                    });
                    checks.insert("text_present".into(), json!(found));
                }
                if let Some(er) = args.get("expect_rid").and_then(|v| v.as_str()) {
                    let needle = er.to_lowercase();
                    let found = nodes.iter().any(|n| {
                        n.as_array()
                            .and_then(|a| a.get(3))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&needle)
                    });
                    checks.insert("rid_present".into(), json!(found));
                }
                let ok = checks.values().all(|v| v.as_bool() == Some(true));
                json!({
                    "ok": ok,
                    "checks": checks,
                    "package": pkg,
                    "node_count": nodes.len()
                })
            }
            "android_logcat" => {
                let pkg = args.get("package").and_then(|v| v.as_str()).map(|s| s.to_string());
                let (rep, _) = rt.diagnose(pkg, false).await?;
                json!({ "ok": true, "package": rep.env.package, "logs": rep.logs })
            }
            "android_perf_vitals" => {
                let pkg = args.get("package").and_then(|v| v.as_str()).map(|s| s.to_string());
                let (rep, _) = rt.diagnose(pkg, false).await?;
                json!({ "ok": true, "env": rep.env, "perf": rep.perf })
            }
            "android_ux_audit" => {
                let (rep, _) = rt.diagnose(None, true).await?;
                json!({
                    "ok": true,
                    "package": rep.env.package,
                    "mode": rep.env.mode,
                    "node_count": rep.node_count,
                    "clickable_count": rep.clickable_count,
                    "rid_count": rep.rid_count,
                    "issues": rep.ux_issues
                })
            }
            "android_compose_audit" => rt.compose_audit().await?,
            "android_save_clip" => {
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing path"))?;
                let secs = args.get("seconds").and_then(|v| v.as_u64()).unwrap_or(15);
                let data = rt.video.export_clip_h264(secs)?;
                std::fs::write(path, &data)?;
                json!({ "ok": true, "path": path, "bytes": data.len(), "seconds": secs })
            }
            "android_open_mirror" => {
                let url = if let Some(ref u) = self.mirror_url {
                    u.clone()
                } else {
                    let port = args.get("port").and_then(|v| v.as_u64()).unwrap_or(8765) as u16;
                    let (bound, _) = start_web_server(rt.clone(), "127.0.0.1", port).await?;
                    let u = format!("http://127.0.0.1:{bound}");
                    self.mirror_url = Some(u.clone());
                    u
                };
                let tab = args
                    .get("browser_tab")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                launch_desktop_window(&url, 440, 920, tab);
                json!({ "ok": true, "url": url })
            }
            "android_tap" => {
                let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let dur = args.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(40) as u32;
                let exp = args.get("expect_frame_id").and_then(|v| v.as_u64());
                let humanize = args.get("humanize").and_then(|v| v.as_bool()).unwrap_or(false);
                rt.tap_ex(x, y, dur, exp, false, humanize).await?
            }
            "android_long_press" => {
                let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let dur = args.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(850) as u32;
                rt.tap_ex(x, y, dur, None, false, false).await?
            }
            "android_scroll" => {
                let dir = args
                    .get("direction")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing direction"))?;
                let dist = args.get("distance").and_then(|v| v.as_f64()).unwrap_or(0.45) as f32;
                let dur = args.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(550) as u32;
                let times = args.get("times").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                let humanize = args.get("humanize").and_then(|v| v.as_bool()).unwrap_or(false);
                rt.scroll_direction(dir, dist, dur, times, humanize).await?
            }
            "android_swipe" => {
                let x1 = args.get("x1").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let y1 = args.get("y1").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let x2 = args.get("x2").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let y2 = args.get("y2").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let dur = args.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(300) as u32;
                let exp = args.get("expect_frame_id").and_then(|v| v.as_u64());
                let humanize = args.get("humanize").and_then(|v| v.as_bool()).unwrap_or(false);
                rt.swipe_ex(x1, y1, x2, y2, dur, exp, false, humanize).await?
            }
            "android_set_clipboard" => {
                let txt = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing text"))?;
                let paste = args.get("paste").and_then(|v| v.as_bool()).unwrap_or(false);
                rt.set_clipboard(txt, paste, false).await?
            }
            "android_send_post" => {
                let media_path = args
                    .get("media_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing media_path"))?;
                let remote_dir = args
                    .get("remote_dir")
                    .and_then(|v| v.as_str())
                    .unwrap_or("/sdcard/DCIM/droidagent")
                    .to_string();
                let caption = args.get("caption").and_then(|v| v.as_str()).unwrap_or("").trim();
                let hashtags = args.get("hashtags").and_then(|v| v.as_str()).unwrap_or("").trim();
                let launch_pkg = args
                    .get("launch_package")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());

                let local_pb = PathBuf::from(media_path);
                let rt_c = rt.clone();
                let push_res = tokio::task::spawn_blocking(move || {
                    rt_c.session.push_media(&local_pb, &remote_dir, true)
                })
                .await??;

                let full_text = match (caption.is_empty(), hashtags.is_empty()) {
                    (false, false) => format!("{caption}\n\n{hashtags}"),
                    (false, true) => caption.to_string(),
                    (true, false) => hashtags.to_string(),
                    (true, true) => String::new(),
                };
                let clipboard_ok = if !full_text.is_empty() {
                    rt.set_clipboard(&full_text, false, false)
                        .await
                        .map(|v| v.get("ok").and_then(|x| x.as_bool()).unwrap_or(true))
                        .unwrap_or(false)
                } else {
                    false
                };

                let launched = if let Some(pkg) = launch_pkg {
                    Some(rt.launch_app(&pkg, 2500).await?)
                } else {
                    None
                };

                json!({
                    "ok": true,
                    "media": push_res,
                    "clipboard_copied": clipboard_ok,
                    "clipboard_chars": full_text.chars().count(),
                    "launched": launched
                })
            }
            "android_push_media" => {
                let local = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing path"))?;
                let remote_dir = args
                    .get("remote_dir")
                    .and_then(|v| v.as_str())
                    .unwrap_or("/sdcard/DCIM/droidagent")
                    .to_string();
                let scan = args.get("scan").and_then(|v| v.as_bool()).unwrap_or(true);
                let local_pb = PathBuf::from(local);
                let rt_c = rt.clone();
                tokio::task::spawn_blocking(move || {
                    rt_c.session.push_media(&local_pb, &remote_dir, scan)
                })
                .await??
            }
            "android_wake_screen" => {
                let stay_awake = args.get("stay_awake").and_then(|v| v.as_bool()).unwrap_or(false);
                let swipe_unlock = args
                    .get("swipe_unlock")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let rt_c = rt.clone();
                let (was_awake, awake, battery_pct, battery_temp_c) =
                    tokio::task::spawn_blocking(move || rt_c.session.wake_screen(stay_awake))
                        .await??;
                if swipe_unlock {
                    let meta = rt.video.meta();
                    let w = meta.device_width.max(rt.session.width) as i32;
                    let h = meta.device_height.max(rt.session.height) as i32;
                    let _ = rt
                        .swipe_ex(w / 2, h * 82 / 100, w / 2, h * 25 / 100, 320, None, false, false)
                        .await;
                }
                json!({
                    "ok": true,
                    "was_awake": was_awake,
                    "awake": awake,
                    "stay_awake": stay_awake,
                    "battery_pct": battery_pct,
                    "battery_temp_c": battery_temp_c
                })
            }
            "android_list_apps" => {
                let query = args.get("query").and_then(|v| v.as_str()).map(|s| s.to_string());
                let include_system = args
                    .get("include_system")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let rt_c = rt.clone();
                let pkgs = tokio::task::spawn_blocking(move || {
                    rt_c.session.list_apps(query.as_deref(), include_system)
                })
                .await??;
                json!({ "ok": true, "count": pkgs.len(), "packages": pkgs })
            }
            "android_read_notifications" => {
                let pkg = args.get("package").and_then(|v| v.as_str()).map(|s| s.to_string());
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(15) as usize;
                let rt_c = rt.clone();
                let items = tokio::task::spawn_blocking(move || {
                    rt_c.session.read_notifications(pkg.as_deref(), limit)
                })
                .await??;
                json!({ "ok": true, "count": items.len(), "notifications": items })
            }
            "android_wait_for_change" => {
                let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(4000);
                let settle_ms = args
                    .get("settle_quiet_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(200);
                let start_fid = rt.video.meta().frame_id;
                let t0 = Instant::now();
                let deadline = t0 + Duration::from_millis(timeout_ms.clamp(200, 15_000));
                let mut changed = false;
                while Instant::now() < deadline {
                    if rt.video.meta().frame_id > start_fid {
                        changed = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(60)).await;
                }
                if settle_ms > 0 {
                    let _ = rt.video.wait_stable(settle_ms, 1200).await;
                }
                let end_fid = rt.video.meta().frame_id;
                json!({
                    "ok": true,
                    "changed": changed,
                    "old_frame_id": start_fid,
                    "new_frame_id": end_fid,
                    "elapsed_ms": t0.elapsed().as_millis() as u64
                })
            }
            "android_type" => {
                let txt = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let clear = args.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
                rt.input_text(txt, clear, false).await?
            }
            "android_key" => {
                let k = args.get("key").cloned().unwrap_or(json!(0));
                rt.press_key(&k, false).await?
            }
            "android_launch_app" => {
                let pkg = args
                    .get("package")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing package"))?;
                let wait_ms = args
                    .get("wait_ready_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(2500);
                rt.launch_app(pkg, wait_ms).await?
            }
            "android_device_info" => rt.device_info().await?,
            "android_pause" => rt.pause("mcp"),
            "android_resume" => rt.resume(),
            other => return Err(anyhow!("Unknown tool: {other}")),
        };
        Ok(vec![json!({ "type": "text", "text": res.to_string() })])
    }
}

pub async fn run_mcp_stdio() -> Result<()> {
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut state = McpState {
        rt: None,
        mirror_url: None,
    };
    let mut line = String::new();

    loop {
        line.clear();
        let n = stdin.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let Some(req_id) = req.get("id").cloned() else {
            continue; // notification
        };
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "droidagent", "version": "1.2.1" }
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "tools": tools_schema() }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
            "tools/call" => {
                let tname = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let targs = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match state.dispatch_with_reconnect(tname, targs).await {
                    Ok(content) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "content": content, "isError": false }
                    }),
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": e.to_string() }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };

        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        stdout.write_all(out.as_bytes()).await?;
        stdout.flush().await?;
    }
    Ok(())
}

fn is_transport_error(err: &anyhow::Error) -> bool {
    let msg = err.to_string().to_lowercase();
    msg.contains("control socket closed")
        || msg.contains("10053")
        || msg.contains("10054")
        || msg.contains("broken pipe")
        || msg.contains("connection reset")
        || msg.contains("connection aborted")
        || msg.contains("unexpected eof")
        || msg.contains("eof")
}
