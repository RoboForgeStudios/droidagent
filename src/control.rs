use crate::adb::ServerSession;
use crate::policy::{Policy, Verdict};
use crate::video::VideoHub;
use anyhow::{anyhow, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, Mutex as AsyncMutex};

#[derive(Debug, Clone, Serialize)]
pub struct HudEvent {
    pub seq: u64,
    pub ts: f64,
    pub kind: String,
    pub data: Value,
}

struct CtrlConn {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

pub struct AgentRuntime {
    pub session: ServerSession,
    pub video: Arc<VideoHub>,
    pub policy: Policy,
    conn: AsyncMutex<CtrlConn>,
    next_id: AtomicU64,
    paused: AtomicBool,
    disconnected: AtomicBool,
    event_seq: AtomicU64,
    events: Mutex<VecDeque<HudEvent>>,
    last_ui: Mutex<Value>,
    pub hud_tx: broadcast::Sender<HudEvent>,
}

impl AgentRuntime {
    pub async fn start(
        serial: Option<&str>,
        display_id: u32,
        max_size: u32,
        bit_rate: u32,
        max_fps: u32,
        policy: Policy,
    ) -> Result<Arc<Self>> {
        let session = ServerSession::start(serial, display_id, max_size, bit_rate, max_fps)?;
        let video = VideoHub::start(session.video_port, session.width, session.height);

        let stream = loop {
            match TcpStream::connect(("127.0.0.1", session.ctrl_port)).await {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    break s;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(30)).await,
            }
        };
        let (r, w) = stream.into_split();
        let (hud_tx, _) = broadcast::channel::<HudEvent>(128);

        let rt = Arc::new(Self {
            session,
            video,
            policy,
            conn: AsyncMutex::new(CtrlConn {
                reader: BufReader::new(r),
                writer: w,
            }),
            next_id: AtomicU64::new(1),
            paused: AtomicBool::new(false),
            disconnected: AtomicBool::new(false),
            event_seq: AtomicU64::new(0),
            events: Mutex::new(VecDeque::with_capacity(128)),
            last_ui: Mutex::new(json!({})),
            hud_tx,
        });

