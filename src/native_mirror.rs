use crate::control::AgentRuntime;
use anyhow::Result;
use arboard::{Clipboard, ImageData};
use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, FontId, Pos2, Rect, Sense, Stroke,
    StrokeKind, TextureHandle, TextureOptions, Vec2, ViewportCommand,
};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DRAWER_WIDTH: f32 = 320.0;

#[derive(Clone)]
struct UiNode {
    idx: usize,
    text: String,
    desc: String,
    rid: String,
    cls: String,
    bounds: [i32; 4],
    flags: u64,
}

#[derive(Clone)]
struct GhostMark {
    is_swipe: bool,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    human: bool,
    created: Instant,
}

pub fn run_native_mirror(rt: Arc<AgentRuntime>, tokio_handle: tokio::runtime::Handle) -> Result<()> {
    let dev_w = rt.session.width.max(360) as f32;
    let dev_h = rt.session.height.max(640) as f32;
    let init_h = 880.0f32;
    let init_w = (init_h * (dev_w / dev_h)).round();

    let title = format!("droidagent · {}", rt.session.serial);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([init_w, init_h])
            .with_min_inner_size([260.0, 480.0])
            .with_resizable(true),
        vsync: true,
        ..Default::default()
    };

    eframe::run_native(
        "droidagent",
        options,
        Box::new(move |cc| {
            // Wake native GPU window immediately whenever a new H.264 frame decodes!
            let ctx_clone = cc.egui_ctx.clone();
            rt.video.set_repaint_callback(Box::new(move || {
                ctx_clone.request_repaint();
            }));

            // Sleek dark studio theme
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = Color32::from_rgb(13, 16, 22);
            visuals.window_fill = Color32::from_rgb(15, 19, 27);
            visuals.extreme_bg_color = Color32::BLACK;
            cc.egui_ctx.set_visuals(visuals);

            Ok(Box::new(NativeMirrorApp::new(rt, tokio_handle)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Native mirror error: {e}"))?;

    Ok(())
}

struct NativeMirrorApp {
    rt: Arc<AgentRuntime>,
    tokio: tokio::runtime::Handle,
    texture: Option<TextureHandle>,
    rgba_buf: Vec<u8>,
    last_frame_id: u64,
    tex_w: usize,
    tex_h: usize,

    // Live UI state
    dragging: bool,
    fullscreen: bool,
    drawer_open: bool,
    xray_on: bool,
    auto_pause_on_click: bool,
    text_input: String,
    dock_alpha: f32,
    dock_show_until: Instant,

    // Toast feedback
    toast_msg: Arc<Mutex<Option<(String, Instant)>>>,

    // UI X-Ray nodes + Compose hint
    ui_nodes: Arc<Mutex<(String, Option<String>, Vec<UiNode>)>>,
    hovered_node: Option<UiNode>,

    // Ghost cursor & HUD events
    marks: Vec<GhostMark>,
    last_event_seq: u64,
}

impl NativeMirrorApp {
    fn new(rt: Arc<AgentRuntime>, tokio: tokio::runtime::Handle) -> Self {
        Self {
            rt,
            tokio,
            texture: None,
            rgba_buf: Vec::new(),
            last_frame_id: 0,
            tex_w: 1080,
            tex_h: 2340,
            dragging: false,
            fullscreen: false,
            drawer_open: false,
            xray_on: false,
            auto_pause_on_click: false,
            text_input: String::new(),
            dock_alpha: 1.0,
            dock_show_until: Instant::now() + Duration::from_millis(2200),
            toast_msg: Arc::new(Mutex::new(None)),
            ui_nodes: Arc::new(Mutex::new((String::new(), None, Vec::new()))),
            hovered_node: None,
            marks: Vec::new(),
            last_event_seq: 0,
        }
    }

    fn show_toast(&self, msg: impl Into<String>) {
        *self.toast_msg.lock().unwrap() = Some((msg.into(), Instant::now() + Duration::from_secs(2)));
    }

    fn copy_screenshot_to_clipboard(&self) {
        if self.rgba_buf.is_empty() || self.tex_w == 0 || self.tex_h == 0 {
            self.show_toast("Waiting for first video frame...");
            return;
        }
        let img = ImageData {
            width: self.tex_w,
            height: self.tex_h,
            bytes: Cow::Owned(self.rgba_buf.clone()),
        };
        match Clipboard::new().and_then(|mut cb| cb.set_image(img)) {
            Ok(()) => self.show_toast(format!(
                "Screenshot copied ({}×{}) — Ctrl+V to paste",
                self.tex_w, self.tex_h
            )),
            Err(e) => self.show_toast(format!("Clipboard error: {e}")),
        }
    }

    fn save_clip_30s(&self) {
        match self.rt.video.export_clip_h264(30) {
            Ok(bytes) => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let dir = std::env::var("USERPROFILE")
                    .or_else(|_| std::env::var("HOME"))
                    .map(|h| std::path::PathBuf::from(h).join("Downloads"))
                    .unwrap_or_else(|_| std::env::temp_dir());
                let _ = std::fs::create_dir_all(&dir);
                let path = dir.join(format!("droidagent-clip-{ts}.h264"));
                match std::fs::write(&path, &bytes) {
                    Ok(()) => {
                        if let Ok(mut cb) = Clipboard::new() {
                            let _ = cb.set_text(path.display().to_string());
                        }
                        self.show_toast(format!(
                            "Saved 30s clip ({:.1} KB) — path copied",
                            bytes.len() as f64 / 1024.0
                        ));
                    }
                    Err(e) => self.show_toast(format!("Save clip error: {e}")),
                }
            }
            Err(e) => self.show_toast(format!("Clip buffer empty: {e}")),
        }
    }

    fn trigger_refresh_ui(&self, ctx: &egui::Context) {
        let rt = self.rt.clone();
        let store = self.ui_nodes.clone();
        let toast = self.toast_msg.clone();
        let ctx_c = ctx.clone();
        self.tokio.spawn(async move {
            match rt.ui_dump(300, 28).await {
                Ok(tree) => {
                    let pkg = tree
                        .get("pkg")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let hint = tree
                        .get("compose_hint")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let mut parsed = Vec::new();
                    if let Some(arr) = tree.get("nodes").and_then(|v| v.as_array()) {
                        for n in arr {
                            if let Some(a) = n.as_array() {
                                if a.len() < 7 {
                                    continue;
                                }
                                let b = a[5].as_array();
                                let bounds = match b {
                                    Some(ba) if ba.len() == 4 => [
                                        ba[0].as_i64().unwrap_or(0) as i32,
                                        ba[1].as_i64().unwrap_or(0) as i32,
                                        ba[2].as_i64().unwrap_or(0) as i32,
                                        ba[3].as_i64().unwrap_or(0) as i32,
                                    ],
                                    _ => continue,
                                };
                                parsed.push(UiNode {
                                    idx: a[0].as_u64().unwrap_or(0) as usize,
                                    text: a[1].as_str().unwrap_or("").to_string(),
                                    desc: a[2].as_str().unwrap_or("").to_string(),
                                    rid: a[3].as_str().unwrap_or("").to_string(),
                                    cls: a[4].as_str().unwrap_or("").to_string(),
                                    bounds,
                                    flags: a[6].as_u64().unwrap_or(0),
                                });
                            }
                        }
                    }
                    let count = parsed.len();
                    *store.lock().unwrap() = (pkg, hint, parsed);
                    *toast.lock().unwrap() = Some((
                        format!("UI X-Ray: {count} nodes"),
                        Instant::now() + Duration::from_secs(2),
                    ));
                    ctx_c.request_repaint();
                }
                Err(e) => {
                    *toast.lock().unwrap() = Some((
                        format!("UI error: {e}"),
                        Instant::now() + Duration::from_secs(2),
                    ));
                    ctx_c.request_repaint();
                }
            }
        });
    }

    fn toggle_drawer(&mut self, ctx: &egui::Context) {
        self.drawer_open = !self.drawer_open;
        if !self.fullscreen {
            if let Some(inner) = ctx.input(|i| i.viewport().inner_rect) {
                let new_w = if self.drawer_open {
                    inner.width() + DRAWER_WIDTH
                } else {
                    (inner.width() - DRAWER_WIDTH).max(260.0)
                };
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(new_w, inner.height())));
            }
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
    }

    fn send_key(&self, key: Value) {
        let rt = self.rt.clone();
        self.tokio.spawn(async move {
            let _ = rt.press_key(&key, true).await;
        });
    }

    fn send_text(&self, text: String) {
        if text.is_empty() {
            return;
        }
        let rt = self.rt.clone();
        self.tokio.spawn(async move {
            let _ = rt.input_text(&text, false, true).await;
        });
    }

    fn sync_events_to_ghost(&mut self) {
        for ev in self.rt.recent_events() {
            if ev.seq <= self.last_event_seq {
                continue;
            }
            self.last_event_seq = ev.seq;
            if ev.kind == "tap" {
                if let (Some(x), Some(y)) = (
                    ev.data.get("x").and_then(|v| v.as_f64()),
                    ev.data.get("y").and_then(|v| v.as_f64()),
                ) {
                    let human = ev.data.get("source").and_then(|v| v.as_str()) == Some("human");
                    self.marks.push(GhostMark {
                        is_swipe: false,
                        x1: x as f32,
                        y1: y as f32,
                        x2: x as f32,
                        y2: y as f32,
                        human,
                        created: Instant::now(),
                    });
                }
            } else if ev.kind == "swipe" {
                if let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                    ev.data.get("x1").and_then(|v| v.as_f64()),
                    ev.data.get("y1").and_then(|v| v.as_f64()),
                    ev.data.get("x2").and_then(|v| v.as_f64()),
                    ev.data.get("y2").and_then(|v| v.as_f64()),
                ) {
                    let human = ev.data.get("source").and_then(|v| v.as_str()) == Some("human");
                    self.marks.push(GhostMark {
                        is_swipe: true,
                        x1: x1 as f32,
                        y1: y1 as f32,
                        x2: x2 as f32,
                        y2: y2 as f32,
                        human,
                        created: Instant::now(),
                    });
                }
            }
        }
        self.marks
            .retain(|m| m.created.elapsed() < Duration::from_millis(750));
    }
}

impl eframe::App for NativeMirrorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 1. Upload latest H.264-decoded frame directly to GPU texture (zero-alloc buffer reuse!)
        if let Some((fid, w, h)) = self.rt.video.copy_latest_rgba(self.last_frame_id, &mut self.rgba_buf) {
            self.last_frame_id = fid;
            self.tex_w = w;
            self.tex_h = h;
            let image = ColorImage::from_rgba_unmultiplied([w, h], &self.rgba_buf);
            match &mut self.texture {
                Some(tex) => tex.set(image, TextureOptions::LINEAR),
                None => {
                    self.texture = Some(ctx.load_texture("phone_video", image, TextureOptions::LINEAR));
                }
            }
        }

        self.sync_events_to_ghost();
        let meta = self.rt.video.meta();
        let dev_w = meta.device_width.max(self.tex_w as u32).max(1) as f32;
        let dev_h = meta.device_height.max(self.tex_h as u32).max(1) as f32;
        let paused = self.rt.is_paused();

        // 2. Global keyboard shortcuts (when text box in Studio isn't focused)
        let wants_kb = ctx.wants_keyboard_input();
        if !wants_kb {
            let mut copy_shot = false;
            let mut toggle_studio = false;
            let mut toggle_fs = false;
            let mut toggle_xray = false;
            let mut toggle_pause = false;
            let mut paste_clip = false;

            ctx.input(|i| {
                for ev in &i.events {
                    match ev {
                        egui::Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } => {
                            if modifiers.command && *key == egui::Key::S {
                                copy_shot = true;
                            } else if modifiers.command && *key == egui::Key::V {
                                paste_clip = true;
                            } else if *key == egui::Key::Tab {
                                toggle_studio = true;
                            } else if *key == egui::Key::F11 || (modifiers.alt && *key == egui::Key::Enter) {
                                toggle_fs = true;
                            } else if *key == egui::Key::Escape {
                                if self.fullscreen {
                                    toggle_fs = true;
                                } else {
                                    self.send_key(json!("back"));
                                }
                            } else if *key == egui::Key::Backspace {
                                self.send_key(json!("delete"));
                            } else if *key == egui::Key::Enter {
                                self.send_key(json!("enter"));
                            } else if modifiers.alt && *key == egui::Key::X {
                                toggle_xray = true;
                            } else if modifiers.alt && *key == egui::Key::P {
                                toggle_pause = true;
                            }
                        }
                        egui::Event::Text(txt) => {
                            if !i.modifiers.command && !i.modifiers.alt && !txt.is_empty() {
                                self.send_text(txt.clone());
                            }
                        }
                        _ => {}
                    }
                }
            });

            if copy_shot {
                self.copy_screenshot_to_clipboard();
            }
            if paste_clip {
                if let Ok(mut cb) = Clipboard::new() {
                    if let Ok(txt) = cb.get_text() {
                        self.send_text(txt);
                        self.show_toast("Pasted clipboard text to phone");
                    }
                }
            }
            if toggle_studio {
                self.toggle_drawer(ctx);
            }
            if toggle_fs {
                self.toggle_fullscreen(ctx);
            }
            if toggle_xray {
                self.xray_on = !self.xray_on;
                if self.xray_on {
                    self.trigger_refresh_ui(ctx);
                }
            }
            if toggle_pause {
                if paused {
                    self.rt.resume();
                } else {
                    self.rt.pause("manual");
                }
            }
        }

        // 3. Optional right-hand AI Studio Drawer
        if self.drawer_open {
            egui::SidePanel::right("studio_drawer")
                .exact_width(DRAWER_WIDTH)
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(Color32::from_rgb(14, 17, 23))
                        .inner_margin(egui::Margin::same(12))
                        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 20))),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let dot_col = if paused {
                            Color32::from_rgb(251, 191, 36)
                        } else {
                            Color32::from_rgb(52, 211, 153)
                        };
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, dot_col);
                        ui.strong("droidagent Studio");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.weak(format!("{}×{}", dev_w as u32, dev_h as u32));
                        });
                    });
                    ui.add_space(6.0);

                    // Compose Audit Hint if detected
                    let (pkg, hint, _) = self.ui_nodes.lock().unwrap().clone();
                    if let Some(h) = hint {
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(251, 191, 36, 26))
                            .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(251, 191, 36, 85)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.colored_label(Color32::from_rgb(253, 230, 138), h);
                            });
                        ui.add_space(6.0);
                    }

                    // Device controls card
                    egui::Frame::new()
                        .fill(Color32::from_rgb(21, 26, 35))
                        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.weak("DEVICE");
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.weak(pkg);
                                });
                            });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Back").clicked() {
                                    self.send_key(json!("back"));
                                }
                                if ui.button("Home").clicked() {
                                    self.send_key(json!("home"));
                                }
                                if ui.button("Recents").clicked() {
                                    self.send_key(json!("app_switch"));
                                }
                                if ui.button("Power").clicked() {
                                    self.send_key(json!("power"));
                                }
                                if ui.button("Allow Dialog").clicked() {
                                    let rt = self.rt.clone();
                                    let toast = self.toast_msg.clone();
                                    let c = ctx.clone();
                                    self.tokio.spawn(async move {
                                        let msg = match rt.handle_dialog("allow", true).await {
                                            Ok(r) if r.get("detected").and_then(|v| v.as_bool()) == Some(true) => {
                                                format!("Handled: {}", r.get("matched_text").and_then(|v| v.as_str()).unwrap_or("dialog"))
                                            }
                                            Ok(_) => "No permission dialog detected".into(),
                                            Err(e) => format!("Dialog error: {e}"),
                                        };
                                        *toast.lock().unwrap() = Some((msg, Instant::now() + Duration::from_secs(2)));
                                        c.request_repaint();
                                    });
                                }
                            });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.text_input)
                                        .desired_width(210.0)
                                        .hint_text("Type text & press Enter..."),
                                );
                                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                if (ui.button("Send").clicked() || enter) && !self.text_input.is_empty() {
                                    let txt = std::mem::take(&mut self.text_input);
                                    self.send_text(txt);
                                }
                            });
                            ui.add_space(4.0);
                            ui.checkbox(&mut self.auto_pause_on_click, "Auto-pause AI when I click");
                        });

                    ui.add_space(6.0);

                    // UI X-Ray Inspector Card
                    egui::Frame::new()
                        .fill(Color32::from_rgb(21, 26, 35))
                        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.weak("UI X-RAY NODE");
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button("Refresh").clicked() {
                                        self.trigger_refresh_ui(ctx);
                                    }
                                });
                            });
                            ui.add_space(4.0);
                            if let Some(ref n) = self.hovered_node {
                                ui.monospace(format!("#{} {}", n.idx, n.cls));
                                if !n.rid.is_empty() {
                                    ui.colored_label(Color32::from_rgb(52, 211, 153), format!("rid: {}", n.rid));
                                }
                                if !n.text.is_empty() {
                                    ui.colored_label(Color32::from_rgb(34, 211, 238), format!("text: {}", n.text));
                                }
                                if !n.desc.is_empty() {
                                    ui.label(format!("desc: {}", n.desc));
                                }
                                ui.weak(format!("bounds: {:?}", n.bounds));
                            } else {
                                ui.weak("Toggle UI X-Ray and hover phone. Alt+Click copies selector.");
                            }
                        });

                    ui.add_space(6.0);

                    // Live Action Timeline
                    egui::Frame::new()
                        .fill(Color32::from_rgb(21, 26, 35))
                        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.weak("ACTION TIMELINE");
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                for ev in self.rt.recent_events().into_iter().rev().take(35) {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.colored_label(Color32::from_rgb(34, 211, 238), &ev.kind);
                                        let detail = match ev.kind.as_str() {
                                            "tap" => format!(
                                                "({},{}) {}",
                                                ev.data.get("x").and_then(|v| v.as_i64()).unwrap_or(0),
                                                ev.data.get("y").and_then(|v| v.as_i64()).unwrap_or(0),
                                                ev.data.get("label").and_then(|v| v.as_str()).unwrap_or("")
                                            ),
                                            "launch" => ev.data.get("package").and_then(|v| v.as_str()).unwrap_or("").into(),
                                            "key" => ev.data.get("key").map(|v| v.to_string()).unwrap_or_default(),
                                            _ => ev.data.get("reason").or_else(|| ev.data.get("serial")).and_then(|v| v.as_str()).unwrap_or("").into(),
                                        };
                                        ui.monospace(detail);
                                    });
                                }
                            });
                        });
                });
        }

        // 4. 100% Full-Bleed Edge-to-Edge Phone CentralPanel (ZERO padding, ZERO black bars!)
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Color32::BLACK).inner_margin(0.0))
            .show(ctx, |ui| {
                let avail = ui.available_rect_before_wrap();
                let aspect = dev_w / dev_h;
                let (vid_w, vid_h) = if avail.width() / avail.height() > aspect {
                    (avail.height() * aspect, avail.height())
                } else {
                    (avail.width(), avail.width() / aspect)
                };
                let vid_rect = Rect::from_center_size(avail.center(), Vec2::new(vid_w, vid_h));

                // Draw crisp GPU texture edge-to-edge
                if let Some(ref tex) = self.texture {
                    ui.painter().image(
                        tex.id(),
                        vid_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    ui.painter().text(
                        avail.center(),
                        Align2::CENTER_CENTER,
                        "Connecting to Android H.264 stream...",
                        FontId::proportional(14.0),
                        Color32::from_gray(160),
                    );
                }

                // Subtle amber inner border ONLY when AI agent is explicitly paused
                if paused {
                    ui.painter().rect_stroke(
                        vid_rect,
                        CornerRadius::ZERO,
                        Stroke::new(2.0, Color32::from_rgba_unmultiplied(251, 191, 36, 220)),
                        StrokeKind::Inside,
                    );
                }

                // Compute hover state for Dynamic Island dock BEFORE capturing phone clicks!
                let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
                let near_top = pointer_pos
                    .map(|p| avail.contains(p) && (p.y - avail.top()) <= 62.0)
                    .unwrap_or(false);
                if near_top {
                    self.dock_show_until = Instant::now() + Duration::from_millis(1200);
                }
                let dock_target = if Instant::now() < self.dock_show_until { 1.0 } else { 0.0 };
                if (self.dock_alpha - dock_target).abs() > 0.01 {
                    self.dock_alpha += (dock_target - self.dock_alpha) * 0.25;
                    ctx.request_repaint();
                } else {
                    self.dock_alpha = dock_target;
                }

                let dock_rect = Rect::from_center_size(
                    Pos2::new(avail.center().x, avail.top() + 26.0),
                    Vec2::new(296.0, 34.0),
                );
                let pointer_over_dock = self.dock_alpha > 0.2
                    && pointer_pos.map(|p| dock_rect.expand(4.0).contains(p)).unwrap_or(false);

                // Direct scrcpy-level phone touch / drag / scroll / right-click=Back / middle=Home
                let phone_resp = ui.interact(vid_rect, ui.id().with("phone_stage"), Sense::click_and_drag());
                let to_dev = |p: Pos2| -> (f64, f64) {
                    let nx = ((p.x - vid_rect.left()) / vid_rect.width()).clamp(0.0, 1.0);
                    let ny = ((p.y - vid_rect.top()) / vid_rect.height()).clamp(0.0, 1.0);
                    ((nx * dev_w) as f64, (ny * dev_h) as f64)
                };

                if !pointer_over_dock {
                    if phone_resp.secondary_clicked() {
                        self.send_key(json!("back"));
                    }
                    if phone_resp.middle_clicked() {
                        self.send_key(json!("home"));
                    }

                    // Smooth mouse wheel scroll
                    if phone_resp.hovered() {
                        let scroll = ctx.input(|i| i.smooth_scroll_delta);
                        if scroll.x.abs() > 0.5 || scroll.y.abs() > 0.5 {
                            if let Some(p) = pointer_pos {
                                let (dx, dy) = to_dev(p);
                                let rt = self.rt.clone();
                                let h = (scroll.x / 40.0).clamp(-3.0, 3.0) as f64;
                                let v = (scroll.y / 40.0).clamp(-3.0, 3.0) as f64;
                                self.tokio.spawn(async move {
                                    let _ = rt.scroll_live(dx, dy, h, v).await;
                                });
                            }
                        }
                    }

                    // Continuous zero-latency pointer down / move / up
                    let (prim_down, prim_released, alt_down) = ctx.input(|i| {
                        (
                            i.pointer.primary_pressed(),
                            i.pointer.primary_released(),
                            i.modifiers.alt,
                        )
                    });

                    if prim_down {
                        if let Some(p) = pointer_pos {
                            if vid_rect.contains(p) {
                                if alt_down && self.xray_on {
                                    if let Some(ref n) = self.hovered_node {
                                        let sel = if !n.rid.is_empty() {
                                            format!("rid=\"{}\"", n.rid)
                                        } else if !n.text.is_empty() {
                                            format!("text=\"{}\"", n.text)
                                        } else {
                                            format!("desc=\"{}\"", n.desc)
                                        };
                                        if let Ok(mut cb) = Clipboard::new() {
                                            let _ = cb.set_text(sel.clone());
                                        }
                                        self.show_toast(format!("Copied: {sel}"));
                                    }
                                } else {
                                    self.dragging = true;
                                    let (dx, dy) = to_dev(p);
                                    if self.auto_pause_on_click && !paused {
                                        self.rt.pause("human_takeover");
                                    }
                                    self.marks.push(GhostMark {
                                        is_swipe: false,
                                        x1: dx as f32,
                                        y1: dy as f32,
                                        x2: dx as f32,
                                        y2: dy as f32,
                                        human: true,
                                        created: Instant::now(),
                                    });
                                    let rt = self.rt.clone();
                                    self.tokio.spawn(async move {
                                        let _ = rt.touch_live("down", dx, dy).await;
                                    });
                                }
                            }
                        }
                    } else if self.dragging && !prim_released {
                        if let Some(p) = pointer_pos {
                            let (dx, dy) = to_dev(p);
                            let rt = self.rt.clone();
                            self.tokio.spawn(async move {
                                let _ = rt.touch_live("move", dx, dy).await;
                            });
                        }
                    }
                    if prim_released && self.dragging {
                        self.dragging = false;
                        if let Some(p) = pointer_pos.or_else(|| ctx.input(|i| i.pointer.latest_pos())) {
                            let (dx, dy) = to_dev(p);
                            let rt = self.rt.clone();
                            self.tokio.spawn(async move {
                                let _ = rt.touch_live("up", dx, dy).await;
                            });
                        }
                    }
                }

                // 5. UI X-Ray overlay + Floating Tooltip right near cursor
                self.hovered_node = None;
                if self.xray_on {
                    let nodes = self.ui_nodes.lock().unwrap().2.clone();
                    let hover_dev = pointer_pos.and_then(|p| {
                        if vid_rect.contains(p) && !pointer_over_dock {
                            Some(to_dev(p))
                        } else {
                            None
                        }
                    });
                    let mut best_idx: Option<usize> = None;
                    let mut best_area = i64::MAX;
                    if let Some((dx, dy)) = hover_dev {
                        let (ix, iy) = (dx as i32, dy as i32);
                        for (i, n) in nodes.iter().enumerate() {
                            let b = n.bounds;
                            if ix >= b[0] && ix <= b[2] && iy >= b[1] && iy <= b[3] {
                                let area = (b[2] - b[0]) as i64 * (b[3] - b[1]) as i64;
                                if area < best_area {
                                    best_area = area;
                                    best_idx = Some(i);
                                }
                            }
                        }
                    }

                    for (i, n) in nodes.iter().enumerate() {
                        let b = n.bounds;
                        let r = Rect::from_min_max(
                            Pos2::new(
                                vid_rect.left() + (b[0] as f32 / dev_w) * vid_rect.width(),
                                vid_rect.top() + (b[1] as f32 / dev_h) * vid_rect.height(),
                            ),
                            Pos2::new(
                                vid_rect.left() + (b[2] as f32 / dev_w) * vid_rect.width(),
                                vid_rect.top() + (b[3] as f32 / dev_h) * vid_rect.height(),
                            ),
                        );
                        let is_hover = best_idx == Some(i);
                        let col = if is_hover {
                            Color32::from_rgb(34, 211, 238)
                        } else if !n.rid.is_empty() {
                            Color32::from_rgba_unmultiplied(52, 211, 153, 185)
                        } else if (n.flags & 1) != 0 {
                            Color32::from_rgba_unmultiplied(34, 211, 238, 115)
                        } else {
                            Color32::from_rgba_unmultiplied(255, 255, 255, 38)
                        };
                        if is_hover {
                            ui.painter().rect_filled(
                                r,
                                CornerRadius::ZERO,
                                Color32::from_rgba_unmultiplied(34, 211, 238, 36),
                            );
                            self.hovered_node = Some(n.clone());
                        }
                        ui.painter().rect_stroke(
                            r,
                            CornerRadius::ZERO,
                            Stroke::new(if is_hover { 2.0 } else { 1.0 }, col),
                            StrokeKind::Inside,
                        );
                    }

                    if let (Some(ref n), Some(p)) = (&self.hovered_node, pointer_pos) {
                        let mut lines = vec![format!("#{} {}", n.idx, n.cls)];
                        if !n.rid.is_empty() {
                            lines.push(format!("rid: {}", n.rid));
                        }
                        if !n.text.is_empty() {
                            lines.push(format!("text: {}", n.text));
                        }
                        if !n.desc.is_empty() {
                            lines.push(format!("desc: {}", n.desc));
                        }
                        lines.push("Alt+Click to copy selector".into());
                        let tip_text = lines.join("\n");
                        let galley = ui.painter().layout(
                            tip_text,
                            FontId::monospace(11.0),
                            Color32::from_rgb(225, 235, 245),
                            240.0,
                        );
                        let sz = galley.size() + Vec2::new(16.0, 12.0);
                        let mut tx = p.x + 14.0;
                        let mut ty = p.y + 14.0;
                        if tx + sz.x > avail.right() - 8.0 {
                            tx = (p.x - sz.x - 14.0).max(avail.left() + 8.0);
                        }
                        if ty + sz.y > avail.bottom() - 8.0 {
                            ty = (p.y - sz.y - 14.0).max(avail.top() + 8.0);
                        }
                        let tip_rect = Rect::from_min_size(Pos2::new(tx, ty), sz);
                        ui.painter().rect_filled(
                            tip_rect,
                            CornerRadius::same(8),
                            Color32::from_rgba_unmultiplied(11, 14, 20, 238),
                        );
                        ui.painter().rect_stroke(
                            tip_rect,
                            CornerRadius::same(8),
                            Stroke::new(1.0, Color32::from_rgba_unmultiplied(34, 211, 238, 120)),
                            StrokeKind::Inside,
                        );
                        ui.painter().galley(tip_rect.min + Vec2::new(8.0, 6.0), galley, Color32::WHITE);
                    }
                }

                // 6. Smooth 60 FPS Ghost Cursor overlays
                if !self.marks.is_empty() {
                    ctx.request_repaint();
                    for m in &self.marks {
                        let t = (m.created.elapsed().as_secs_f32() / 0.75).clamp(0.0, 1.0);
                        let a = ((1.0 - t) * if m.human { 180.0 } else { 245.0 }) as u8;
                        let col = if m.human {
                            Color32::from_rgba_unmultiplied(251, 191, 36, a)
                        } else {
                            Color32::from_rgba_unmultiplied(34, 211, 238, a)
                        };
                        let p1 = Pos2::new(
                            vid_rect.left() + (m.x1 / dev_w) * vid_rect.width(),
                            vid_rect.top() + (m.y1 / dev_h) * vid_rect.height(),
                        );
                        if !m.is_swipe {
                            let rad = 8.0 + t * 26.0;
                            ui.painter().circle_stroke(p1, rad, Stroke::new(2.0, col));
                            if !m.human {
                                ui.painter().line_segment(
                                    [Pos2::new(p1.x - rad * 0.55, p1.y), Pos2::new(p1.x + rad * 0.55, p1.y)],
                                    Stroke::new(1.8, col),
                                );
                                ui.painter().line_segment(
                                    [Pos2::new(p1.x, p1.y - rad * 0.55), Pos2::new(p1.x, p1.y + rad * 0.55)],
                                    Stroke::new(1.8, col),
                                );
                            }
                        } else {
                            let p2 = Pos2::new(
                                vid_rect.left() + (m.x2 / dev_w) * vid_rect.width(),
                                vid_rect.top() + (m.y2 / dev_h) * vid_rect.height(),
                            );
                            ui.painter().line_segment([p1, p2], Stroke::new(2.5, col));
                        }
                    }
                }

                // 7. Dynamic Island Floating Hover Capsule (hidden when idle!)
                if self.dock_alpha > 0.03 {
                    let a = self.dock_alpha;
                    let bg = Color32::from_rgba_unmultiplied(15, 19, 27, (224.0 * a) as u8);
                    let border = Color32::from_rgba_unmultiplied(255, 255, 255, (38.0 * a) as u8);
                    ui.painter().rect_filled(dock_rect, CornerRadius::same(17), bg);
                    ui.painter().rect_stroke(dock_rect, CornerRadius::same(17), Stroke::new(1.0, border), StrokeKind::Inside);

                    let dock_ui_rect = dock_rect.shrink2(Vec2::new(8.0, 3.0));
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(dock_ui_rect), |ui| {
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            // Status dot + FPS
                            let dot_col = if paused {
                                Color32::from_rgba_unmultiplied(251, 191, 36, (255.0 * a) as u8)
                            } else {
                                Color32::from_rgba_unmultiplied(52, 211, 153, (255.0 * a) as u8)
                            };
                            let (dr, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter().circle_filled(dr.center(), 3.6, dot_col);
                            ui.colored_label(
                                Color32::from_rgba_unmultiplied(165, 178, 196, (255.0 * a) as u8),
                                format!("{:.0} fps", meta.fps),
                            );
                            ui.separator();

                            let pill_btn = |ui: &mut egui::Ui, label: &str, tip: &str, active: bool, warn: bool| -> bool {
                                let fill = if warn {
                                    Color32::from_rgba_unmultiplied(251, 191, 36, (52.0 * a) as u8)
                                } else if active {
                                    Color32::from_rgba_unmultiplied(34, 211, 238, (52.0 * a) as u8)
                                } else {
                                    Color32::TRANSPARENT
                                };
                                let txt_col = if warn {
                                    Color32::from_rgba_unmultiplied(251, 191, 36, (255.0 * a) as u8)
                                } else if active {
                                    Color32::from_rgba_unmultiplied(34, 211, 238, (255.0 * a) as u8)
                                } else {
                                    Color32::from_rgba_unmultiplied(226, 232, 240, (255.0 * a) as u8)
                                };
                                ui.add(
                                    egui::Button::new(egui::RichText::new(label).size(12.0).color(txt_col))
                                        .fill(fill)
                                        .frame(true)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(12))
                                        .min_size(Vec2::new(28.0, 24.0)),
                                )
                                .on_hover_text(tip)
                                .clicked()
                            };

                            if pill_btn(ui, if paused { "▶" } else { "⏸" }, "Pause / Resume AI (Alt+P)", false, paused) {
                                if paused {
                                    self.rt.resume();
                                    self.show_toast("AI Agent resumed");
                                } else {
                                    self.rt.pause("manual");
                                    self.show_toast("AI Agent paused");
                                }
                            }
                            if pill_btn(ui, "⊞", "UI X-Ray & Compose testTag Inspector (Alt+X)", self.xray_on, false) {
                                self.xray_on = !self.xray_on;
                                if self.xray_on {
                                    self.trigger_refresh_ui(ctx);
                                }
                            }
                            if pill_btn(ui, "📋", "Copy crisp screenshot to clipboard (Ctrl+S -> Ctrl+V)", false, false) {
                                self.copy_screenshot_to_clipboard();
                            }
                            if pill_btn(ui, "⏺", "Save last 30s H.264 clip from RAM", false, false) {
                                self.save_clip_30s();
                            }
                            if pill_btn(ui, "⛶", "Fullscreen (F11 / Alt+Enter)", self.fullscreen, false) {
                                self.toggle_fullscreen(ctx);
                            }
                            if pill_btn(ui, "◧", "AI Studio Drawer (Tab)", self.drawer_open, false) {
                                self.toggle_drawer(ctx);
                            }
                        });
                    });
                }

                // 8. Sleek Toast Pill at bottom
                let toast_now = self.toast_msg.lock().unwrap().clone();
                if let Some((msg, until)) = toast_now {
                    if Instant::now() < until {
                        ctx.request_repaint_after(Duration::from_millis(120));
                        let galley = ui.painter().layout_no_wrap(
                            msg,
                            FontId::proportional(12.0),
                            Color32::from_rgb(238, 242, 247),
                        );
                        let sz = galley.size() + Vec2::new(24.0, 12.0);
                        let tr = Rect::from_center_size(
                            Pos2::new(avail.center().x, avail.bottom() - 26.0),
                            sz,
                        );
                        ui.painter().rect_filled(
                            tr,
                            CornerRadius::same(16),
                            Color32::from_rgba_unmultiplied(14, 17, 23, 240),
                        );
                        ui.painter().rect_stroke(
                            tr,
                            CornerRadius::same(16),
                            Stroke::new(1.0, Color32::from_rgba_unmultiplied(34, 211, 238, 120)),
                            StrokeKind::Inside,
                        );
                        ui.painter().galley(
                            tr.center() - galley.size() * 0.5,
                            galley,
                            Color32::WHITE,
                        );
                    } else {
                        *self.toast_msg.lock().unwrap() = None;
                    }
                }
            });
    }
}
