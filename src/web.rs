use crate::control::AgentRuntime;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use tokio::net::TcpListener;

const STUDIO_HTML: &str = include_str!("../ui/index.html");

pub async fn start_web_server(
    rt: Arc<AgentRuntime>,
    host: &str,
    port: u16,
) -> anyhow::Result<(u16, tokio::task::JoinHandle<()>)> {
    let app = Router::new()
        .route("/", get(index_handler))
        .route("/ws/video", get(ws_video_handler))
        .route("/ws/ctrl", get(ws_ctrl_handler))
        .route("/api/state", get(state_handler))
        .route("/api/ui", post(ui_handler))
        .route("/api/pause", post(pause_handler))
        .route("/api/resume", post(resume_handler))
        .route("/api/dialog", post(dialog_handler))
        .route("/api/audit", get(audit_handler))
        .route("/api/clip.h264", get(clip_handler))
        .route("/api/frame.jpg", get(frame_handler))
        .with_state(rt);

    let listener = TcpListener::bind((host, port)).await?;
    let bound_port = listener.local_addr()?.port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((bound_port, handle))
}

async fn index_handler() -> Html<&'static str> {
    Html(STUDIO_HTML)
}

async fn state_handler(State(rt): State<Arc<AgentRuntime>>) -> Json<Value> {
    let meta = rt.video.meta();
    let ui = rt.last_ui();
    Json(json!({
        "ok": true,
        "serial": rt.session.serial,
        "display_id": rt.session.display_id,
        "paused": rt.is_paused(),
        "video": meta,
        "pkg": ui.get("pkg").unwrap_or(&json!("")),
        "compose_hint": ui.get("compose_hint"),
        "ui_nodes": ui.get("nodes").unwrap_or(&json!([])),
        "events": rt.recent_events(),
    }))
}

