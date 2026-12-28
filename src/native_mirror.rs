use crate::control::AgentRuntime;
use crate::diagnostics::{
    format_ai_review_markdown, parse_ui_nodes, AppMode, DiagnoseReport, ParsedNode, UxIssue,
};
use crate::yuv_gl::YuvGlRenderer;
use anyhow::Result;
use arboard::{Clipboard, ImageData};
use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, FontId, IconData, PaintCallback, Pos2, Rect,
    ResizeDirection, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2,
    ViewportCommand, WindowLevel,
};
use eframe::egui_glow;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DRAWER_WIDTH: f32 = 356.0;
const TITLEBAR_HEIGHT: f32 = 44.0; // Floating Xcode Simulator-style pill toolbar + gap

// Neutral Engineering Inspector Palette (solid RGB hairlines — avoids premultiplied additive white glow)
const BG_PANEL: Color32 = Color32::from_rgb(16, 17, 19);
const BG_CARD: Color32 = Color32::from_rgb(22, 23, 27);
const BG_SURFACE: Color32 = Color32::from_rgb(30, 32, 37);
const BG_INPUT: Color32 = Color32::from_rgb(13, 14, 16);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 45, 51);
const BORDER_MED: Color32 = Color32::from_rgb(58, 62, 70);
const BORDER_TOOLBAR: Color32 = Color32::from_rgb(82, 88, 98);
const TXT_PRIMARY: Color32 = Color32::from_rgb(228, 231, 236);
const TXT_MUTED: Color32 = Color32::from_rgb(154, 160, 170);
const TXT_DIM: Color32 = Color32::from_rgb(106, 112, 122);
const ACCENT_CYAN: Color32 = Color32::from_rgb(96, 152, 206);     // muted steel-blue (focus / active only)
const ACCENT_EMERALD: Color32 = Color32::from_rgb(78, 168, 122);  // muted ok green
const ACCENT_AMBER: Color32 = Color32::from_rgb(204, 152, 66);    // muted warning ochre
const ACCENT_ROSE: Color32 = Color32::from_rgb(204, 92, 100);     // muted error red

// Official Google Material Symbols Rounded (Apache-2.0) + custom app logo (64x64 RGBA PNGs)
const PNG_APP_ICON: &[u8] = include_bytes!("../assets/icons/app_icon.png");
const PNG_PAUSE: &[u8] = include_bytes!("../assets/icons/pause.png");
const PNG_PLAY: &[u8] = include_bytes!("../assets/icons/play_arrow.png");
const PNG_XRAY: &[u8] = include_bytes!("../assets/icons/grid_view.png");
const PNG_CAMERA: &[u8] = include_bytes!("../assets/icons/photo_camera.png");
const PNG_CHECK: &[u8] = include_bytes!("../assets/icons/check.png");
const PNG_MOVIE: &[u8] = include_bytes!("../assets/icons/movie.png");
const PNG_FULLSCREEN: &[u8] = include_bytes!("../assets/icons/fullscreen.png");
const PNG_FULLSCREEN_EXIT: &[u8] = include_bytes!("../assets/icons/fullscreen_exit.png");
const PNG_STUDIO: &[u8] = include_bytes!("../assets/icons/right_panel_open.png");

fn decode_png_rgba(bytes: &[u8]) -> (usize, usize, Vec<u8>) {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().expect("valid embedded png");
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(64 * 64 * 4)];
    let info = reader.next_frame(&mut buf).expect("decode png frame");
    buf.truncate(info.buffer_size());
    (info.width as usize, info.height as usize, buf)
}

fn load_icon_tex(ctx: &egui::Context, name: &str, bytes: &[u8]) -> TextureHandle {
    let (w, h, rgba) = decode_png_rgba(bytes);
    let img = ColorImage::from_rgba_unmultiplied([w, h], &rgba);
    ctx.load_texture(name, img, TextureOptions::LINEAR)
}

fn encode_png_rgba(w: usize, h: usize, rgba: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(w * h / 2);
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header()?;
        writer.write_image_data(rgba)?;
    }
    Ok(out)
}

struct DockIcons {
    pause: TextureHandle,
    play: TextureHandle,
    xray: TextureHandle,
    camera: TextureHandle,
    check: TextureHandle,
    movie: TextureHandle,
    fullscreen: TextureHandle,
    fullscreen_exit: TextureHandle,
    studio: TextureHandle,
}