        rt.emit(
            "connected",
            json!({
                "serial": rt.session.serial,
                "width": rt.session.width,
                "height": rt.session.height,
                "display_id": rt.session.display_id
            }),
        );
        Ok(rt)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Relaxed) || !self.video.is_stream_alive()
    }

    pub fn pause(&self, reason: &str) -> Value {
        self.paused.store(true, Ordering::Relaxed);
        self.emit("paused", json!({ "reason": reason }));
        json!({ "ok": true, "paused": true, "reason": reason })
    }

    pub fn resume(&self) -> Value {
        self.paused.store(false, Ordering::Relaxed);
        self.emit("resumed", json!({}));
        json!({ "ok": true, "paused": false })
    }

    pub fn recent_events(&self) -> Vec<HudEvent> {
        self.events.lock().unwrap().iter().cloned().collect()
    }

    pub fn latest_event_seq(&self) -> u64 {
        self.event_seq.load(Ordering::Relaxed)
    }

    pub fn last_ui(&self) -> Value {
        self.last_ui.lock().unwrap().clone()
    }

    pub fn emit(&self, kind: &str, data: Value) {
        let seq = self.event_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let ev = HudEvent {
            seq,
            ts,
            kind: kind.to_string(),
            data,
        };
        {
            let mut q = self.events.lock().unwrap();
            if q.len() >= 100 {
                q.pop_front();
            }
            q.push_back(ev.clone());
        }
        let _ = self.hud_tx.send(ev);
    }

    fn guard_input(&self, from_human: bool) -> Result<()> {
        if from_human {
            return Ok(());
        }
        if self.is_paused() {
            return Err(anyhow!("PAUSED_BY_HUMAN"));
        }
        if !self.policy.check_rate_limit() {
            return Err(anyhow!("RATE_LIMITED"));
        }
        Ok(())
    }

    pub async fn rpc(&self, cmd: &str, mut params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Some(obj) = params.as_object_mut() {
            obj.insert("id".into(), json!(id));
            obj.insert("cmd".into(), json!(cmd));
            obj.entry("display_id")
                .or_insert_with(|| json!(self.session.display_id));
        }
        let mut line = serde_json::to_string(&params)?;
        line.push('\n');

        let mut c = self.conn.lock().await;
        if let Err(e) = c.writer.write_all(line.as_bytes()).await {
            self.disconnected.store(true, Ordering::Relaxed);
            return Err(e.into());
        }
        if let Err(e) = c.writer.flush().await {
            self.disconnected.store(true, Ordering::Relaxed);
            return Err(e.into());
        }

        let mut resp_line = String::new();
        let n = match c.reader.read_line(&mut resp_line).await {
            Ok(n) => n,
            Err(e) => {
                self.disconnected.store(true, Ordering::Relaxed);
                return Err(e.into());
            }
        };
        if n == 0 {
            self.disconnected.store(true, Ordering::Relaxed);
            return Err(anyhow!("Control socket closed"));
        }
        let val: Value = serde_json::from_str(&resp_line)?;
        if val.get("ok").and_then(|v| v.as_bool()) == Some(false) {
            let code = val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("ERROR");
            return Err(anyhow!("{code}: {val}"));
        }
        Ok(val)
    }

    /// Fire-and-forget live touch for zero-latency 60 FPS mouse drag/scroll!
    pub async fn touch_live(&self, action: &str, x: f64, y: f64) -> Result<()> {
        let line = format!(
            "{{\"cmd\":\"input.touch\",\"action\":\"{action}\",\"x\":{x:.1},\"y\":{y:.1},\"display_id\":{}}}\n",
            self.session.display_id
        );
        let mut c = self.conn.lock().await;
        c.writer.write_all(line.as_bytes()).await?;
        c.writer.flush().await?;
        Ok(())
    }

    pub async fn scroll_live(&self, x: f64, y: f64, h: f64, v: f64) -> Result<()> {
        let line = format!(
            "{{\"cmd\":\"input.scroll\",\"x\":{x:.1},\"y\":{y:.1},\"h\":{h:.2},\"v\":{v:.2},\"display_id\":{}}}\n",
            self.session.display_id
        );
        let mut c = self.conn.lock().await;
        c.writer.write_all(line.as_bytes()).await?;
        c.writer.flush().await?;
        Ok(())
    }

    pub async fn request_keyframe(&self) {
        let _ = self.rpc("video.keyframe", json!({})).await;
    }

    pub async fn device_info(&self) -> Result<Value> {
        let mut info = self.rpc("device.info", json!({})).await?;
        let meta = self.video.meta();
        if let Some(obj) = info.as_object_mut() {
            obj.insert("serial".into(), json!(self.session.serial));
            obj.insert("paused".into(), json!(self.is_paused()));
            obj.insert("frame_id".into(), json!(meta.frame_id));
            obj.insert("fps".into(), json!(meta.fps));
            obj.insert("bitrate_kbps".into(), json!(meta.bitrate_kbps));
        }
        Ok(info)
    }

    pub async fn ui_dump(&self, max_nodes: u32, max_depth: u32) -> Result<Value> {
        let resp = self
            .rpc(
                "ui.dump",
                json!({ "max_nodes": max_nodes, "max_depth": max_depth }),
            )
            .await?;
        let tree = resp.get("ui_tree").cloned().unwrap_or_else(|| json!({}));
        *self.last_ui.lock().unwrap() = tree.clone();
        Ok(tree)
    }

    pub async fn tap(
        &self,
        x: i32,
        y: i32,
        duration_ms: u32,
        expect_frame_id: Option<u64>,
        from_human: bool,
    ) -> Result<Value> {
        self.guard_input(from_human)?;
        if let Some(exp) = expect_frame_id {
            let cur = self.video.meta().frame_id;
            if cur != exp {
                return Err(anyhow!(
                    "STALE_SCREEN: expected_frame_id={exp}, current_frame_id={cur}"
                ));
            }
        }
        let resp = self
            .rpc("input.tap", json!({ "x": x, "y": y, "duration_ms": duration_ms }))
            .await?;
        self.emit(
            "tap",
            json!({ "x": x, "y": y, "source": if from_human { "human" } else { "agent" } }),
        );
        Ok(resp)
    }

    pub async fn swipe(
        &self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        duration_ms: u32,
        expect_frame_id: Option<u64>,
        from_human: bool,
    ) -> Result<Value> {
        self.guard_input(from_human)?;
        if let Some(exp) = expect_frame_id {
            let cur = self.video.meta().frame_id;
            if cur != exp {
                return Err(anyhow!(
                    "STALE_SCREEN: expected_frame_id={exp}, current_frame_id={cur}"
                ));
            }
        }
        let resp = self
            .rpc(
                "input.swipe",
                json!({ "x1": x1, "y1": y1, "x2": x2, "y2": y2, "duration_ms": duration_ms }),
            )
            .await?;
        self.emit(
            "swipe",
            json!({
                "x1": x1, "y1": y1, "x2": x2, "y2": y2,
                "source": if from_human { "human" } else { "agent" }
            }),
        );
        Ok(resp)
    }

    pub async fn press_key(&self, key: &Value, from_human: bool) -> Result<Value> {
        self.guard_input(from_human)?;
        let code = if let Some(n) = key.as_i64() {
            n as i32
        } else if let Some(s) = key.as_str() {
            match s.to_lowercase().as_str() {
                "home" => 3,
                "back" => 4,
                "call" => 5,
                "end_call" => 6,
                "up" => 19,
                "down" => 20,
                "left" => 21,
                "right" => 22,
                "center" => 23,
                "volume_up" => 24,
                "volume_down" => 25,
                "power" => 26,
                "tab" => 61,
                "space" => 62,
                "enter" => 66,
                "delete" | "backspace" => 67,
                "escape" => 111,
                "app_switch" | "recents" => 187,
                other => other.parse::<i32>().unwrap_or(0),
            }
        } else {
            0
        };
        let resp = self.rpc("input.key", json!({ "keycode": code })).await?;
        self.emit(
            "key",
            json!({ "key": key, "keycode": code, "source": if from_human { "human" } else { "agent" } }),
        );
        Ok(resp)
    }

    pub async fn input_text(&self, text: &str, clear: bool, from_human: bool) -> Result<Value> {
        self.guard_input(from_human)?;
        let cmd = if clear { "input.replace_text" } else { "input.text" };
        let resp = self.rpc(cmd, json!({ "text": text, "clear": clear })).await?;
        self.emit("text", json!({ "len": text.len(), "clear": clear }));
        Ok(resp)
    }

    pub async fn launch_app(&self, package: &str, wait_ready_ms: u64) -> Result<Value> {
        match self.policy.check_package(package) {
            Verdict::Deny => return Err(anyhow!("POLICY_DENIED: {package}")),
            Verdict::Confirm => return Err(anyhow!("CONFIRM_REQUIRED: {package}")),
            Verdict::Allow => {}
        }
        let t0 = std::time::Instant::now();
        let ok = self.session.launch_app(package);
        let mut settled = false;
        if ok && wait_ready_ms > 0 {
            let deadline = t0 + Duration::from_millis(wait_ready_ms.min(8000));
            let mut first_pkg_seen: Option<std::time::Instant> = None;
            while std::time::Instant::now() < deadline {
                if let Ok(tree) = self.ui_dump(80, 12).await {
                    let cur_pkg = tree.get("pkg").and_then(|v| v.as_str()).unwrap_or("");
                    let count = tree.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                    if cur_pkg == package {
                        let seen_at = *first_pkg_seen.get_or_insert_with(std::time::Instant::now);
                        if count >= 2 || seen_at.elapsed() >= Duration::from_millis(250) {
                            // Brief settle so first rendered H.264 frame arrives before immediate diagnose/observe
                            tokio::time::sleep(Duration::from_millis(180)).await;
                            settled = true;
                            break;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let settle_ms = t0.elapsed().as_millis() as u64;
        self.emit(
            "launch",
            json!({ "package": package, "ok": ok, "settled": settled, "settle_ms": settle_ms }),
        );
        Ok(json!({ "ok": ok, "package": package, "settled": settled, "settle_ms": settle_ms }))
    }

    pub async fn tap_element(&self, params: Value) -> Result<Value> {
        self.guard_input(false)?;
        let resp = self.rpc("node.tap", params.clone()).await?;
        let label = params
            .get("text")
            .or_else(|| params.get("rid"))
            .or_else(|| params.get("desc"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        self.emit(
            "tap",
            json!({
                "x": resp.get("x"),
                "y": resp.get("y"),
                "label": label,
                "source": "agent"
            }),
        );
        Ok(resp)
    }

    pub async fn type_into(&self, params: Value) -> Result<Value> {
        self.guard_input(false)?;
        let resp = self.rpc("node.type", params.clone()).await?;
        self.emit(
            "text",
            json!({ "target": params.get("rid").or_else(|| params.get("text")).unwrap_or(&json!("focused")) }),
        );
        Ok(resp)
    }

    pub async fn handle_dialog(&self, action: &str, tap: bool) -> Result<Value> {
        if tap {
            self.guard_input(false)?;
        }
        let resp = self
            .rpc("dialog.handle", json!({ "action": action, "tap": tap }))
            .await?;
        if resp.get("tapped").and_then(|v| v.as_bool()) == Some(true) {
            self.emit(
                "dialog",
                json!({
                    "action": action,
                    "matched": resp.get("matched_text"),
                    "x": resp.get("center_x"),
                    "y": resp.get("center_y")
                }),
            );
        }
        Ok(resp)
    }

    pub async fn compose_audit(&self) -> Result<Value> {
        let tree = self.ui_dump(400, 30).await?;
        let nodes = tree
            .get("nodes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let rid_count = tree.get("rid_count").and_then(|v| v.as_u64()).unwrap_or(0);
        let likely_compose = tree
            .get("likely_compose")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let clickable = nodes
            .iter()
            .filter(|n| {
                n.as_array()
                    .and_then(|a| a.get(6))
                    .and_then(|f| f.as_u64())
                    .map(|f| (f & 1) != 0)
                    .unwrap_or(false)
            })
            .count();
        let needs_fix = (likely_compose || rid_count == 0) && nodes.len() >= 3;
        Ok(json!({
            "ok": true,
            "package": tree.get("pkg").unwrap_or(&json!("")),
            "display_id": tree.get("display_id").unwrap_or(&json!(0)),
            "node_count": nodes.len(),
            "clickable_count": clickable,
            "resource_id_count": rid_count,
            "likely_compose": likely_compose,
            "sparse_tree": tree.get("sparse").unwrap_or(&json!(false)),
            "recommendation": if needs_fix {
                "Add Modifier.semantics { testTagsAsResourceId = true } on root (and inside Dialog/ModalBottomSheet) + Modifier.testTag(\"...\") on interactive composables."
            } else {
                "UI tree exposes resource IDs cleanly."
            }
        }))
    }

    /// Collect full-picture app/game diagnostic report (AppMode, gfxinfo Jank/p95, meminfo, thermal,
    /// PID-filtered logcat, deterministic UX & WCAG contrast audit) in ~80-120ms.
    pub async fn diagnose(&self, hint_pkg: Option<String>, include_ui: bool) -> Result<(crate::diagnostics::DiagnoseReport, Value)> {
        let mut ui_tree = if include_ui {
            self.ui_dump(350, 28).await?
        } else {
            self.last_ui()
        };
        let meta = self.video.meta();
        let rgba = self.video.grab_rgba_snapshot();
        let adb = self.session.adb.clone();
        let serial = self.session.serial.clone();
        let explicit_pkg = hint_pkg
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let ui_clone = ui_tree.clone();
        let mut report = tokio::task::spawn_blocking(move || {
            let rgba_ref = rgba.as_ref().map(|(w, h, b)| (*w, *h, b.as_slice()));
            crate::diagnostics::collect_device_telemetry(
                &adb,
                &serial,
                explicit_pkg.as_deref(),
                &meta,
                &ui_clone,
                rgba_ref,
            )
        })
        .await?;

        // Transition sync guard: if ui_dump caught the previous launcher/screen while dumpsys already
        // reflects the newly focused package, briefly wait for UiAutomation to catch up and resync!
        if include_ui && !report.env.package.is_empty() {
            let target_pkg = report.env.package.clone();
            let ui_pkg = ui_tree.get("pkg").and_then(|v| v.as_str()).unwrap_or("");
            if ui_pkg != target_pkg {
                for _ in 0..4 {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    if let Ok(fresh) = self.ui_dump(350, 28).await {
                        let fp = fresh.get("pkg").and_then(|v| v.as_str()).unwrap_or("");
                        if fp == target_pkg {
                            ui_tree = fresh;
                            let meta2 = self.video.meta();
                            let rgba2 = self.video.grab_rgba_snapshot();
                            let adb2 = self.session.adb.clone();
                            let serial2 = self.session.serial.clone();
                            let ui_clone2 = ui_tree.clone();
                            let tpkg2 = target_pkg.clone();
                            report = tokio::task::spawn_blocking(move || {
                                let rgba_ref = rgba2.as_ref().map(|(w, h, b)| (*w, *h, b.as_slice()));
                                crate::diagnostics::collect_device_telemetry(
                                    &adb2,
                                    &serial2,
                                    Some(&tpkg2),
                                    &meta2,
                                    &ui_clone2,
                                    rgba_ref,
                                )
                            })
                            .await?;
                            break;
                        }
                    }
                }
            }
        }

        Ok((report, ui_tree))
    }
}