async fn ui_handler(State(rt): State<Arc<AgentRuntime>>) -> Response {
    match rt.ui_dump(300, 28).await {
        Ok(tree) => Json(json!({ "ok": true, "ui_tree": tree })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn pause_handler(State(rt): State<Arc<AgentRuntime>>) -> Json<Value> {
    Json(rt.pause("human_takeover"))
}

async fn resume_handler(State(rt): State<Arc<AgentRuntime>>) -> Json<Value> {
    Json(rt.resume())
}

async fn dialog_handler(
    State(rt): State<Arc<AgentRuntime>>,
    Json(body): Json<Value>,
) -> Response {
    let action = body
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("allow");
    match rt.handle_dialog(action, true).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn audit_handler(State(rt): State<Arc<AgentRuntime>>) -> Response {
    match rt.compose_audit().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn clip_handler(State(rt): State<Arc<AgentRuntime>>) -> Response {
    match rt.video.export_clip_h264(30) {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"droidagent-clip-30s.h264\"",
                ),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn frame_handler(State(rt): State<Arc<AgentRuntime>>) -> Response {
    match rt.video.grab_jpeg(88, 0) {
        Ok((jpeg, _)) => (
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            jpeg,
        )
            .into_response(),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn ws_video_handler(
    ws: WebSocketUpgrade,
    State(rt): State<Arc<AgentRuntime>>,
) -> Response {
    ws.on_upgrade(move |socket| handle_video_ws(socket, rt))
}

async fn handle_video_ws(mut socket: WebSocket, rt: Arc<AgentRuntime>) {
    let (init_pkts, mut rx) = rt.video.subscribe();
    // Ask hardware encoder for an immediate IDR if GOP cache is empty
    if init_pkts.len() <= 2 {
        rt.request_keyframe().await;
    }
    for pkt in init_pkts {
        if socket.send(Message::Binary(pkt)).await.is_err() {
            return;
        }
    }
    loop {
        match rx.recv().await {
            Ok(pkt) => {
                if socket.send(Message::Binary(pkt)).await.is_err() {
                    break;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                rt.request_keyframe().await;
            }
            Err(_) => break,
        }
    }
}

async fn ws_ctrl_handler(
    ws: WebSocketUpgrade,
    State(rt): State<Arc<AgentRuntime>>,
) -> Response {
    ws.on_upgrade(move |socket| handle_ctrl_ws(socket, rt))
}

async fn handle_ctrl_ws(socket: WebSocket, rt: Arc<AgentRuntime>) {
    let (mut sender, mut receiver) = socket.split();
    let mut hud_rx = rt.hud_tx.subscribe();

    let send_task = tokio::spawn(async move {
        while let Ok(ev) = hud_rx.recv().await {
            if let Ok(txt) = serde_json::to_string(&ev) {
                if sender.send(Message::Text(txt.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if let Message::Text(txt) = msg {
            if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                let kind = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match kind {
                    "touch" => {
                        let action = val.get("action").and_then(|v| v.as_str()).unwrap_or("up");
                        let x = val.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let y = val.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        if val.get("auto_pause").and_then(|v| v.as_bool()) == Some(true)
                            && action == "down"
                            && !rt.is_paused()
                        {
                            rt.pause("human_takeover");
                        }
                        let _ = rt.touch_live(action, x, y).await;
                    }
                    "scroll" => {
                        let x = val.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let y = val.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let h = val.get("h").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let v = val.get("v").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let _ = rt.scroll_live(x, y, h, v).await;
                    }
                    "key" => {
                        if let Some(k) = val.get("key") {
                            let _ = rt.press_key(k, true).await;
                        }
                    }
                    "text" => {
                        if let Some(t) = val.get("text").and_then(|v| v.as_str()) {
                            let clear = val.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
                            let _ = rt.input_text(t, clear, true).await;
                        }
                    }
                    "keyframe" => {
                        rt.request_keyframe().await;
                    }
                    _ => {}
                }
            }
        }
    }

    send_task.abort();
}

/// Launch a clean chromeless desktop app window (zero browser tabs/URL bar!) via Edge/Chrome/Brave.
pub fn launch_desktop_window(url: &str, width: u32, height: u32, browser_tab: bool) -> bool {
    if !browser_tab {
        let candidates = find_chromium_browsers();
        let profile_dir = std::env::temp_dir().join("droidagent-app-profile");
        // Pre-seed Chromium/Edge preferences so Translate / First-Run popups NEVER appear!
        let default_dir = profile_dir.join("Default");
        let _ = std::fs::create_dir_all(&default_dir);
        let prefs_path = default_dir.join("Preferences");
        if !prefs_path.exists() {
            let _ = std::fs::write(
                &prefs_path,
                r#"{"translate":{"enabled":false},"browser":{"check_default_browser":false},"profile":{"exit_type":"Normal"}}"#,
            );
        }
        for bin in candidates {
            let mut cmd = Command::new(&bin);
            cmd.arg(format!("--app={url}"))
                .arg(format!("--window-size={width},{height}"))
                .arg(format!("--user-data-dir={}", profile_dir.display()))
                .arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("--disable-sync")
                .arg("--disable-translate")
                .arg("--disable-features=Translate,TranslateUI,msEdgeTranslate,EdgeTranslate")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if cmd.spawn().is_ok() {
                return true;
            }
        }
    }
    open_default_browser(url)
}

fn find_chromium_browsers() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(windows)]
    {
        for raw in [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
        ] {
            let p = PathBuf::from(raw);
            if p.is_file() {
                out.push(p);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for raw in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ] {
            let p = PathBuf::from(raw);
            if p.is_file() {
                out.push(p);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(path_var) = std::env::var("PATH") {
            for name in ["google-chrome", "chromium", "chromium-browser", "microsoft-edge", "brave-browser"] {
                for dir in std::env::split_paths(&path_var) {
                    let p = dir.join(name);
                    if p.is_file() {
                        out.push(p);
                        break;
                    }
                }
            }
        }
    }
    out
}

fn open_default_browser(url: &str) -> bool {
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }
}