impl DockIcons {
    fn load(ctx: &egui::Context) -> Self {
        Self {
            pause: load_icon_tex(ctx, "ic_pause", PNG_PAUSE),
            play: load_icon_tex(ctx, "ic_play", PNG_PLAY),
            xray: load_icon_tex(ctx, "ic_xray", PNG_XRAY),
            camera: load_icon_tex(ctx, "ic_camera", PNG_CAMERA),
            check: load_icon_tex(ctx, "ic_check", PNG_CHECK),
            movie: load_icon_tex(ctx, "ic_movie", PNG_MOVIE),
            fullscreen: load_icon_tex(ctx, "ic_fs", PNG_FULLSCREEN),
            fullscreen_exit: load_icon_tex(ctx, "ic_fs_exit", PNG_FULLSCREEN_EXIT),
            studio: load_icon_tex(ctx, "ic_studio", PNG_STUDIO),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StudioTab {
    Vitals,
    Inspect,
    Live,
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

#[derive(Clone)]
struct UploadStatus {
    file_name: String,
    total_mb: f64,
    progress: f32,
    stage: String,
    done: bool,
    error: bool,
    finished_at: Option<Instant>,
}

#[cfg(windows)]
fn get_primary_work_area_logical() -> Option<(f32, f32, f32, f32)> {
    #[repr(C)]
    #[derive(Default)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    extern "system" {
        fn SystemParametersInfoW(ui_action: u32, ui_param: u32, pv_param: *mut WinRect, f_win_ini: u32) -> i32;
        fn GetDpiForSystem() -> u32;
    }
    const SPI_GETWORKAREA: u32 = 0x0030;
    let mut rc = WinRect::default();
    unsafe {
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut rc, 0) == 0 {
            return None;
        }
        let dpi = GetDpiForSystem();
        let scale = if dpi >= 72 { dpi as f32 / 96.0 } else { 1.0 };
        let w = (rc.right - rc.left) as f32 / scale;
        let h = (rc.bottom - rc.top) as f32 / scale;
        if w < 320.0 || h < 320.0 {
            return None;
        }
        Some((rc.left as f32 / scale, rc.top as f32 / scale, w, h))
    }
}

pub fn run_native_mirror(rt: Arc<AgentRuntime>, tokio_handle: tokio::runtime::Handle) -> Result<()> {
    let dev_w = rt.session.width.max(360) as f32;
    let dev_h = rt.session.height.max(640) as f32;

    #[cfg(windows)]
    let work_area = get_primary_work_area_logical();
    #[cfg(not(windows))]
    let work_area: Option<(f32, f32, f32, f32)> = None;

    let (init_h, init_pos) = if let Some((wl, wt, ww, wh)) = work_area {
        let max_h = (wh - 28.0).max(500.0);
        let h = (wh * 0.88).clamp(500.0, max_h.min(790.0)).round();
        let w = ((h - TITLEBAR_HEIGHT - 32.0) * (dev_w / dev_h) + 38.0).round();
        let x = wl + ((ww - w) * 0.5).max(8.0);
        let y = wt + ((wh - h) * 0.5).max(6.0);
        (h, Some(Pos2::new(x, y)))
    } else {
        (720.0_f32, None)
    };
    let init_w = ((init_h - TITLEBAR_HEIGHT - 32.0) * (dev_w / dev_h) + 38.0).round();

    let (iw, ih, irgba) = decode_png_rgba(PNG_APP_ICON);
    let app_icon = IconData {
        rgba: irgba,
        width: iw as u32,
        height: ih as u32,
    };

    let dev_label = if !rt.session.model.is_empty() {
        rt.session.model.clone()
    } else {
        "Android".into()
    };
    let title = format!("droidagent · {dev_label}");
    let mut vp = egui::ViewportBuilder::default()
        .with_title(title)
        .with_icon(Arc::new(app_icon))
        .with_decorations(false)
        .with_transparent(true)
        .with_inner_size([init_w, init_h])
        .with_min_inner_size([260.0, 480.0])
        .with_resizable(true);
    if let Some(pos) = init_pos {
        vp = vp.with_position(pos);
    }
    let options = eframe::NativeOptions {
        viewport: vp,
        vsync: true,
        ..Default::default()
    };

    eframe::run_native(
        "droidagent",
        options,
        Box::new(move |cc| {
            let ctx_clone = cc.egui_ctx.clone();
            rt.video.set_repaint_callback(Box::new(move || {
                ctx_clone.request_repaint();
            }));

            let rt_kf = rt.clone();
            let th_kf = tokio_handle.clone();
            rt.video.set_keyframe_callback(Box::new(move || {
                let r = rt_kf.clone();
                th_kf.spawn(async move {
                    r.request_keyframe().await;
                });
            }));

            let gl = cc
                .gl
                .as_ref()
                .expect("eframe glow OpenGL context required");
            let yuv_gl = Arc::new(Mutex::new(YuvGlRenderer::new(gl)));

            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = BG_PANEL;
            visuals.window_fill = BG_CARD;
            visuals.extreme_bg_color = BG_INPUT;
            visuals.widgets.noninteractive.bg_fill = BG_CARD;
            visuals.widgets.inactive.bg_fill = BG_SURFACE;
            visuals.widgets.hovered.bg_fill = Color32::from_rgb(33, 41, 56);
            visuals.widgets.active.bg_fill = Color32::from_rgb(40, 50, 68);
            visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
            visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
            visuals.widgets.active.corner_radius = CornerRadius::same(7);
            visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(96, 152, 206, 60);
            visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_CYAN);
            cc.egui_ctx.set_visuals(visuals);

            let icons = DockIcons::load(&cc.egui_ctx);
            Ok(Box::new(NativeMirrorApp::new(rt, tokio_handle, icons, yuv_gl)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Native mirror error: {e}"))?;

    Ok(())
}

struct NativeMirrorApp {
    rt: Arc<AgentRuntime>,
    tokio: tokio::runtime::Handle,
    icons: DockIcons,
    yuv_gl: Arc<Mutex<YuvGlRenderer>>,

    dragging: bool,
    fullscreen: bool,
    always_on_top: bool,
    phone_frame: bool,
    drawer_open: bool,
    studio_tab: StudioTab,
    xray_on: bool,
    grid_on: bool,
    logs_errors_only: bool,
    auto_pause_on_click: bool,
    text_input: String,
    dock_alpha: f32,
    dock_show_until: Instant,
    copied_until: Option<Instant>,
    review_copied_until: Option<Instant>,

    // Live FPS sparkline history (0.5s buckets, zero alloc overhead)
    fps_history: VecDeque<f32>,
    last_fps_sample: Instant,

    // Live diagnostics state (refreshed async only while Studio Drawer is open or on-demand)
    diag_report: Arc<Mutex<Option<DiagnoseReport>>>,
    diag_busy: Arc<AtomicBool>,
    review_busy: Arc<AtomicBool>,
    motion_busy: Arc<AtomicBool>,
    last_diag_poll: Instant,
    highlighted_issue: Option<UxIssue>,

    toast_msg: Arc<Mutex<Option<(String, Instant)>>>,
    upload_state: Arc<Mutex<Option<UploadStatus>>>,
    ui_nodes: Arc<Mutex<(String, Option<String>, Vec<ParsedNode>)>>,
    hovered_node: Option<ParsedNode>,
    pinned_node: Option<ParsedNode>,

    marks: Vec<GhostMark>,
    last_event_seq: u64,
}

impl NativeMirrorApp {
    fn new(
        rt: Arc<AgentRuntime>,
        tokio: tokio::runtime::Handle,
        icons: DockIcons,
        yuv_gl: Arc<Mutex<YuvGlRenderer>>,
    ) -> Self {
        Self {
            rt,
            tokio,
            icons,
            yuv_gl,
            dragging: false,
            fullscreen: false,
            always_on_top: false,
            phone_frame: true,
            drawer_open: false,
            studio_tab: StudioTab::Vitals,
            xray_on: false,
            grid_on: false,
            logs_errors_only: true,
            auto_pause_on_click: false,
            text_input: String::new(),
            dock_alpha: 1.0,
            dock_show_until: Instant::now() + Duration::from_millis(2200),
            copied_until: None,
            review_copied_until: None,
            fps_history: VecDeque::with_capacity(64),
            last_fps_sample: Instant::now(),
            diag_report: Arc::new(Mutex::new(None)),
            diag_busy: Arc::new(AtomicBool::new(false)),
            review_busy: Arc::new(AtomicBool::new(false)),
            motion_busy: Arc::new(AtomicBool::new(false)),
            last_diag_poll: Instant::now() - Duration::from_secs(10),
            highlighted_issue: None,
            toast_msg: Arc::new(Mutex::new(None)),
            upload_state: Arc::new(Mutex::new(None)),
            ui_nodes: Arc::new(Mutex::new((String::new(), None, Vec::new()))),
            hovered_node: None,
            pinned_node: None,
            marks: Vec::new(),
            last_event_seq: 0,
        }
    }

    fn show_toast(&self, msg: impl Into<String>) {
        *self.toast_msg.lock().unwrap() =
            Some((msg.into(), Instant::now() + Duration::from_millis(2400)));
    }

    fn downloads_dir() -> std::path::PathBuf {
        let dir = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .map(|h| std::path::PathBuf::from(h).join("Downloads"))
            .unwrap_or_else(|_| std::env::temp_dir());
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn copy_screenshot_to_clipboard(&mut self) {
        let Some((w, h, rgba)) = self.rt.video.grab_rgba_snapshot() else {
            self.show_toast("Waiting for video frame...");
            return;
        };
        let img = ImageData {
            width: w,
            height: h,
            bytes: Cow::Owned(rgba),
        };
        match Clipboard::new().and_then(|mut cb| cb.set_image(img)) {
            Ok(()) => {
                self.copied_until = Some(Instant::now() + Duration::from_millis(1400));
                self.show_toast("Copied screenshot! Press Ctrl+V to paste");
            }
            Err(e) => self.show_toast(format!("Clipboard error: {e}")),
        }
    }

    /// 1-Click Hero CTA: collects fresh Vitals + Logcat + UX Audit + saves PNG screenshot
    /// and copies a ready-to-paste AI Review Markdown Packet straight to OS clipboard!
    fn trigger_copy_ai_review(&mut self, ctx: &egui::Context) {
        if self.review_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let rt = self.rt.clone();
        let store = self.diag_report.clone();
        let ui_store = self.ui_nodes.clone();
        let toast = self.toast_msg.clone();
        let busy = self.review_busy.clone();
        let ctx_c = ctx.clone();
        self.review_copied_until = Some(Instant::now() + Duration::from_millis(2200));

        self.tokio.spawn(async move {
            let res = rt.diagnose(None, true).await;
            match res {
                Ok((rep, ui_tree)) => {
                    // Save crisp PNG screenshot alongside the Markdown review packet
                    let mut saved_png: Option<String> = None;
                    if let Some((w, h, rgba)) = rt.video.grab_rgba_snapshot() {
                        if let Ok(png_bytes) = encode_png_rgba(w, h, &rgba) {
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs();
                            let path = Self::downloads_dir()
                                .join(format!("droidagent-review-{ts}.png"));
                            if std::fs::write(&path, &png_bytes).is_ok() {
                                saved_png = Some(path.display().to_string());
                            }
                        }
                    }

                    let md = format_ai_review_markdown(&rep, saved_png.as_deref(), None);
                    let nodes = parse_ui_nodes(&ui_tree);
                    let pkg = rep.env.package.clone();
                    let hint = ui_tree
                        .get("compose_hint")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    *ui_store.lock().unwrap() = (pkg, hint, nodes);
                    *store.lock().unwrap() = Some(rep);

                    let msg = match Clipboard::new().and_then(|mut cb| cb.set_text(md)) {
                        Ok(()) => "AI Review Packet copied! Paste (Ctrl+V) into Claude/Codex/Antigravity".into(),
                        Err(e) => format!("Clipboard error: {e}"),
                    };
                    *toast.lock().unwrap() =
                        Some((msg, Instant::now() + Duration::from_millis(2800)));
                }
                Err(e) => {
                    *toast.lock().unwrap() = Some((
                        format!("Diagnose error: {e}"),
                        Instant::now() + Duration::from_secs(2),
                    ));
                }
            }
            busy.store(false, Ordering::SeqCst);
            ctx_c.request_repaint();
        });
    }

    /// Captures a 4-frame 2x2 timestamped Motion Storyboard (great for games/animations) straight to clipboard!
    fn trigger_motion_storyboard(&self, ctx: &egui::Context) {
        if self.motion_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        self.show_toast("Capturing 2×2 Motion Storyboard (1.0s)...");
        let rt = self.rt.clone();
        let toast = self.toast_msg.clone();
        let busy = self.motion_busy.clone();
        let ctx_c = ctx.clone();

        self.tokio.spawn(async move {
            match rt.video.capture_motion_storyboard_rgba(320, 520).await {
                Ok((w, h, rgba, _fids)) => {
                    let img = ImageData {
                        width: w,
                        height: h,
                        bytes: Cow::Owned(rgba),
                    };
                    let msg = match Clipboard::new().and_then(|mut cb| cb.set_image(img)) {
                        Ok(()) => "Motion 2×2 Storyboard copied! Press Ctrl+V into chat".into(),
                        Err(e) => format!("Clipboard error: {e}"),
                    };
                    *toast.lock().unwrap() =
                        Some((msg, Instant::now() + Duration::from_millis(2600)));
                }
                Err(e) => {
                    *toast.lock().unwrap() = Some((
                        format!("Storyboard error: {e}"),
                        Instant::now() + Duration::from_secs(2),
                    ));
                }
            }
            busy.store(false, Ordering::SeqCst);
            ctx_c.request_repaint();
        });
    }

    fn trigger_refresh_diagnose(&mut self, ctx: &egui::Context, include_ui: bool) {
        if self.diag_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        self.last_diag_poll = Instant::now();
        let rt = self.rt.clone();
        let store = self.diag_report.clone();
        let ui_store = self.ui_nodes.clone();
        let busy = self.diag_busy.clone();
        let ctx_c = ctx.clone();

        self.tokio.spawn(async move {
            if let Ok((rep, ui_tree)) = rt.diagnose(None, include_ui).await {
                if include_ui {
                    let nodes = parse_ui_nodes(&ui_tree);
                    let pkg = rep.env.package.clone();
                    let hint = ui_tree
                        .get("compose_hint")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    *ui_store.lock().unwrap() = (pkg, hint, nodes);
                }
                *store.lock().unwrap() = Some(rep);
            }
            busy.store(false, Ordering::SeqCst);
            ctx_c.request_repaint();
        });
    }

    fn save_clip_30s(&self) {
        match self.rt.video.export_clip_h264(30) {
            Ok(bytes) => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let path = Self::downloads_dir().join(format!("droidagent-clip-{ts}.h264"));
                match std::fs::write(&path, &bytes) {
                    Ok(()) => {
                        if let Ok(mut cb) = Clipboard::new() {
                            let _ = cb.set_text(path.display().to_string());
                        }
                        self.show_toast(format!(
                            "Saved 30s clip ({:.0} KB) — path copied",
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
                    let parsed = parse_ui_nodes(&tree);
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
        if self.drawer_open {
            self.trigger_refresh_diagnose(ctx, true);
        }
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
        if self.rt.latest_event_seq() <= self.last_event_seq {
            if !self.marks.is_empty() {
                self.marks
                    .retain(|m| m.created.elapsed() < Duration::from_millis(750));
            }
            return;
        }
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

    /// Pro DevTool Studio Side Panel (Vitals | Inspect | Live) + Hero AI Review CTA + Compact Bottom Controls
    fn render_studio_drawer(
        &mut self,
        ctx: &egui::Context,
        meta: &crate::video::VideoMeta,
        dev_w: f32,
        dev_h: f32,
        paused: bool,
    ) {
        // Gentle background refresh every 5s ONLY while Studio is open
        if self.last_diag_poll.elapsed() > Duration::from_millis(5000) {
            self.trigger_refresh_diagnose(ctx, self.studio_tab == StudioTab::Inspect);
        }

        let report_opt = self.diag_report.lock().unwrap().clone();
        let diag_busy = self.diag_busy.load(Ordering::Relaxed);
        let review_busy = self.review_busy.load(Ordering::Relaxed);
        let motion_busy = self.motion_busy.load(Ordering::Relaxed);

        egui::SidePanel::right("studio_drawer")
            .exact_width(DRAWER_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(egui::Margin {
                        left: 6,
                        right: 10,
                        top: 4,
                        bottom: 12,
                    }),
            )
            .show(ctx, |ui| {
                let card_w = (ui.available_width() - 2.0).max(200.0);
                let card_h = (ui.available_height() - 2.0).max(200.0);
                egui::Frame::new()
                    .fill(BG_PANEL)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 10,
                        bottom: 10,
                    })
                    .stroke(Stroke::new(1.0_f32, BORDER_MED))
                    .show(ui, |ui| {
                        ui.set_width((card_w - 24.0).max(160.0));
                        ui.set_min_height((card_h - 20.0).max(160.0));
                        ui.set_max_width((card_w - 24.0).max(160.0));
                // ── 1. HEADER: Inspector + Mode/Decoder Tags ──
                ui.horizontal(|ui| {
                    let dot_col = if paused { ACCENT_AMBER } else { ACCENT_EMERALD };
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 3.0, dot_col);
                    ui.label(
                        egui::RichText::new("Inspector")
                            .size(12.5)
                            .strong()
                            .color(TXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let mode_txt = match report_opt.as_ref().map(|r| r.env.mode) {
                            Some(AppMode::GameCanvas) => "GAME",
                            Some(AppMode::Compose) => "COMPOSE",
                            Some(AppMode::Flutter) => "FLUTTER",
                            _ => "VIEWS",
                        };
                        draw_badge(ui, mode_txt, TXT_MUTED, BG_SURFACE);
                        let dec_short = if meta.decoder_name.contains("Zero-Copy") {
                            "NVDEC"
                        } else if meta.decoder_name.contains("D3D11") {
                            "D3D11"
                        } else {
                            "SW"
                        };
                        draw_badge(ui, dec_short, TXT_MUTED, BG_SURFACE);
                    });
                });

                ui.add_space(4.0);
                // Foreground package & refresh pill
                let pkg_display = report_opt
                    .as_ref()
                    .map(|r| {
                        if r.env.package.is_empty() {
                            format!("{}×{}", dev_w as u32, dev_h as u32)
                        } else {
                            let short_act = r.env.activity.rsplit('.').next().unwrap_or("");
                            if short_act.is_empty() {
                                r.env.package.clone()
                            } else {
                                format!("{} · {}", r.env.package, short_act)
                            }
                        }
                    })
                    .unwrap_or_else(|| format!("{}×{} · sampling...", dev_w as u32, dev_h as u32));

                ui.horizontal(|ui| {
                    let lbl_w = (ui.available_width() - 56.0).max(80.0);
                    ui.add_sized(
                        [lbl_w, 20.0],
                        egui::Label::new(
                            egui::RichText::new(pkg_display)
                                .size(11.0)
                                .color(TXT_MUTED)
                                .monospace(),
                        )
                        .truncate(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let lbl = if diag_busy { "Sync..." } else { "Sync" };
                        if sleek_pill_btn(
                            ui,
                            lbl,
                            48.0,
                            20.0,
                            BG_SURFACE,
                            BORDER_SUBTLE,
                            TXT_MUTED,
                        )
                        .clicked()
                        {
                            self.trigger_refresh_diagnose(ctx, true);
                        }
                    });
                });

                ui.add_space(10.0);

                // ── 2. ENGINEERING ACTIONS: Copy Report (Markdown + PNG) & Capture 2x2 ──
                let copied_review = self
                    .review_copied_until
                    .map(|u| Instant::now() < u)
                    .unwrap_or(false);
                if copied_review {
                    ctx.request_repaint_after(Duration::from_millis(150));
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let total_w = ui.available_width();
                    let review_w = (total_w - 6.0) * 0.60;
                    let motion_w = total_w - 6.0 - review_w;

                    let (r_lbl, r_bg, r_stroke, r_txt) = if review_busy {
                        ("Collecting...", BG_SURFACE, BORDER_MED, TXT_MUTED)
                    } else if copied_review {
                        ("Copied", BG_SURFACE, ACCENT_EMERALD, ACCENT_EMERALD)
                    } else {
                        ("Copy Report", BG_SURFACE, BORDER_MED, TXT_PRIMARY)
                    };
                    if sleek_pill_btn(ui, r_lbl, review_w, 28.0, r_bg, r_stroke, r_txt)
                        .on_hover_text("Copy Markdown diagnostic packet (gfxinfo + meminfo + logcat + UX audit + screenshot path)")
                        .clicked()
                    {
                        self.trigger_copy_ai_review(ctx);
                    }

                    let m_lbl = if motion_busy { "Capturing..." } else { "Capture 2×2" };
                    if sleek_pill_btn(
                        ui,
                        m_lbl,
                        motion_w,
                        28.0,
                        BG_SURFACE,
                        BORDER_SUBTLE,
                        TXT_MUTED,
                    )
                    .on_hover_text("Capture 4 frames over 1.0s as a 2×2 timestamped contact sheet and copy to clipboard")
                    .clicked()
                    {
                        self.trigger_motion_storyboard(ctx);
                    }
                });

                ui.add_space(8.0);

                // ── 3. SEGMENTED TABS: Vitals | Audit | Logs ──
                let issue_cnt = report_opt.as_ref().map(|r| r.ux_issues.len()).unwrap_or(0);
                let err_cnt = report_opt.as_ref().map(|r| r.logs.error_count).unwrap_or(0);

                egui::Frame::new()
                    .fill(BG_INPUT)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            let tw = (ui.available_width() - 4.0) / 3.0;
                            let tabs = [
                                (StudioTab::Vitals, "Vitals".to_string(), None),
                                (
                                    StudioTab::Inspect,
                                    if issue_cnt > 0 {
                                        format!("Audit ({issue_cnt})")
                                    } else {
                                        "Audit".to_string()
                                    },
                                    if issue_cnt > 0 { Some(ACCENT_AMBER) } else { None },
                                ),
                                (
                                    StudioTab::Live,
                                    if err_cnt > 0 {
                                        format!("Logs ({err_cnt})")
                                    } else {
                                        "Logs".to_string()
                                    },
                                    if err_cnt > 0 { Some(ACCENT_ROSE) } else { None },
                                ),
                            ];
                            for (tab, label, dot) in tabs {
                                let active = self.studio_tab == tab;
                                let bg = if active { BG_SURFACE } else { Color32::TRANSPARENT };
                                let stroke = if active { BORDER_MED } else { Color32::TRANSPARENT };
                                let tc = if active {
                                    TXT_PRIMARY
                                } else if let Some(c) = dot {
                                    c
                                } else {
                                    TXT_MUTED
                                };
                                if sleek_pill_btn(ui, &label, tw, 25.0, bg, stroke, tc).clicked() {
                                    self.studio_tab = tab;
                                    if tab == StudioTab::Inspect {
                                        self.trigger_refresh_diagnose(ctx, true);
                                    }
                                }
                            }
                        });
                    });

                ui.add_space(10.0);

                // Reserve clean space at the bottom for the pinned device control dock
                let body_h = (ui.available_height() - 94.0).max(120.0);

                egui::ScrollArea::vertical()
                    .id_salt("studio_body_scroll")
                    .max_height(body_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.studio_tab {
                        StudioTab::Vitals => {
                            self.render_tab_vitals(ui, meta, report_opt.as_ref());
                        }
                        StudioTab::Inspect => {
                            self.render_tab_inspect(ui, ctx, report_opt.as_ref());
                        }
                        StudioTab::Live => {
                            self.render_tab_live(ui, report_opt.as_ref());
                        }
                    });

                // ── 4. PINNED COMPACT BOTTOM DEVICE CONTROL DOCK ──
                ui.add_space(8.0);
                egui::Frame::new()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let bw = ((ui.available_width() - 20.0) / 5.0).max(36.0);
                            if sleek_pill_btn(ui, "Back", bw, 24.0, BG_SURFACE, BORDER_SUBTLE, TXT_PRIMARY).clicked() {
                                self.send_key(json!("back"));
                            }
                            if sleek_pill_btn(ui, "Home", bw, 24.0, BG_SURFACE, BORDER_SUBTLE, TXT_PRIMARY).clicked() {
                                self.send_key(json!("home"));
                            }
                            if sleek_pill_btn(ui, "Apps", bw, 24.0, BG_SURFACE, BORDER_SUBTLE, TXT_PRIMARY).clicked() {
                                self.send_key(json!("app_switch"));
                            }
                            if sleek_pill_btn(
                                ui,
                                "Allow",
                                bw,
                                24.0,
                                BG_SURFACE,
                                BORDER_SUBTLE,
                                TXT_PRIMARY,
                            )
                            .on_hover_text("Auto-allow Android permission dialog")
                            .clicked()
                            {
                                let rt = self.rt.clone();
                                let toast = self.toast_msg.clone();
                                let c = ctx.clone();
                                self.tokio.spawn(async move {
                                    let msg = match rt.handle_dialog("allow", true).await {
                                        Ok(r) if r.get("detected").and_then(|v| v.as_bool()) == Some(true) => {
                                            format!(
                                                "Allowed: {}",
                                                r.get("matched_text").and_then(|v| v.as_str()).unwrap_or("dialog")
                                            )
                                        }
                                        Ok(_) => "No permission dialog on screen".into(),
                                        Err(e) => format!("Dialog error: {e}"),
                                    };
                                    *toast.lock().unwrap() = Some((msg, Instant::now() + Duration::from_secs(2)));
                                    c.request_repaint();
                                });
                            }
                            if sleek_pill_btn(ui, "Power", bw, 24.0, BG_SURFACE, BORDER_SUBTLE, TXT_MUTED).clicked() {
                                self.send_key(json!("power"));
                            }
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let w = (ui.available_width() - 102.0).max(90.0);
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.text_input)
                                    .desired_width(w)
                                    .hint_text("Type or copy to phone...")
                                    .margin(egui::Margin::symmetric(8, 5)),
                            );
                            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if sleek_pill_btn(
                                ui,
                                "Clip",
                                42.0,
                                26.0,
                                BG_SURFACE,
                                BORDER_MED,
                                TXT_PRIMARY,
                            )
                            .on_hover_text("Copy text (UTF-8, Cyrillic, hashtags, emoji) to Android clipboard")
                            .clicked()
                                && !self.text_input.is_empty()
                            {
                                let txt = std::mem::take(&mut self.text_input);
                                let rt = self.rt.clone();
                                let toast = self.toast_msg.clone();
                                let c = ctx.clone();
                                self.tokio.spawn(async move {
                                    let msg = match rt.set_clipboard(&txt, false, true).await {
                                        Ok(v) if v.get("ok").and_then(|x| x.as_bool()) == Some(true) => {
                                            format!("Copied {} chars to phone clipboard", txt.chars().count())
                                        }
                                        Ok(_) => "Clipboard set failed".into(),
                                        Err(e) => format!("Clipboard error: {e}"),
                                    };
                                    *toast.lock().unwrap() = Some((msg, Instant::now() + Duration::from_secs(2)));
                                    c.request_repaint();
                                });
                            }
                            if (sleek_pill_btn(
                                ui,
                                "Send",
                                46.0,
                                26.0,
                                BG_SURFACE,
                                BORDER_MED,
                                TXT_PRIMARY,
                            )
                            .clicked()
                                || enter)
                                && !self.text_input.is_empty()
                            {
                                let txt = std::mem::take(&mut self.text_input);
                                self.send_text(txt);
                            }
                        });
                    });
                });
            });
    }

    fn render_tab_vitals(
        &mut self,
        ui: &mut egui::Ui,
        meta: &crate::video::VideoMeta,
        rep: Option<&DiagnoseReport>,
    ) {
        // 1. Live FPS Sparkline Card
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("LIVE STREAM").size(10.5).color(TXT_DIM).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("{:.1} Mbps", meta.bitrate_kbps as f32 / 1000.0))
                            .size(10.5)
                            .color(TXT_MUTED)
                            .monospace(),
                    );
                });
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let fps_col = if meta.fps >= 45.0 {
                    ACCENT_EMERALD
                } else if meta.fps >= 20.0 {
                    ACCENT_CYAN
                } else {
                    TXT_MUTED
                };
                ui.label(
                    egui::RichText::new(format!("{:.0}", meta.fps))
                        .size(24.0)
                        .strong()
                        .color(fps_col)
                        .monospace(),
                );
                ui.label(egui::RichText::new("FPS").size(11.0).color(TXT_MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(r) = rep {
                        let theme = match r.env.dark_mode {
                            Some(true) => "Dark",
                            Some(false) => "Light",
                            None => "Auto",
                        };
                        ui.label(
                            egui::RichText::new(format!(
                                "{}dpi · {} · {}",
                                r.env.density_dpi, theme, r.env.locale
                            ))
                            .size(10.5)
                            .color(TXT_DIM),
                        );
                    }
                });
            });
            ui.add_space(4.0);

            // Sparkline canvas
            let desired = Vec2::new(ui.available_width(), 48.0);
            let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(6), BG_INPUT);
            // Reference 60 & 30 fps guide lines
            let y30 = rect.bottom() - rect.height() * 0.45;
            p.line_segment(
                [Pos2::new(rect.left() + 4.0, y30), Pos2::new(rect.right() - 4.0, y30)],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 14)),
            );

            if self.fps_history.len() >= 2 {
                let n = self.fps_history.len();
                let mut pts = Vec::with_capacity(n);
                for (i, &v) in self.fps_history.iter().enumerate() {
                    let x = rect.left() + 4.0 + (i as f32 / (n - 1).max(1) as f32) * (rect.width() - 8.0);
                    let norm = (v / 66.0).clamp(0.04, 1.0);
                    let y = rect.bottom() - 4.0 - norm * (rect.height() - 8.0);
                    pts.push(Pos2::new(x, y));
                }
                for w in pts.windows(2) {
                    let seg_col = if w[1].y < rect.bottom() - rect.height() * 0.5 {
                        ACCENT_EMERALD
                    } else {
                        ACCENT_CYAN
                    };
                    p.line_segment([w[0], w[1]], Stroke::new(1.8_f32, seg_col));
                }
                if let Some(&last) = pts.last() {
                    p.circle_filled(last, 3.0, ACCENT_EMERALD);
                }
            }
        });

        ui.add_space(8.0);

        // 2. 3 Compact Metric Tiles: Jank% | RAM PSS | P95 Frame
        let (jank_str, jank_sub, jank_col, ram_str, ram_sub, p95_str, p95_sub, p95_col) =
            if let Some(r) = rep {
                let jc = if r.perf.jank_pct >= 15.0 {
                    ACCENT_ROSE
                } else if r.perf.jank_pct >= 5.0 {
                    ACCENT_AMBER
                } else {
                    ACCENT_EMERALD
                };
                let pc = if r.perf.p95_ms >= 24.0 {
                    ACCENT_ROSE
                } else if r.perf.p95_ms >= 16.7 {
                    ACCENT_AMBER
                } else {
                    ACCENT_EMERALD
                };
                (
                    format!("{:.1}%", r.perf.jank_pct),
                    format!("{}/{} f", r.perf.janky_frames, r.perf.total_frames),
                    jc,
                    format!("{:.0}M", r.perf.total_pss_mb),
                    format!("GFX {:.0}M", r.perf.graphics_mb),
                    format!("{:.0}ms", r.perf.p95_ms),
                    format!("p99 {:.0}ms", r.perf.p99_ms),
                    pc,
                )
            } else {
                (
                    "—".into(),
                    "sampling".into(),
                    TXT_MUTED,
                    "—".into(),
                    "PSS".into(),
                    "—".into(),
                    "gfxinfo".into(),
                    TXT_MUTED,
                )
            };

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let tw = (ui.available_width() - 12.0) / 3.0;
            metric_tile(ui, tw, "JANK", &jank_str, &jank_sub, jank_col);
            metric_tile(ui, tw, "RAM PSS", &ram_str, &ram_sub, ACCENT_CYAN);
            metric_tile(ui, tw, "P95 FRAME", &p95_str, &p95_sub, p95_col);
        });

        ui.add_space(8.0);

        // 3. Health & AI Readiness Summary Card
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("HEALTH & FINDINGS").size(10.5).color(TXT_DIM).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(r) = rep {
                        let th_col = if r.perf.thermal_status == "NONE" || r.perf.thermal_status == "OK" {
                            ACCENT_EMERALD
                        } else {
                            ACCENT_AMBER
                        };
                        ui.label(
                            egui::RichText::new(format!("Thermal: {}", r.perf.thermal_status))
                                .size(10.5)
                                .color(th_col),
                        );
                    }
                });
            });
            ui.add_space(6.0);

            if let Some(r) = rep {
                // Status pills row
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                    if r.logs.crash_detected {
                        draw_badge(ui, "CRASH", ACCENT_ROSE, BG_SURFACE);
                    } else {
                        draw_badge(ui, "0 crashes", ACCENT_EMERALD, BG_SURFACE);
                    }
                    if r.logs.error_count > 0 {
                        draw_badge(
                            ui,
                            &format!("{} errors", r.logs.error_count),
                            ACCENT_ROSE,
                            BG_SURFACE,
                        );
                    }
                    if r.logs.skipped_frames_count > 0 {
                        draw_badge(
                            ui,
                            &format!("{} skipped", r.logs.skipped_frames_count),
                            ACCENT_AMBER,
                            BG_SURFACE,
                        );
                    }
                    if r.ux_issues.is_empty() {
                        draw_badge(ui, "0 findings", ACCENT_EMERALD, BG_SURFACE);
                    } else {
                        draw_badge(
                            ui,
                            &format!("{} findings", r.ux_issues.len()),
                            ACCENT_AMBER,
                            BG_SURFACE,
                        );
                    }
                });

                if !r.ux_issues.is_empty() {
                    ui.add_space(6.0);
                    for issue in r.ux_issues.iter().take(5) {
                        if render_issue_row(ui, issue, self.highlighted_issue.as_ref()) {
                            self.toggle_highlight_issue(issue.clone());
                        }
                    }
                }
            } else {
                ui.label(egui::RichText::new("Collecting device vitals & logcat...").size(11.5).color(TXT_MUTED));
            }
        });
    }

    fn render_tab_inspect(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        rep: Option<&DiagnoseReport>,
    ) {
        // 1. Overlay Toggles: UI X-Ray + Game Coordinate Grid
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let bw = (ui.available_width() - 8.0) * 0.5;
            let (x_bg, x_st, x_tc) = if self.xray_on {
                (BG_SURFACE, ACCENT_CYAN, TXT_PRIMARY)
            } else {
                (BG_CARD, BORDER_SUBTLE, TXT_MUTED)
            };
            if sleek_pill_btn(ui, "UI Bounds (Alt+X)", bw, 26.0, x_bg, x_st, x_tc).clicked() {
                self.xray_on = !self.xray_on;
                if self.xray_on {
                    self.trigger_refresh_ui(ctx);
                }
            }

            let (g_bg, g_st, g_tc) = if self.grid_on {
                (BG_SURFACE, ACCENT_CYAN, TXT_PRIMARY)
            } else {
                (BG_CARD, BORDER_SUBTLE, TXT_MUTED)
            };
            if sleek_pill_btn(ui, "Coord Grid (Alt+G)", bw, 26.0, g_bg, g_st, g_tc)
                .on_hover_text("Overlay A1..D8 pixel coordinate grid over phone (ideal for Unity/Godot/Unreal games)")
                .clicked()
            {
                self.grid_on = !self.grid_on;
            }
        });

        ui.add_space(8.0);

        // 2. Hovered / Pinned UI Node Card
        let active_node = self.hovered_node.clone().or_else(|| self.pinned_node.clone());
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("INSPECTED NODE").size(10.5).color(TXT_DIM).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(ref n) = active_node {
                        if sleek_pill_btn(
                            ui,
                            "Copy Selector",
                            86.0,
                            20.0,
                            BG_SURFACE,
                            BORDER_MED,
                            TXT_PRIMARY,
                        )
                        .clicked()
                        {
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
                    }
                });
            });
            ui.add_space(5.0);
            if let Some(ref n) = active_node {
                let short_cls = n.cls.rsplit('.').next().unwrap_or(&n.cls);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("#{} {short_cls}", n.idx))
                            .size(12.0)
                            .strong()
                            .color(TXT_PRIMARY)
                            .monospace(),
                    );
                    if (n.flags & 1) != 0 {
                        draw_badge(ui, "clickable", TXT_MUTED, BG_SURFACE);
                    }
                    if (n.flags & 2) != 0 {
                        draw_badge(ui, "editable", TXT_MUTED, BG_SURFACE);
                    }
                });
                if !n.rid.is_empty() {
                    ui.label(
                        egui::RichText::new(format!("rid: {}", n.rid))
                            .size(11.0)
                            .color(ACCENT_EMERALD)
                            .monospace(),
                    );
                }
                if !n.text.is_empty() {
                    ui.label(
                        egui::RichText::new(format!("text: \"{}\"", n.text))
                            .size(11.0)
                            .color(ACCENT_CYAN),
                    );
                }
                if !n.desc.is_empty() {
                    ui.label(
                        egui::RichText::new(format!("desc: {}", n.desc))
                            .size(11.0)
                            .color(TXT_MUTED),
                    );
                }
                let dpi = rep.map(|r| r.env.density_dpi).unwrap_or(420) as f32 / 160.0;
                let w_dp = (n.bounds[2] - n.bounds[0]) as f32 / dpi;
                let h_dp = (n.bounds[3] - n.bounds[1]) as f32 / dpi;
                ui.label(
                    egui::RichText::new(format!(
                        "bounds: {:?}  ({:.0}×{:.0}dp)",
                        n.bounds, w_dp, h_dp
                    ))
                    .size(10.5)
                    .color(TXT_DIM)
                    .monospace(),
                );
            } else {
                ui.label(
                    egui::RichText::new("Enable UI X-Ray (Alt+X) and hover the phone. Alt+Click copies selector.")
                        .size(11.0)
                        .color(TXT_MUTED),
                );
            }
        });

        ui.add_space(8.0);

        // 3. Interactive Deterministic UX Audit List (click any item to spotlight it on phone!)
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("UX & LAYOUT AUDIT").size(10.5).color(TXT_DIM).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.highlighted_issue.is_some()
                        && sleek_pill_btn(ui, "Clear Pin", 62.0, 19.0, BG_SURFACE, BORDER_SUBTLE, TXT_MUTED)
                            .clicked()
                    {
                        self.highlighted_issue = None;
                    }
                });
            });
            ui.add_space(5.0);
            if let Some(r) = rep {
                if r.ux_issues.is_empty() {
                    ui.label(
                        egui::RichText::new("✓ No touch-target, contrast, overlap, or clipping issues detected.")
                            .size(11.5)
                            .color(ACCENT_EMERALD),
                    );
                } else {
                    for issue in &r.ux_issues {
                        if render_issue_row(ui, issue, self.highlighted_issue.as_ref()) {
                            self.toggle_highlight_issue(issue.clone());
                        }
                    }
                }
            } else {
                ui.label(egui::RichText::new("Running UX & WCAG contrast audit...").size(11.0).color(TXT_MUTED));
            }
        });
    }

    fn render_tab_live(&mut self, ui: &mut egui::Ui, rep: Option<&DiagnoseReport>) {
        // 1. Filtered Foreground App Logcat
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("APP LOGCAT").size(10.5).color(TXT_DIM).strong());
                if let Some(r) = rep {
                    if !r.logs.pid.is_empty() {
                        ui.label(
                            egui::RichText::new(format!("pid {}", r.logs.pid))
                                .size(10.0)
                                .color(TXT_DIM)
                                .monospace(),
                        );
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if sleek_pill_btn(ui, "Copy", 44.0, 19.0, BG_SURFACE, BORDER_SUBTLE, TXT_MUTED)
                        .clicked()
                    {
                        if let Some(r) = rep {
                            let dump = r
                                .logs
                                .entries
                                .iter()
                                .map(|e| format!("{} {}/{}: {}", e.ts, e.level, e.tag, e.msg))
                                .collect::<Vec<_>>()
                                .join("\n");
                            if let Ok(mut cb) = Clipboard::new() {
                                let _ = cb.set_text(dump);
                            }
                            self.show_toast("Copied app logcat!");
                        }
                    }
                    let filt_lbl = if self.logs_errors_only { "E/W" } else { "All" };
                    let filt_col = if self.logs_errors_only { ACCENT_AMBER } else { TXT_MUTED };
                    if sleek_pill_btn(ui, filt_lbl, 36.0, 19.0, BG_SURFACE, BORDER_SUBTLE, filt_col)
                        .clicked()
                    {
                        self.logs_errors_only = !self.logs_errors_only;
                    }
                });
            });
            ui.add_space(5.0);

            if let Some(r) = rep {
                let shown: Vec<_> = r
                    .logs
                    .entries
                    .iter()
                    .filter(|e| !self.logs_errors_only || matches!(e.level, 'E' | 'F' | 'W') || e.tag == "Choreographer")
                    .rev()
                    .take(18)
                    .collect();
                if shown.is_empty() {
                    ui.label(
                        egui::RichText::new("✓ Zero errors or warnings for foreground app.")
                            .size(11.0)
                            .color(ACCENT_EMERALD),
                    );
                } else {
                    for e in shown {
                        let col = match e.level {
                            'E' | 'F' => ACCENT_ROSE,
                            'W' => ACCENT_AMBER,
                            _ => TXT_MUTED,
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(
                                egui::RichText::new(format!("{}/{}", e.level, e.tag))
                                    .size(10.0)
                                    .color(col)
                                    .monospace()
                                    .strong(),
                            );
                            ui.label(
                                egui::RichText::new(&e.msg)
                                    .size(10.0)
                                    .color(TXT_PRIMARY)
                                    .monospace(),
                            );
                        });
                    }
                }
            } else {
                ui.label(egui::RichText::new("Loading foreground app logs...").size(11.0).color(TXT_MUTED));
            }
        });

        ui.add_space(8.0);

        // 2. Compact AI Action Timeline + Human Takeover Guard
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("AI TIMELINE").size(10.5).color(TXT_DIM).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.checkbox(&mut self.auto_pause_on_click, "Auto-pause on click");
                });
            });
            ui.add_space(4.0);
            for ev in self.rt.recent_events().into_iter().rev().take(15) {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        egui::RichText::new(&ev.kind)
                            .size(10.5)
                            .color(ACCENT_CYAN)
                            .monospace()
                            .strong(),
                    );
                    let detail = match ev.kind.as_str() {
                        "tap" => format!(
                            "({},{}) {}",
                            ev.data.get("x").and_then(|v| v.as_i64()).unwrap_or(0),
                            ev.data.get("y").and_then(|v| v.as_i64()).unwrap_or(0),
                            ev.data.get("label").and_then(|v| v.as_str()).unwrap_or("")
                        ),
                        "launch" => ev.data.get("package").and_then(|v| v.as_str()).unwrap_or("").into(),
                        "key" => ev.data.get("key").map(|v| v.to_string()).unwrap_or_default(),
                        _ => ev
                            .data
                            .get("reason")
                            .or_else(|| ev.data.get("serial"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .into(),
                    };
                    ui.label(
                        egui::RichText::new(detail)
                            .size(10.5)
                            .color(TXT_MUTED)
                            .monospace(),
                    );
                });
            }
        });
    }

    fn toggle_highlight_issue(&mut self, issue: UxIssue) {
        let same = self
            .highlighted_issue
            .as_ref()
            .map(|cur| cur.code == issue.code && cur.bounds == issue.bounds)
            .unwrap_or(false);
        if same {
            self.highlighted_issue = None;
        } else {
            self.highlighted_issue = Some(issue);
        }
    }

    fn toggle_always_on_top(&mut self, ctx: &egui::Context) {
        self.always_on_top = !self.always_on_top;
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if self.always_on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        }));
        self.show_toast(if self.always_on_top {
            "Pinned: Always on Top"
        } else {
            "Unpinned window"
        });
    }

    /// Floating Xcode iOS Simulator-style rounded pill control bar hovering cleanly above the phone.
    fn render_custom_titlebar(
        &mut self,
        ctx: &egui::Context,
        meta: &crate::video::VideoMeta,
        paused: bool,
    ) {
        let is_max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let copied_now = self
            .copied_until
            .map(|u| Instant::now() < u)
            .unwrap_or(false);

        let mut do_pause = false;
        let mut do_xray = false;
        let mut do_clip = false;
        let mut do_frame = false;
        let mut do_pin = false;
        let mut do_shot = false;
        let mut do_studio = false;
        let mut do_min = false;
        let mut do_max = false;
        let mut do_close = false;

        egui::TopBottomPanel::top("custom_titlebar")
            .exact_height(TITLEBAR_HEIGHT)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(egui::Margin {
                        left: 10,
                        right: 10,
                        top: 4,
                        bottom: 6,
                    }),
            )
            .show(ctx, |ui| {
                // Floating dark smoked-glass pill container with subtle soft-light hairline border
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(12, 13, 16, 228))
                    .corner_radius(CornerRadius::same(14))
                    .stroke(Stroke::new(1.0_f32, BORDER_TOOLBAR))
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 6,
                        top: 2,
                        bottom: 2,
                    })
                    .show(ui, |ui| {
                        let bar_rect = ui.max_rect();
                        let wide = bar_rect.width() >= 480.0;

                        // Draggable region on the left/middle of the floating pill
                        let controls_w = if wide { 276.0_f32 } else { 226.0_f32 };
                        let drag_rect = Rect::from_min_max(
                            bar_rect.min,
                            Pos2::new(
                                (bar_rect.right() - controls_w).max(bar_rect.left() + 44.0),
                                bar_rect.bottom(),
                            ),
                        );
                        let drag_resp = ui
                            .interact(drag_rect, ui.id().with("titlebar_drag"), Sense::click_and_drag())
                            .on_hover_cursor(egui::CursorIcon::Grab);
                        if drag_resp.double_clicked() {
                            do_max = true;
                        } else if drag_resp.drag_started_by(egui::PointerButton::Primary) {
                            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                        }

                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;

                            // Minimalist Xcode-style left indicator: live status dot + model & FPS (no logo clutter!)
                            let dot_col = if paused { ACCENT_AMBER } else { ACCENT_EMERALD };
                            let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                            ui.painter().circle_filled(dr.center(), 3.0, dot_col);

                            if wide {
                                let label = if !self.rt.session.model.is_empty() {
                                    format!("{} · {:.0} fps", self.rt.session.model, meta.fps)
                                } else {
                                    format!("{:.0} fps", meta.fps)
                                };
                                ui.label(
                                    egui::RichText::new(label)
                                        .size(11.0)
                                        .color(Color32::from_rgb(228, 228, 234))
                                        .monospace(),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new(format!("{:.0} fps", meta.fps))
                                        .size(10.5)
                                        .color(Color32::from_rgb(190, 190, 198))
                                        .monospace(),
                                );
                            }

                            // Right: unified compact simulator controls (right-to-left)
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;

                                // Close button (round crimson hover)
                                let (cr, c_resp) = ui.allocate_exact_size(Vec2::new(24.0, 22.0), Sense::click());
                                if c_resp.hovered() {
                                    ui.painter().rect_filled(cr, CornerRadius::same(11), Color32::from_rgb(225, 29, 72));
                                }
                                let c_col = if c_resp.hovered() { Color32::WHITE } else { TXT_MUTED };
                                let cc = cr.center();
                                let s = 3.8_f32;
                                ui.painter().line_segment(
                                    [Pos2::new(cc.x - s, cc.y - s), Pos2::new(cc.x + s, cc.y + s)],
                                    Stroke::new(1.25_f32, c_col),
                                );
                                ui.painter().line_segment(
                                    [Pos2::new(cc.x + s, cc.y - s), Pos2::new(cc.x - s, cc.y + s)],
                                    Stroke::new(1.25_f32, c_col),
                                );
                                if c_resp.on_hover_text("Close").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    do_close = true;
                                }

                                // Minimize button
                                let (nr, n_resp) = ui.allocate_exact_size(Vec2::new(22.0, 22.0), Sense::click());
                                if n_resp.hovered() {
                                    ui.painter().rect_filled(nr, CornerRadius::same(11), BG_SURFACE);
                                }
                                let n_col = if n_resp.hovered() { TXT_PRIMARY } else { TXT_MUTED };
                                let nc = nr.center();
                                ui.painter().line_segment(
                                    [Pos2::new(nc.x - 4.0, nc.y + 0.5), Pos2::new(nc.x + 4.0, nc.y + 0.5)],
                                    Stroke::new(1.2_f32, n_col),
                                );
                                if n_resp.on_hover_text("Minimize").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    do_min = true;
                                }

                                // Subtle vertical divider
                                let (div_r, _) = ui.allocate_exact_size(Vec2::new(6.0, 14.0), Sense::hover());
                                ui.painter().line_segment(
                                    [Pos2::new(div_r.center().x, div_r.top()), Pos2::new(div_r.center().x, div_r.bottom())],
                                    Stroke::new(1.0_f32, BORDER_SUBTLE),
                                );

                                // Helper for Material icon pill buttons
                                let pill_ic = |ui: &mut egui::Ui, tex: &TextureHandle, active: bool, tint: Color32, active_bg: Color32, tip: &str| -> bool {
                                    let (r, resp) = ui.allocate_exact_size(Vec2::new(24.0, 22.0), Sense::click());
                                    if active {
                                        ui.painter().rect_filled(r, CornerRadius::same(11), active_bg);
                                    } else if resp.hovered() {
                                        ui.painter().rect_filled(r, CornerRadius::same(11), BG_SURFACE);
                                    }
                                    ui.painter().image(
                                        tex.id(),
                                        Rect::from_center_size(r.center(), Vec2::splat(14.0)),
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        if active { tint } else if resp.hovered() { TXT_PRIMARY } else { TXT_MUTED },
                                    );
                                    resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                                };

                                // Studio
                                if pill_ic(
                                    ui,
                                    &self.icons.studio,
                                    self.drawer_open,
                                    ACCENT_CYAN,
                                    Color32::from_rgba_unmultiplied(34, 211, 238, 36),
                                    "Toggle AI Studio (Tab)",
                                ) {
                                    do_studio = true;
                                }

                                // Screenshot (Ctrl+S)
                                if pill_ic(
                                    ui,
                                    if copied_now { &self.icons.check } else { &self.icons.camera },
                                    copied_now,
                                    ACCENT_EMERALD,
                                    Color32::from_rgba_unmultiplied(52, 211, 153, 38),
                                    "Copy Screenshot (Ctrl+S -> Ctrl+V)",
                                ) {
                                    do_shot = true;
                                }

                                // Pin Always-on-Top
                                let (pr, p_resp) = ui.allocate_exact_size(Vec2::new(24.0, 22.0), Sense::click());
                                if self.always_on_top {
                                    ui.painter().rect_filled(pr, CornerRadius::same(11), Color32::from_rgba_unmultiplied(34, 211, 238, 36));
                                } else if p_resp.hovered() {
                                    ui.painter().rect_filled(pr, CornerRadius::same(11), BG_SURFACE);
                                }
                                let p_col = if self.always_on_top {
                                    ACCENT_CYAN
                                } else if p_resp.hovered() {
                                    TXT_PRIMARY
                                } else {
                                    TXT_MUTED
                                };
                                let pc = pr.center();
                                ui.painter().line_segment([Pos2::new(pc.x - 3.2, pc.y - 4.2), Pos2::new(pc.x + 3.2, pc.y - 4.2)], Stroke::new(1.25_f32, p_col));
                                ui.painter().line_segment([Pos2::new(pc.x - 2.1, pc.y - 4.2), Pos2::new(pc.x - 3.5, pc.y + 0.7)], Stroke::new(1.15_f32, p_col));
                                ui.painter().line_segment([Pos2::new(pc.x + 2.1, pc.y - 4.2), Pos2::new(pc.x + 3.5, pc.y + 0.7)], Stroke::new(1.15_f32, p_col));
                                ui.painter().line_segment([Pos2::new(pc.x - 4.2, pc.y + 0.7), Pos2::new(pc.x + 4.2, pc.y + 0.7)], Stroke::new(1.25_f32, p_col));
                                ui.painter().line_segment([Pos2::new(pc.x, pc.y + 0.7), Pos2::new(pc.x, pc.y + 4.8)], Stroke::new(1.25_f32, p_col));
                                if p_resp.on_hover_text("Pin Always on Top (Alt+T)").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    do_pin = true;
                                }

                                // Phone Frame toggle (Alt+B)
                                let (fr, f_resp) = ui.allocate_exact_size(Vec2::new(24.0, 22.0), Sense::click());
                                if self.phone_frame {
                                    ui.painter().rect_filled(fr, CornerRadius::same(11), Color32::from_rgba_unmultiplied(34, 211, 238, 30));
                                } else if f_resp.hovered() {
                                    ui.painter().rect_filled(fr, CornerRadius::same(11), BG_SURFACE);
                                }
                                let f_col = if self.phone_frame {
                                    ACCENT_CYAN
                                } else if f_resp.hovered() {
                                    TXT_PRIMARY
                                } else {
                                    TXT_MUTED
                                };
                                let ph_rect = Rect::from_center_size(fr.center(), Vec2::new(8.5, 13.5));
                                ui.painter().rect_stroke(ph_rect, CornerRadius::same(2), Stroke::new(1.2_f32, f_col), StrokeKind::Inside);
                                ui.painter().circle_filled(Pos2::new(ph_rect.center().x, ph_rect.top() + 2.4), 0.9, f_col);
                                if f_resp.on_hover_text("Toggle Phone Silhouette (Alt+B)").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    do_frame = true;
                                }

                                // 30s RAM H.264 Clip
                                if wide
                                    && pill_ic(
                                        ui,
                                        &self.icons.movie,
                                        false,
                                        ACCENT_CYAN,
                                        BG_SURFACE,
                                        "Save last 30s H.264 clip from RAM",
                                    )
                                {
                                    do_clip = true;
                                }

                                // UI X-Ray (Alt+X)
                                if pill_ic(
                                    ui,
                                    &self.icons.xray,
                                    self.xray_on,
                                    ACCENT_CYAN,
                                    Color32::from_rgba_unmultiplied(34, 211, 238, 36),
                                    "UI X-Ray Inspector (Alt+X)",
                                ) {
                                    do_xray = true;
                                }

                                // Pause / Resume AI Agent (Alt+P)
                                if pill_ic(
                                    ui,
                                    if paused { &self.icons.play } else { &self.icons.pause },
                                    paused,
                                    ACCENT_AMBER,
                                    Color32::from_rgba_unmultiplied(251, 191, 36, 42),
                                    if paused { "Resume AI Agent (Alt+P)" } else { "Pause AI Agent (Alt+P)" },
                                ) {
                                    do_pause = true;
                                }
                            });
                        });
                    });
            });

        if do_pause {
            if paused {
                self.rt.resume();
                self.show_toast("AI Agent resumed");
            } else {
                self.rt.pause("manual");
                self.show_toast("AI Agent paused");
            }
        }
        if do_xray {
            self.xray_on = !self.xray_on;
            if self.xray_on {
                self.trigger_refresh_ui(ctx);
            }
        }
        if do_clip {
            self.save_clip_30s();
        }
        if do_frame {
            self.phone_frame = !self.phone_frame;
            self.show_toast(if self.phone_frame {
                "Phone Silhouette: ON"
            } else {
                "Borderless Screen Only"
            });
        }
        if do_pin {
            self.toggle_always_on_top(ctx);
        }
        if do_shot {
            self.copy_screenshot_to_clipboard();
        }
        if do_studio {
            self.toggle_drawer(ctx);
        }
        if do_min {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        }
        if do_max {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_max));
        }
        if do_close {
            // Kill on-device server & adb forwards immediately, then exit cleanly so the terminal never hangs!
            self.rt.session.force_cleanup();
            std::process::exit(0);
        }
    }

    /// 8-direction invisible edge/corner resize handles (NO outer rectangular box!).
    fn handle_frameless_resize(&self, ctx: &egui::Context) {
        let is_max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let screen = ctx.screen_rect();

        if self.fullscreen || is_max || self.dragging {
            return;
        }
        let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
            return;
        };
        let edge = 7.0_f32;
        let left = pos.x <= screen.left() + edge;
        let right = pos.x >= screen.right() - edge;
        let top = pos.y <= screen.top() + edge;
        let bottom = pos.y >= screen.bottom() - edge;

        let dir = match (left, right, top, bottom) {
            (true, _, true, _) => Some((ResizeDirection::NorthWest, egui::CursorIcon::ResizeNwSe)),
            (_, true, true, _) => Some((ResizeDirection::NorthEast, egui::CursorIcon::ResizeNeSw)),
            (true, _, _, true) => Some((ResizeDirection::SouthWest, egui::CursorIcon::ResizeNeSw)),
            (_, true, _, true) => Some((ResizeDirection::SouthEast, egui::CursorIcon::ResizeNwSe)),
            (true, _, _, _) => Some((ResizeDirection::West, egui::CursorIcon::ResizeHorizontal)),
            (_, true, _, _) => Some((ResizeDirection::East, egui::CursorIcon::ResizeHorizontal)),
            (_, _, true, _) => Some((ResizeDirection::North, egui::CursorIcon::ResizeVertical)),
            (_, _, _, true) => Some((ResizeDirection::South, egui::CursorIcon::ResizeVertical)),
            _ => None,
        };

        if let Some((resize_dir, cursor)) = dir {
            ctx.set_cursor_icon(cursor);
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(resize_dir));
            }
        }
    }
}

impl eframe::App for NativeMirrorApp {
    /// True per-pixel transparent framebuffer so ONLY the floating phone & floating pill bar appear!
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if self.fullscreen {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            [0.0, 0.0, 0.0, 0.0]
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(gl) = gl {
            self.yuv_gl.lock().unwrap().destroy(gl);
        }
        self.rt.session.force_cleanup();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync_events_to_ghost();
        let meta = self.rt.video.meta();
        let dev_w = meta.device_width.max(self.rt.session.width).max(1) as f32;
        let dev_h = meta.device_height.max(self.rt.session.height).max(1) as f32;
        let paused = self.rt.is_paused();

        // Drag-and-drop local videos/images straight onto the phone window -> Gallery (/sdcard/DCIM/droidagent/)
        let hovered_files: Vec<String> = ctx.input(|i| {
            i.raw
                .hovered_files
                .iter()
                .map(|f| {
                    f.path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|s| s.to_str())
                        .unwrap_or("media file")
                        .to_string()
                })
                .collect()
        });
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            for path in dropped {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file")
                    .to_string();
                let total_mb = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) as f64
                    / (1024.0 * 1024.0);
                let rt = self.rt.clone();
                let up_store = self.upload_state.clone();
                let c = ctx.clone();

                *up_store.lock().unwrap() = Some(UploadStatus {
                    file_name: name.clone(),
                    total_mb,
                    progress: 0.04,
                    stage: "Starting upload...".into(),
                    done: false,
                    error: false,
                    finished_at: None,
                });

                self.tokio.spawn(async move {
                    let up_cb = up_store.clone();
                    let ctx_cb = c.clone();
                    let name_cb = name.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        rt.session.push_media_with_progress(
                            &path,
                            "/sdcard/DCIM/droidagent",
                            true,
                            move |frac, stage| {
                                *up_cb.lock().unwrap() = Some(UploadStatus {
                                    file_name: name_cb.clone(),
                                    total_mb,
                                    progress: frac,
                                    stage: stage.to_string(),
                                    done: false,
                                    error: false,
                                    finished_at: None,
                                });
                                ctx_cb.request_repaint();
                            },
                        )
                    })
                    .await;

                    match res {
                        Ok(Ok(_)) => {
                            *up_store.lock().unwrap() = Some(UploadStatus {
                                file_name: name,
                                total_mb,
                                progress: 1.0,
                                stage: "Saved to Gallery (/DCIM/droidagent)".into(),
                                done: true,
                                error: false,
                                finished_at: Some(Instant::now() + Duration::from_millis(3000)),
                            });
                        }
                        Ok(Err(e)) => {
                            *up_store.lock().unwrap() = Some(UploadStatus {
                                file_name: name,
                                total_mb,
                                progress: 1.0,
                                stage: format!("Upload failed: {e}"),
                                done: true,
                                error: true,
                                finished_at: Some(Instant::now() + Duration::from_millis(3600)),
                            });
                        }
                        Err(e) => {
                            *up_store.lock().unwrap() = Some(UploadStatus {
                                file_name: name,
                                total_mb,
                                progress: 1.0,
                                stage: format!("Upload error: {e}"),
                                done: true,
                                error: true,
                                finished_at: Some(Instant::now() + Duration::from_millis(3600)),
                            });
                        }
                    }
                    c.request_repaint();
                });
            }
        }

        // Sample FPS for sparkline every 450ms (negligible cost)
        if self.last_fps_sample.elapsed() >= Duration::from_millis(450) {
            self.last_fps_sample = Instant::now();
            if self.fps_history.len() >= 52 {
                self.fps_history.pop_front();
            }
            self.fps_history.push_back(meta.fps);
        }

        // Global shortcuts
        if !ctx.wants_keyboard_input() {
            let mut copy_shot = false;
            let mut toggle_studio = false;
            let mut toggle_fs = false;
            let mut toggle_xray = false;
            let mut toggle_grid = false;
            let mut toggle_pause = false;
            let mut toggle_pin = false;
            let mut toggle_frame = false;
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
                            } else if modifiers.alt && *key == egui::Key::G {
                                toggle_grid = true;
                            } else if modifiers.alt && *key == egui::Key::P {
                                toggle_pause = true;
                            } else if modifiers.alt && *key == egui::Key::T {
                                toggle_pin = true;
                            } else if modifiers.alt && *key == egui::Key::B {
                                toggle_frame = true;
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
            if toggle_grid {
                self.grid_on = !self.grid_on;
                self.show_toast(if self.grid_on {
                    "Game Coordinate Grid: ON"
                } else {
                    "Game Coordinate Grid: OFF"
                });
            }
            if toggle_pause {
                if paused {
                    self.rt.resume();
                } else {
                    self.rt.pause("manual");
                }
            }
            if toggle_pin {
                self.toggle_always_on_top(ctx);
            }
            if toggle_frame {
                self.phone_frame = !self.phone_frame;
                self.show_toast(if self.phone_frame {
                    "Phone Silhouette: ON"
                } else {
                    "Borderless Screen Only"
                });
            }
        }

        // Custom sleek 28px Titlebar (hidden in F11 fullscreen)
        if !self.fullscreen {
            self.render_custom_titlebar(ctx, &meta, paused);
        }

        // Pro Studio Drawer
        if self.drawer_open {
            self.render_studio_drawer(ctx, &meta, dev_w, dev_h, paused);
        }

        // Phone Stage: TRUE TRANSPARENT floating Samsung Galaxy Titanium Silhouette (zero outer box!)
        let show_bezel = self.phone_frame && !self.fullscreen;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(if self.fullscreen {
                        Color32::BLACK
                    } else {
                        Color32::TRANSPARENT
                    })
                    .inner_margin(0.0),
            )
            .show(ctx, |ui| {
                let avail = ui.available_rect_before_wrap();
                let aspect = dev_w / dev_h;

                let (vid_rect, screen_radius) = if show_bezel {
                    // Always reserve strictly more than outer_pad (~13px) on ALL 4 sides so rounded
                    // titanium top/bottom corners & right hardware buttons are NEVER clipped!
                    let pad_x = 18.0_f32;
                    let pad_top = 15.0_f32;
                    let pad_bot = 16.0_f32;
                    let inner_w = (avail.width() - pad_x * 2.0).max(120.0);
                    let inner_h = (avail.height() - pad_top - pad_bot).max(200.0);
                    let (vw, vh) = if inner_w / inner_h > aspect {
                        (inner_h * aspect, inner_h)
                    } else {
                        (inner_w, inner_w / aspect)
                    };
                    let center = Pos2::new(avail.center().x, avail.top() + pad_top + inner_h * 0.5);
                    let vr = Rect::from_center_size(center, Vec2::new(vw, vh));
                    let scr_r = (vw * 0.088).clamp(14.0, 34.0);

                    // Draw Samsung Galaxy S23/S24 Titanium Graphite Chassis floating directly over desktop!
                    let bezel = (vw * 0.023).clamp(5.5, 9.5);
                    let outer_pad = bezel + 3.0;
                    let body_rect = vr.expand(bezel);
                    let chassis_rect = vr.expand(outer_pad);
                    let body_r = scr_r + bezel * 0.72;
                    let chassis_r = scr_r + outer_pad * 0.78;

                    // Metallic Titanium Graphite outer rail (solid opaque alpha=255 so it floats cleanly!)
                    ui.painter().rect_filled(
                        chassis_rect,
                        CornerRadius::same(chassis_r.round() as u8),
                        Color32::from_rgb(38, 44, 56),
                    );
                    // Crisp specular metallic rim highlight
                    ui.painter().rect_stroke(
                        chassis_rect,
                        CornerRadius::same(chassis_r.round() as u8),
                        Stroke::new(1.3_f32, Color32::from_rgb(78, 90, 112)),
                        StrokeKind::Inside,
                    );
                    // Deep obsidian front glass bezel
                    ui.painter().rect_filled(
                        body_rect,
                        CornerRadius::same(body_r.round() as u8),
                        Color32::from_rgb(6, 7, 10),
                    );
                    // Subtle inner glass reflection edge
                    ui.painter().rect_stroke(
                        body_rect,
                        CornerRadius::same(body_r.round() as u8),
                        Stroke::new(1.0_f32, Color32::from_rgb(24, 29, 39)),
                        StrokeKind::Inside,
                    );
                    // Micro earpiece speaker slit centered in top bezel
                    let spk_w = (vw * 0.16).clamp(32.0, 68.0);
                    let spk_y = body_rect.top() + (bezel * 0.44);
                    ui.painter().rect_filled(
                        Rect::from_center_size(Pos2::new(vr.center().x, spk_y), Vec2::new(spk_w, 2.2)),
                        CornerRadius::same(2),
                        Color32::from_rgb(28, 33, 44),
                    );

                    // Clickable Samsung Right-Side Hardware Buttons (Volume Up, Volume Down, Power)!
                    let btn_x = chassis_rect.right();
                    let btn_w = 4.2_f32;
                    let vol_up_r = Rect::from_min_size(
                        Pos2::new(btn_x - 0.5, chassis_rect.top() + chassis_rect.height() * 0.21),
                        Vec2::new(btn_w, (chassis_rect.height() * 0.068).clamp(24.0, 50.0)),
                    );
                    let vol_dn_r = Rect::from_min_size(
                        Pos2::new(btn_x - 0.5, vol_up_r.bottom() + 2.0),
                        Vec2::new(btn_w, vol_up_r.height()),
                    );
                    let pwr_r = Rect::from_min_size(
                        Pos2::new(btn_x - 0.5, vol_dn_r.bottom() + (chassis_rect.height() * 0.038).clamp(14.0, 30.0)),
                        Vec2::new(btn_w, (chassis_rect.height() * 0.072).clamp(26.0, 54.0)),
                    );

                    let hw_btn = |ui: &mut egui::Ui, r: Rect, id_s: &str, tip: &str| -> bool {
                        let resp = ui
                            .interact(r.expand(3.0), ui.id().with(id_s), Sense::click())
                            .on_hover_text(tip)
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        let col = if resp.hovered() {
                            ACCENT_CYAN
                        } else {
                            Color32::from_rgb(72, 84, 106)
                        };
                        ui.painter().rect_filled(r, CornerRadius::same(2), col);
                        resp.clicked()
                    };
                    if hw_btn(ui, vol_up_r, "hw_vol_up", "Volume Up") {
                        self.send_key(json!("volume_up"));
                    }
                    if hw_btn(ui, vol_dn_r, "hw_vol_dn", "Volume Down") {
                        self.send_key(json!("volume_down"));
                    }
                    if hw_btn(ui, pwr_r, "hw_pwr", "Power Button") {
                        self.send_key(json!("power"));
                    }

                    (vr, scr_r)
                } else {
                    let pad = if self.fullscreen { 0.0 } else { 4.0 };
                    let iw = (avail.width() - pad * 2.0).max(120.0);
                    let ih = (avail.height() - pad * 2.0).max(200.0);
                    let (vw, vh) = if iw / ih > aspect {
                        (ih * aspect, ih)
                    } else {
                        (iw, iw / aspect)
                    };
                    let r = if self.fullscreen { 0.0_f32 } else { 18.0_f32 };
                    (Rect::from_center_size(avail.center(), Vec2::new(vw, vh)), r)
                };

                if meta.frame_id > 0 {
                    let yuv_gl = self.yuv_gl.clone();
                    let video = self.rt.video.clone();
                    let (rw, rh, rad) = (vid_rect.width(), vid_rect.height(), screen_radius);
                    let cb = egui_glow::CallbackFn::new(move |_info, painter| {
                        yuv_gl.lock().unwrap().paint(painter.gl(), &video, rw, rh, rad);
                    });
                    ui.painter().add(PaintCallback {
                        rect: vid_rect,
                        callback: Arc::new(cb),
                    });
                } else {
                    ui.painter().text(
                        avail.center(),
                        Align2::CENTER_CENTER,
                        "Connecting to Android H.264 stream...",
                        FontId::proportional(14.0),
                        Color32::from_gray(160),
                    );
                }

                // Authentic Samsung Infinity-O Punch-Hole Front Camera (subtle glass lens + glint!)
                if show_bezel {
                    let cam_r = (vid_rect.width() * 0.0155).clamp(4.0, 6.8);
                    let cam_c = Pos2::new(
                        vid_rect.center().x,
                        vid_rect.top() + (vid_rect.height() * 0.018).clamp(9.0, 15.0),
                    );
                    ui.painter().circle_filled(cam_c, cam_r + 1.0, Color32::from_rgb(8, 10, 14));
                    ui.painter().circle_filled(cam_c, cam_r * 0.62, Color32::from_rgb(16, 24, 38));
                    ui.painter().circle_filled(
                        Pos2::new(cam_c.x - cam_r * 0.22, cam_c.y - cam_r * 0.22),
                        (cam_r * 0.22).max(1.0),
                        Color32::from_rgba_unmultiplied(125, 211, 252, 130),
                    );
                }

                // Optional Game Coordinate Grid Overlay (A1..D8 + exact device pixel coords!)
                if self.grid_on {
                    let cols = 4usize;
                    let rows = 8usize;
                    let line_stroke = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(167, 139, 250, 90));
                    for c in 1..cols {
                        let x = vid_rect.left() + (c as f32 / cols as f32) * vid_rect.width();
                        ui.painter().line_segment(
                            [Pos2::new(x, vid_rect.top()), Pos2::new(x, vid_rect.bottom())],
                            line_stroke,
                        );
                    }
                    for r in 1..rows {
                        let y = vid_rect.top() + (r as f32 / rows as f32) * vid_rect.height();
                        ui.painter().line_segment(
                            [Pos2::new(vid_rect.left(), y), Pos2::new(vid_rect.right(), y)],
                            line_stroke,
                        );
                    }
                    for r in 0..rows {
                        for c in 0..cols {
                            let gx = vid_rect.left() + (c as f32 / cols as f32) * vid_rect.width() + 4.0;
                            let gy = vid_rect.top() + (r as f32 / rows as f32) * vid_rect.height() + 3.0;
                            let cx = ((c as f32 + 0.5) * dev_w / cols as f32).round() as i32;
                            let cy = ((r as f32 + 0.5) * dev_h / rows as f32).round() as i32;
                            let lbl = format!("{}{} {},{}", (b'A' + c as u8) as char, r + 1, cx, cy);
                            ui.painter().text(
                                Pos2::new(gx, gy),
                                Align2::LEFT_TOP,
                                lbl,
                                FontId::monospace(9.5),
                                Color32::from_rgba_unmultiplied(221, 214, 254, 200),
                            );
                        }
                    }
                }

                // Spotlight highlight box when user clicks a UX Audit finding in Studio!
                if let Some(ref issue) = self.highlighted_issue {
                    if let Some(b) = issue.bounds {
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
                        let col = if issue.severity == "error" {
                            ACCENT_ROSE
                        } else {
                            ACCENT_AMBER
                        };
                        ui.painter().rect_filled(
                            r,
                            CornerRadius::same(3),
                            Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 42),
                        );
                        ui.painter().rect_stroke(
                            r,
                            CornerRadius::same(3),
                            Stroke::new(2.2_f32, col),
                            StrokeKind::Outside,
                        );
                    }
                }

                if paused {
                    ui.painter().rect_stroke(
                        vid_rect,
                        CornerRadius::ZERO,
                        Stroke::new(2.0_f32, Color32::from_rgba_unmultiplied(251, 191, 36, 220)),
                        StrokeKind::Inside,
                    );
                }

                let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
                let near_top = pointer_pos
                    .map(|p| avail.contains(p) && (p.y - avail.top()) <= 64.0)
                    .unwrap_or(false);
                if near_top {
                    self.dock_show_until = Instant::now() + Duration::from_millis(1200);
                }
                let dock_target = if Instant::now() < self.dock_show_until { 1.0_f32 } else { 0.0_f32 };
                if (self.dock_alpha - dock_target).abs() > 0.01 {
                    self.dock_alpha += (dock_target - self.dock_alpha) * 0.25;
                    ctx.request_repaint();
                } else {
                    self.dock_alpha = dock_target;
                }

                let dock_rect = Rect::from_center_size(
                    Pos2::new(avail.center().x, avail.top() + 26.0),
                    Vec2::new(288.0, 36.0),
                );
                let pointer_over_dock = self.dock_alpha > 0.2
                    && pointer_pos.map(|p| dock_rect.expand(4.0).contains(p)).unwrap_or(false);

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

                    let (prim_down, prim_released, alt_down) = ctx.input(|i| {
                        (
                            i.pointer.primary_pressed(),
                            i.pointer.primary_released(),
                            i.modifiers.alt,
                        )
                    });

                    if prim_down {
                        if let Some(p) = pointer_pos {
                            let scr = ctx.screen_rect();
                            let on_resize_edge = !self.fullscreen
                                && (p.x <= scr.left() + 5.0
                                    || p.x >= scr.right() - 5.0
                                    || p.y <= scr.top() + 5.0
                                    || p.y >= scr.bottom() - 5.0);
                            if vid_rect.contains(p) && !on_resize_edge {
                                if alt_down && self.xray_on {
                                    if let Some(ref n) = self.hovered_node {
                                        self.pinned_node = Some(n.clone());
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

                // UI X-Ray overlay + floating hover tooltip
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
                            ACCENT_CYAN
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
                            Stroke::new(if is_hover { 2.0_f32 } else { 1.0_f32 }, col),
                            StrokeKind::Inside,
                        );
                    }

                    if let (Some(ref n), Some(p)) = (&self.hovered_node, pointer_pos) {
                        let mut lines = vec![format!("#{} {}", n.idx, n.cls.rsplit('.').next().unwrap_or(&n.cls))];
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
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(34, 211, 238, 120)),
                            StrokeKind::Inside,
                        );
                        ui.painter().galley(tip_rect.min + Vec2::new(8.0, 6.0), galley, Color32::WHITE);
                    }
                }

                // 60 FPS Ghost Cursor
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
                            ui.painter().circle_stroke(p1, rad, Stroke::new(2.0_f32, col));
                            if !m.human {
                                ui.painter().line_segment(
                                    [Pos2::new(p1.x - rad * 0.55, p1.y), Pos2::new(p1.x + rad * 0.55, p1.y)],
                                    Stroke::new(1.8_f32, col),
                                );
                                ui.painter().line_segment(
                                    [Pos2::new(p1.x, p1.y - rad * 0.55), Pos2::new(p1.x, p1.y + rad * 0.55)],
                                    Stroke::new(1.8_f32, col),
                                );
                            }
                        } else {
                            let p2 = Pos2::new(
                                vid_rect.left() + (m.x2 / dev_w) * vid_rect.width(),
                                vid_rect.top() + (m.y2 / dev_h) * vid_rect.height(),
                            );
                            ui.painter().line_segment([p1, p2], Stroke::new(2.5_f32, col));
                        }
                    }
                }

                // Dynamic Island overlay ONLY in F11 Fullscreen (outside fullscreen, all controls live cleanly in the floating top Simulator Pill!)
                let copied_now = self
                    .copied_until
                    .map(|u| Instant::now() < u)
                    .unwrap_or(false);
                if copied_now {
                    ctx.request_repaint_after(Duration::from_millis(120));
                }

                if self.fullscreen && self.dock_alpha > 0.03 {
                    let a = self.dock_alpha;
                    let bg = Color32::from_rgba_unmultiplied(14, 18, 26, (232.0 * a) as u8);
                    let border = Color32::from_rgba_unmultiplied(255, 255, 255, (36.0 * a) as u8);
                    ui.painter().rect_filled(dock_rect, CornerRadius::same(18), bg);
                    ui.painter().rect_stroke(dock_rect, CornerRadius::same(18), Stroke::new(1.0_f32, border), StrokeKind::Inside);

                    let dock_ui_rect = dock_rect.shrink2(Vec2::new(9.0, 3.0));
                    let mut clicked_pause = false;
                    let mut clicked_xray = false;
                    let mut clicked_shot = false;
                    let mut clicked_clip = false;
                    let mut clicked_fs = false;
                    let mut clicked_studio = false;

                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(dock_ui_rect), |ui| {
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;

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
                            ui.add_space(2.0);
                            ui.separator();
                            ui.add_space(2.0);

                            let icon_btn = |ui: &mut egui::Ui, tex: &TextureHandle, tip: &str, tint: Color32, bg_fill: Color32| -> bool {
                                let (rect, resp) = ui.allocate_exact_size(Vec2::new(29.0, 28.0), Sense::click());
                                let hovered = resp.hovered();
                                let fill = if bg_fill != Color32::TRANSPARENT {
                                    bg_fill
                                } else if hovered {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, (28.0 * a) as u8)
                                } else {
                                    Color32::TRANSPARENT
                                };
                                if fill != Color32::TRANSPARENT {
                                    ui.painter().rect_filled(rect, CornerRadius::same(14), fill);
                                }
                                let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(16.5));
                                let final_tint = if hovered && bg_fill == Color32::TRANSPARENT {
                                    Color32::from_rgba_unmultiplied(255, 255, 255, (255.0 * a) as u8)
                                } else {
                                    tint
                                };
                                ui.painter().image(
                                    tex.id(),
                                    icon_rect,
                                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                    final_tint,
                                );
                                resp.on_hover_text(tip).clicked()
                            };

                            let idle_tint = Color32::from_rgba_unmultiplied(203, 213, 225, (255.0 * a) as u8);
                            let cyan_tint = Color32::from_rgba_unmultiplied(34, 211, 238, (255.0 * a) as u8);
                            let cyan_bg = Color32::from_rgba_unmultiplied(34, 211, 238, (46.0 * a) as u8);
                            let amber_tint = Color32::from_rgba_unmultiplied(251, 191, 36, (255.0 * a) as u8);
                            let amber_bg = Color32::from_rgba_unmultiplied(251, 191, 36, (50.0 * a) as u8);
                            let green_tint = Color32::from_rgba_unmultiplied(52, 211, 153, (255.0 * a) as u8);
                            let green_bg = Color32::from_rgba_unmultiplied(52, 211, 153, (46.0 * a) as u8);

                            if icon_btn(
                                ui,
                                if paused { &self.icons.play } else { &self.icons.pause },
                                if paused { "Resume AI Agent (Alt+P)" } else { "Pause AI Agent (Alt+P)" },
                                if paused { amber_tint } else { idle_tint },
                                if paused { amber_bg } else { Color32::TRANSPARENT },
                            ) {
                                clicked_pause = true;
                            }
                            if icon_btn(
                                ui,
                                &self.icons.xray,
                                "UI X-Ray & Compose testTag Inspector (Alt+X)",
                                if self.xray_on { cyan_tint } else { idle_tint },
                                if self.xray_on { cyan_bg } else { Color32::TRANSPARENT },
                            ) {
                                clicked_xray = true;
                            }
                            if icon_btn(
                                ui,
                                if copied_now { &self.icons.check } else { &self.icons.camera },
                                "Copy Screenshot (Ctrl+S -> Ctrl+V)",
                                if copied_now { green_tint } else { idle_tint },
                                if copied_now { green_bg } else { Color32::TRANSPARENT },
                            ) {
                                clicked_shot = true;
                            }
                            if icon_btn(
                                ui,
                                &self.icons.movie,
                                "Save last 30s H.264 clip from RAM",
                                idle_tint,
                                Color32::TRANSPARENT,
                            ) {
                                clicked_clip = true;
                            }
                            if icon_btn(
                                ui,
                                if self.fullscreen { &self.icons.fullscreen_exit } else { &self.icons.fullscreen },
                                "Fullscreen (F11)",
                                if self.fullscreen { cyan_tint } else { idle_tint },
                                if self.fullscreen { cyan_bg } else { Color32::TRANSPARENT },
                            ) {
                                clicked_fs = true;
                            }
                            if icon_btn(
                                ui,
                                &self.icons.studio,
                                "AI Studio Panel (Tab)",
                                if self.drawer_open { cyan_tint } else { idle_tint },
                                if self.drawer_open { cyan_bg } else { Color32::TRANSPARENT },
                            ) {
                                clicked_studio = true;
                            }
                        });
                    });

                    if clicked_pause {
                        if paused {
                            self.rt.resume();
                            self.show_toast("AI Agent resumed");
                        } else {
                            self.rt.pause("manual");
                            self.show_toast("AI Agent paused");
                        }
                    }
                    if clicked_xray {
                        self.xray_on = !self.xray_on;
                        if self.xray_on {
                            self.trigger_refresh_ui(ctx);
                        }
                    }
                    if clicked_shot {
                        self.copy_screenshot_to_clipboard();
                    }
                    if clicked_clip {
                        self.save_clip_30s();
                    }
                    if clicked_fs {
                        self.toggle_fullscreen(ctx);
                    }
                    if clicked_studio {
                        self.toggle_drawer(ctx);
                    }
                }

                // Phase 1: Blue YouTube-style Drag-and-Drop Overlay while hovering a file over the phone!
                if !hovered_files.is_empty() {
                    let rad_u8 = screen_radius.round().clamp(0.0, 36.0) as u8;
                    let p = ui.painter();
                    // Translucent deep-blue scrim over phone screen
                    p.rect_filled(
                        vid_rect,
                        CornerRadius::same(rad_u8),
                        Color32::from_rgba_unmultiplied(11, 22, 42, 218),
                    );
                    // Inner blue drop-zone card
                    let drop_box = vid_rect.shrink2(Vec2::new(18.0, 28.0));
                    let blue_accent = Color32::from_rgb(76, 154, 240);
                    p.rect_filled(
                        drop_box,
                        CornerRadius::same(14),
                        Color32::from_rgba_unmultiplied(37, 99, 235, 34),
                    );
                    p.rect_stroke(
                        drop_box,
                        CornerRadius::same(14),
                        Stroke::new(1.8_f32, blue_accent),
                        StrokeKind::Inside,
                    );

                    // Vector upload-arrow icon inside soft blue circle
                    let c = Pos2::new(drop_box.center().x, drop_box.center().y - 34.0);
                    p.circle_filled(c, 26.0, Color32::from_rgba_unmultiplied(59, 130, 246, 48));
                    p.circle_stroke(c, 26.0, Stroke::new(1.4_f32, blue_accent));
                    // Arrow shaft & head
                    p.line_segment(
                        [Pos2::new(c.x, c.y + 8.0), Pos2::new(c.x, c.y - 10.0)],
                        Stroke::new(2.2_f32, Color32::from_rgb(219, 234, 254)),
                    );
                    p.line_segment(
                        [Pos2::new(c.x, c.y - 10.0), Pos2::new(c.x - 7.0, c.y - 3.0)],
                        Stroke::new(2.2_f32, Color32::from_rgb(219, 234, 254)),
                    );
                    p.line_segment(
                        [Pos2::new(c.x, c.y - 10.0), Pos2::new(c.x + 7.0, c.y - 3.0)],
                        Stroke::new(2.2_f32, Color32::from_rgb(219, 234, 254)),
                    );
                    // Tray base
                    p.line_segment(
                        [Pos2::new(c.x - 10.0, c.y + 11.5), Pos2::new(c.x + 10.0, c.y + 11.5)],
                        Stroke::new(2.0_f32, blue_accent),
                    );

                    p.text(
                        Pos2::new(drop_box.center().x, c.y + 44.0),
                        Align2::CENTER_CENTER,
                        "Drop to send to phone",
                        FontId::proportional(15.0),
                        Color32::from_rgb(239, 246, 255),
                    );
                    p.text(
                        Pos2::new(drop_box.center().x, c.y + 66.0),
                        Align2::CENTER_CENTER,
                        "Saves directly to Gallery (/DCIM/droidagent)",
                        FontId::proportional(11.0),
                        Color32::from_rgb(147, 197, 253),
                    );

                    let preview_lbl = if hovered_files.len() == 1 {
                        hovered_files[0].clone()
                    } else {
                        format!("{} files selected", hovered_files.len())
                    };
                    let trimmed: String = preview_lbl.chars().take(30).collect();
                    let g = p.layout_no_wrap(
                        trimmed,
                        FontId::monospace(10.5),
                        Color32::from_rgb(191, 219, 254),
                    );
                    let chip = Rect::from_center_size(
                        Pos2::new(drop_box.center().x, c.y + 96.0),
                        g.size() + Vec2::new(18.0, 10.0),
                    );
                    p.rect_filled(chip, CornerRadius::same(6), Color32::from_rgba_unmultiplied(15, 23, 42, 210));
                    p.rect_stroke(chip, CornerRadius::same(6), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(96, 165, 250, 120)), StrokeKind::Inside);
                    p.galley(chip.center() - g.size() * 0.5, g, Color32::WHITE);
                }

                // Phase 2: Live Upload Progress & Completion Toast Card (YouTube-style progress bar!)
                let upload_now = self.upload_state.lock().unwrap().clone();
                let mut showing_upload = false;
                if let Some(st) = upload_now {
                    let expired = st
                        .finished_at
                        .map(|t| Instant::now() >= t)
                        .unwrap_or(false);
                    if expired {
                        *self.upload_state.lock().unwrap() = None;
                    } else {
                        showing_upload = true;
                        ctx.request_repaint_after(Duration::from_millis(80));
                        let card_w = (vid_rect.width() - 24.0).clamp(210.0, 300.0);
                        let card_h = 56.0_f32;
                        let card_r = Rect::from_center_size(
                            Pos2::new(vid_rect.center().x, vid_rect.bottom() - 44.0),
                            Vec2::new(card_w, card_h),
                        );
                        let accent = if st.error {
                            ACCENT_ROSE
                        } else if st.done {
                            ACCENT_EMERALD
                        } else {
                            Color32::from_rgb(76, 154, 240)
                        };
                        let p = ui.painter();
                        p.rect_filled(
                            card_r,
                            CornerRadius::same(10),
                            Color32::from_rgba_unmultiplied(16, 18, 22, 246),
                        );
                        p.rect_stroke(
                            card_r,
                            CornerRadius::same(10),
                            Stroke::new(1.0_f32, accent),
                            StrokeKind::Inside,
                        );

                        // Top row: filename + size on left, percentage / Done on right
                        let short_name: String = if st.file_name.chars().count() > 22 {
                            format!("{}...", st.file_name.chars().take(19).collect::<String>())
                        } else {
                            st.file_name.clone()
                        };
                        let title_txt = if st.total_mb >= 0.05 {
                            format!("{short_name} · {:.1} MB", st.total_mb)
                        } else {
                            short_name
                        };
                        let pct_txt = if st.error {
                            "ERR".to_string()
                        } else if st.done {
                            "100%".to_string()
                        } else {
                            format!("{:.0}%", (st.progress * 100.0).clamp(0.0, 99.0))
                        };
                        p.text(
                            Pos2::new(card_r.left() + 11.0, card_r.top() + 10.0),
                            Align2::LEFT_TOP,
                            title_txt,
                            FontId::proportional(11.0),
                            TXT_PRIMARY,
                        );
                        p.text(
                            Pos2::new(card_r.right() - 11.0, card_r.top() + 10.0),
                            Align2::RIGHT_TOP,
                            pct_txt,
                            FontId::monospace(10.5),
                            accent,
                        );

                        // Progress bar track + fill
                        let bar_r = Rect::from_min_max(
                            Pos2::new(card_r.left() + 11.0, card_r.top() + 29.0),
                            Pos2::new(card_r.right() - 11.0, card_r.top() + 34.0),
                        );
                        p.rect_filled(bar_r, CornerRadius::same(3), BORDER_SUBTLE);
                        let fill_w = (bar_r.width() * st.progress.clamp(0.03, 1.0)).max(6.0);
                        let fill_r = Rect::from_min_size(bar_r.min, Vec2::new(fill_w, bar_r.height()));
                        p.rect_filled(fill_r, CornerRadius::same(3), accent);

                        // Stage status line
                        p.text(
                            Pos2::new(card_r.left() + 11.0, card_r.bottom() - 8.0),
                            Align2::LEFT_BOTTOM,
                            &st.stage,
                            FontId::monospace(9.5),
                            if st.error { ACCENT_ROSE } else if st.done { ACCENT_EMERALD } else { TXT_MUTED },
                        );
                    }
                }

                // Bottom Toast Pill (suppressed while upload progress card is shown so they never overlap)
                let toast_now = self.toast_msg.lock().unwrap().clone();
                if let Some((msg, until)) = toast_now {
                    if Instant::now() < until && !showing_upload {
                        ctx.request_repaint_after(Duration::from_millis(120));
                        let galley = ui.painter().layout_no_wrap(
                            msg,
                            FontId::proportional(12.0),
                            Color32::from_rgb(238, 242, 247),
                        );
                        let sz = galley.size() + Vec2::new(24.0, 14.0);
                        let tr = Rect::from_center_size(
                            Pos2::new(avail.center().x, avail.bottom() - 28.0),
                            sz,
                        );
                        ui.painter().rect_filled(
                            tr,
                            CornerRadius::same(16),
                            Color32::from_rgba_unmultiplied(14, 18, 26, 242),
                        );
                        ui.painter().rect_stroke(
                            tr,
                            CornerRadius::same(16),
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(52, 211, 153, 150)),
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

        self.handle_frameless_resize(ctx);
    }
}

// ── Reusable Pro Studio Custom UI Primitives (Zero clunky default egui boxes!) ──

fn card_frame(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn draw_badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(9.5).color(fg).monospace());
        });
}

fn sleek_pill_btn(
    ui: &mut egui::Ui,
    text: &str,
    w: f32,
    h: f32,
    bg: Color32,
    stroke: Color32,
    fg: Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let hovered = resp.hovered();
    let fill = if hovered {
        if bg == Color32::TRANSPARENT {
            BG_SURFACE
        } else {
            Color32::from_rgb(
                bg.r().saturating_add(12),
                bg.g().saturating_add(12),
                bg.b().saturating_add(14),
            )
        }
    } else {
        bg
    };
    let border = if hovered && stroke != Color32::TRANSPARENT {
        BORDER_TOOLBAR
    } else {
        stroke
    };
    ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
    if border != Color32::TRANSPARENT {
        ui.painter()
            .rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.0_f32, border), StrokeKind::Inside);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(11.0),
        if hovered { TXT_PRIMARY } else { fg },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn metric_tile(
    ui: &mut egui::Ui,
    width: f32,
    label: &str,
    value: &str,
    sub: &str,
    val_col: Color32,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 58.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), BG_CARD);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0_f32, BORDER_SUBTLE), StrokeKind::Inside);
    p.text(
        Pos2::new(rect.left() + 8.0, rect.top() + 7.0),
        Align2::LEFT_TOP,
        label,
        FontId::monospace(9.0),
        TXT_DIM,
    );
    p.text(
        Pos2::new(rect.left() + 8.0, rect.top() + 21.0),
        Align2::LEFT_TOP,
        value,
        FontId::monospace(15.0),
        val_col,
    );
    p.text(
        Pos2::new(rect.left() + 8.0, rect.bottom() - 7.0),
        Align2::LEFT_BOTTOM,
        sub,
        FontId::monospace(9.0),
        TXT_DIM,
    );
}

fn render_issue_row(ui: &mut egui::Ui, issue: &UxIssue, pinned: Option<&UxIssue>) -> bool {
    let is_pinned = pinned
        .map(|p| p.code == issue.code && p.bounds == issue.bounds)
        .unwrap_or(false);
    let col = match issue.severity.as_str() {
        "error" => ACCENT_ROSE,
        "warn" => ACCENT_AMBER,
        _ => TXT_MUTED,
    };
    let bg = if is_pinned { BG_SURFACE } else { BG_INPUT };
    let border = if is_pinned { col } else { BORDER_SUBTLE };
    let mut clicked = false;
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin {
            left: 10,
            right: 8,
            top: 5,
            bottom: 5,
        })
        .show(ui, |ui| {
            let full = ui.available_width();
            ui.set_width(full);
            let resp = ui
                .vertical(|ui| {
                    ui.horizontal(|ui| {
                        let tag = match issue.severity.as_str() {
                            "error" => "ERR",
                            "warn" => "WRN",
                            _ => "INF",
                        };
                        ui.label(
                            egui::RichText::new(tag)
                                .size(9.0)
                                .color(col)
                                .monospace()
                                .strong(),
                        );
                        ui.label(
                            egui::RichText::new(&issue.title)
                                .size(10.8)
                                .color(TXT_PRIMARY),
                        );
                    });
                    ui.label(
                        egui::RichText::new(&issue.detail)
                            .size(9.8)
                            .color(TXT_MUTED)
                            .monospace(),
                    );
                })
                .response
                .interact(Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let bar = Rect::from_min_max(
                Pos2::new(resp.rect.left() - 10.0, resp.rect.top() - 4.0),
                Pos2::new(resp.rect.left() - 8.0, resp.rect.bottom() + 4.0),
            );
            ui.painter().rect_filled(bar, CornerRadius::ZERO, col);
            if resp.clicked() {
                clicked = true;
            }
        });
    ui.add_space(3.0);
    clicked
}
