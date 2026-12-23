#[cfg(windows)]
use crate::decoder::d3d11_share::GpuSharedFrame;
use crate::decoder::{create_best_decoder, DecodedFrame, PixelLayout};
use anyhow::{anyhow, Result};
use bytes::{BufMut, Bytes, BytesMut};
use jpeg_encoder::{ColorType, Encoder};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, watch};

pub const PKT_SESSION: u8 = 0x01;
pub const PKT_FRAME: u8 = 0x02;
pub const FLAG_CONFIG: u8 = 1;
pub const FLAG_KEYFRAME: u8 = 2;

const RING_MAX_SECONDS: u64 = 30;
const RING_MAX_BYTES: usize = 8 * 1024 * 1024;
const DIFF_SIZE: usize = 64;

#[derive(Debug, Clone, Serialize)]
pub struct VideoMeta {
    pub enc_width: u32,
    pub enc_height: u32,
    pub device_width: u32,
    pub device_height: u32,
    pub frame_id: u64,
    pub changed_ratio: f32,
    pub fps: f32,
    pub bitrate_kbps: u32,
    pub decoder_name: String,
}

#[derive(Clone)]
struct RingPacket {
    ts: Instant,
    is_key: bool,
    data: Bytes,
}

struct LatestDecoded {
    frame: DecodedFrame,
    frame_id: u64,
    changed_ratio: f32,
    last_change_at: Instant,
}

struct StreamCache {
    session_packet: Option<Bytes>,
    sps_pps_packet: Option<Bytes>,
    sps_pps_raw: Vec<u8>,
    latest_gop: Vec<Bytes>,
    ring: VecDeque<RingPacket>,
    ring_bytes: usize,
    meta: VideoMeta,
}

type NotifyCb = Box<dyn Fn() + Send + Sync>;

pub struct VideoHub {
    cache: Arc<Mutex<StreamCache>>,
    decoded: Arc<Mutex<Option<LatestDecoded>>>,
    #[cfg(windows)]
    gpu_share: Arc<Mutex<Option<Arc<Mutex<GpuSharedFrame>>>>>,
    repaint_cb: Arc<Mutex<Option<NotifyCb>>>,
    keyframe_cb: Arc<Mutex<Option<NotifyCb>>>,
    diff_enabled: Arc<AtomicBool>,
    stream_alive: Arc<AtomicBool>,
    ws_tx: broadcast::Sender<Bytes>,
    frame_notify: watch::Sender<u64>,
}

impl VideoHub {
    pub fn start(video_port: u16, init_w: u32, init_h: u32) -> Arc<Self> {
        let (ws_tx, _) = broadcast::channel::<Bytes>(256);
        let (frame_notify, _) = watch::channel::<u64>(0);

        let cache = Arc::new(Mutex::new(StreamCache {
            session_packet: None,
            sps_pps_packet: None,
            sps_pps_raw: Vec::new(),
            latest_gop: Vec::new(),
            ring: VecDeque::new(),
            ring_bytes: 0,
            meta: VideoMeta {
                enc_width: init_w,
                enc_height: init_h,
                device_width: init_w,
                device_height: init_h,
                frame_id: 0,
                changed_ratio: 1.0,
                fps: 0.0,
                bitrate_kbps: 0,
                decoder_name: "initializing".into(),
            },
        }));
        let decoded: Arc<Mutex<Option<LatestDecoded>>> = Arc::new(Mutex::new(None));
        #[cfg(windows)]
        let gpu_share: Arc<Mutex<Option<Arc<Mutex<GpuSharedFrame>>>>> = Arc::new(Mutex::new(None));
        let repaint_cb: Arc<Mutex<Option<NotifyCb>>> = Arc::new(Mutex::new(None));
        let keyframe_cb: Arc<Mutex<Option<NotifyCb>>> = Arc::new(Mutex::new(None));
        let diff_enabled = Arc::new(AtomicBool::new(false));
        let stream_alive = Arc::new(AtomicBool::new(true));
        let queued_nals = Arc::new(AtomicUsize::new(0));

        // Dedicated Hardware/Fallback H.264 decode thread (zero backlog drift!)
        let (dec_tx, dec_rx) = std::sync::mpsc::channel::<(u8, Bytes)>();
        {
            let decoded_ref = decoded.clone();
            #[cfg(windows)]
            let gpu_share_ref = gpu_share.clone();
            let cache_ref = cache.clone();
            let repaint_ref = repaint_cb.clone();
            let keyframe_ref = keyframe_cb.clone();
            let diff_flag = diff_enabled.clone();
            let q_depth = queued_nals.clone();
            let notify = frame_notify.clone();
            std::thread::spawn(move || {
                let mut decoder = match create_best_decoder(init_w, init_h) {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("H.264 decoder init failed: {e:?}");
                        return;
                    }
                };
                #[cfg(windows)]
                {
                    *gpu_share_ref.lock().unwrap() = decoder.gpu_share();
                }
                {
                    let mut c = cache_ref.lock().unwrap();
                    c.meta.decoder_name = decoder.name().to_string();
                }

                let mut prev_luma: Option<Vec<u8>> = None;
                let mut frame_id: u64 = 0;
                let mut skipping_to_key = false;
                let mut last_kf_req = Instant::now() - Duration::from_secs(5);
                let mut work_frame = DecodedFrame::default();

                while let Ok((flags, nal)) = dec_rx.recv() {
                    let rem = q_depth.fetch_sub(1, Ordering::Relaxed).saturating_sub(1);

                    if (flags & FLAG_CONFIG) == 0 {
                        if rem > 10 && !skipping_to_key {
                            skipping_to_key = true;
                            if last_kf_req.elapsed() > Duration::from_millis(500) {
                                last_kf_req = Instant::now();
                                if let Some(ref cb) = *keyframe_ref.lock().unwrap() {
                                    cb();
                                }
                            }
                        }
                        if skipping_to_key {
                            if (flags & FLAG_KEYFRAME) != 0 {
                                skipping_to_key = false;
                            } else {
                                continue;
                            }
                        }
                    }

                    if let Ok(true) = decoder.decode(flags, &nal, &mut work_frame) {
                        if work_frame.width == 0 || work_frame.height == 0 {
                            continue;
                        }
                        let ratio = if diff_flag.load(Ordering::Relaxed) {
                            compute_luma_diff(
                                &work_frame,
                                #[cfg(windows)]
                                decoder.gpu_share().as_ref(),
                                &mut prev_luma,
                            )
                        } else {
                            0.0
                        };

                        frame_id += 1;
                        let now = Instant::now();
                        // Zero-copy swap between decode buffer and shared latest buffer!
                        {
                            let mut d = decoded_ref.lock().unwrap();
                            let last_change = if ratio >= 0.008 {
                                now
                            } else {
                                d.as_ref().map(|x| x.last_change_at).unwrap_or(now)
                            };
                            if let Some(ref mut prev) = *d {
                                std::mem::swap(&mut prev.frame, &mut work_frame);
                                prev.frame_id = frame_id;
                                prev.changed_ratio = ratio;
                                prev.last_change_at = last_change;
                            } else {
                                let mut fresh = DecodedFrame::default();
                                std::mem::swap(&mut fresh, &mut work_frame);
                                *d = Some(LatestDecoded {
                                    frame: fresh,
                                    frame_id,
                                    changed_ratio: ratio,
                                    last_change_at: last_change,
                                });
                            }
                        }
                        {
                            let mut c = cache_ref.lock().unwrap();
                            c.meta.frame_id = frame_id;
                            c.meta.changed_ratio = ratio;
                        }
                        let _ = notify.send(frame_id);
                        if let Some(ref cb) = *repaint_ref.lock().unwrap() {
                            cb();
                        }
                    }
                }
            });
        }

        let hub = Arc::new(Self {
            cache: cache.clone(),
            decoded,
            #[cfg(windows)]
            gpu_share,
            repaint_cb,
            keyframe_cb,
            diff_enabled,
            stream_alive: stream_alive.clone(),
            ws_tx: ws_tx.clone(),
            frame_notify,
        });

        let q_depth_tx = queued_nals;
        let alive_flag = stream_alive;
        tokio::spawn(async move {
            let tcp = loop {
                match TcpStream::connect(("127.0.0.1", video_port)).await {
                    Ok(s) => {
                        let _ = s.set_nodelay(true);
                        break s;
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(30)).await,
                }
            };
            let mut stream = BufReader::with_capacity(256 * 1024, tcp);

            let mut stat_start = Instant::now();
            let mut stat_frames: u32 = 0;
            let mut stat_bytes: usize = 0;

            loop {
                let ptype = match stream.read_u8().await {
                    Ok(v) => v,
                    Err(_) => break,
                };

                if ptype == PKT_SESSION {
                    let mut hdr = [0u8; 16];
                    if stream.read_exact(&mut hdr).await.is_err() {
                        break;
                    }
                    let enc_w = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
                    let enc_h = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                    let dev_w = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
                    let dev_h = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);

                    let mut pkt = BytesMut::with_capacity(17);
                    pkt.put_u8(PKT_SESSION);
                    pkt.put_slice(&hdr);
                    let frozen = pkt.freeze();

                    {
                        let mut c = cache.lock().unwrap();
                        c.meta.enc_width = enc_w;
                        c.meta.enc_height = enc_h;
                        c.meta.device_width = dev_w;
                        c.meta.device_height = dev_h;
                        c.session_packet = Some(frozen.clone());
                        c.sps_pps_packet = None;
                        c.latest_gop.clear();
                    }
                    if ws_tx.receiver_count() > 0 {
                        let _ = ws_tx.send(frozen);
                    }
                } else if ptype == PKT_FRAME {
                    let mut fhdr = [0u8; 13];
                    if stream.read_exact(&mut fhdr).await.is_err() {
                        break;
                    }
                    let flags = fhdr[0];
                    let len = u32::from_be_bytes([fhdr[9], fhdr[10], fhdr[11], fhdr[12]]) as usize;
                    if len > 16 * 1024 * 1024 {
                        break;
                    }
                    let mut payload = vec![0u8; len];
                    if stream.read_exact(&mut payload).await.is_err() {
                        break;
                    }

                    let has_ws = ws_tx.receiver_count() > 0;
                    let ws_bytes = if has_ws || (flags & FLAG_CONFIG) != 0 {
                        let mut ws_pkt = BytesMut::with_capacity(14 + len);
                        ws_pkt.put_u8(PKT_FRAME);
                        ws_pkt.put_slice(&fhdr);
                        ws_pkt.put_slice(&payload);
                        Some(ws_pkt.freeze())
                    } else {
                        None
                    };
                    let raw_bytes = Bytes::from(payload);

                    q_depth_tx.fetch_add(1, Ordering::Relaxed);
                    let _ = dec_tx.send((flags, raw_bytes.clone()));

                    if has_ws {
                        if let Some(ref wb) = ws_bytes {
                            let _ = ws_tx.send(wb.clone());
                        }
                    }

                    stat_frames += 1;
                    stat_bytes += len;
                    let now = Instant::now();
                    let mut c = cache.lock().unwrap();
                    if (flags & FLAG_CONFIG) != 0 {
                        c.sps_pps_packet = ws_bytes;
                        c.sps_pps_raw = raw_bytes.to_vec();
                    } else {
                        if has_ws {
                            if (flags & FLAG_KEYFRAME) != 0 {
                                c.latest_gop.clear();
                            }
                            if let Some(wb) = ws_bytes {
                                if c.latest_gop.len() < 120 {
                                    c.latest_gop.push(wb);
                                }
                            }
                        } else if !c.latest_gop.is_empty() {
                            c.latest_gop.clear();
                        }

                        c.ring_bytes += raw_bytes.len();
                        c.ring.push_back(RingPacket {
                            ts: now,
                            is_key: (flags & FLAG_KEYFRAME) != 0,
                            data: raw_bytes,
                        });
                        let cutoff = now - Duration::from_secs(RING_MAX_SECONDS);
                        while c.ring_bytes > RING_MAX_BYTES
                            || c.ring.front().map(|p| p.ts < cutoff).unwrap_or(false)
                        {
                            if let Some(old) = c.ring.pop_front() {
                                c.ring_bytes = c.ring_bytes.saturating_sub(old.data.len());
                            } else {
                                break;
                            }
                        }
                    }

                    let dt = now.duration_since(stat_start).as_secs_f32();
                    if dt >= 0.5 {
                        c.meta.fps = (stat_frames as f32 / dt * 10.0).round() / 10.0;
                        c.meta.bitrate_kbps = ((stat_bytes as f32 * 8.0) / dt / 1000.0) as u32;
                        stat_start = now;
                        stat_frames = 0;
                        stat_bytes = 0;
                    }
                }
            }
            alive_flag.store(false, Ordering::Relaxed);
        });

        hub
    }

    pub fn is_stream_alive(&self) -> bool {
        self.stream_alive.load(Ordering::Relaxed)
    }

    #[cfg(windows)]
    pub fn gpu_share(&self) -> Option<Arc<Mutex<GpuSharedFrame>>> {
        self.gpu_share.lock().unwrap().clone()
    }

    pub fn set_repaint_callback(&self, cb: NotifyCb) {
        *self.repaint_cb.lock().unwrap() = Some(cb);
    }

    pub fn set_keyframe_callback(&self, cb: NotifyCb) {
        *self.keyframe_cb.lock().unwrap() = Some(cb);
    }

    /// Zero-copy read access to the latest NV12 or I420 planes for direct GPU shader upload.
    pub fn with_latest_yuv<F>(&self, last_fid: u64, f: F)
    where
        F: FnOnce(u64, PixelLayout, usize, usize, usize, usize, usize, &[u8], &[u8], &[u8]),
    {
        let guard = self.decoded.lock().unwrap();
        if let Some(ref d) = *guard {
            if d.frame_id != last_fid && d.frame.width > 0 && d.frame.height > 0 {
                if let Some(layout) = d.frame.layout {
                    f(
                        d.frame_id,
                        layout,
                        d.frame.width,
                        d.frame.height,
                        d.frame.y_stride,
                        d.frame.u_stride,
                        d.frame.v_stride,
                        &d.frame.y,
                        &d.frame.u,
                        &d.frame.v,
                    );
                }
            }
        }
    }

    pub fn subscribe(&self) -> (Vec<Bytes>, broadcast::Receiver<Bytes>) {
        let rx = self.ws_tx.subscribe();
        let c = self.cache.lock().unwrap();
        let mut init = Vec::new();
        if let Some(ref s) = c.session_packet {
            init.push(s.clone());
        }
        if let Some(ref cfg) = c.sps_pps_packet {
            init.push(cfg.clone());
        }
        for p in &c.latest_gop {
            init.push(p.clone());
        }
        (init, rx)
    }

    pub fn meta(&self) -> VideoMeta {
        self.cache.lock().unwrap().meta.clone()
    }

    pub async fn wait_first_frame(&self, timeout: Duration) -> bool {
        let mut rx = self.frame_notify.subscribe();
        if *rx.borrow() > 0 {
            return true;
        }
        tokio::time::timeout(timeout, rx.changed()).await.is_ok()
    }

    pub async fn wait_stable(&self, quiet_ms: u64, timeout_ms: u64) -> (bool, u64) {
        self.diff_enabled.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let quiet = Duration::from_millis(quiet_ms);
        let mut result = (false, 0);
        while Instant::now() < deadline {
            if let Some(ref d) = *self.decoded.lock().unwrap() {
                if d.last_change_at.elapsed() >= quiet {
                    result = (true, d.frame_id);
                    break;
                }
                result.1 = d.frame_id;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.diff_enabled.store(false, Ordering::Relaxed);
        result
    }

    /// On-demand RGBA8 snapshot supporting Zero-Copy VRAM (2-3ms!), NV12, and I420 for Ctrl+S!
    pub fn grab_rgba_snapshot(&self) -> Option<(usize, usize, Vec<u8>)> {
        #[cfg(windows)]
        if let Some(share_arc) = self.gpu_share() {
            let mut share = share_arc.lock().unwrap();
            if share.frame_id > 0 {
                if let Some(res) = share.readback_rgba() {
                    return Some(res);
                }
            }
        }

        let guard = self.decoded.lock().unwrap();
        let d = guard.as_ref()?;
        let layout = d.frame.layout?;
        let w = d.frame.width;
        let h = d.frame.height;
        let mut dst = vec![255u8; w * h * 4];
        let ys = d.frame.y_stride;
        let us = d.frame.u_stride;
        let vs = d.frame.v_stride;

        for row in 0..h {
            let y_row = &d.frame.y[row * ys..row * ys + w];
            let uv_row = row >> 1;
            let out_row = &mut dst[row * w * 4..(row + 1) * w * 4];
            match layout {
                PixelLayout::Nv12 => {
                    let uv_line = &d.frame.u[uv_row * us..uv_row * us + w];
                    for col in 0..w {
                        let c = (y_row[col] as i32 - 16).max(0) * 298;
                        let uv_i = col & !1;
                        let cb = uv_line[uv_i] as i32 - 128;
                        let cr = uv_line[uv_i + 1] as i32 - 128;
                        let p = col * 4;
                        out_row[p] = ((c + 409 * cr + 128) >> 8).clamp(0, 255) as u8;
                        out_row[p + 1] = ((c - 100 * cb - 208 * cr + 128) >> 8).clamp(0, 255) as u8;
                        out_row[p + 2] = ((c + 516 * cb + 128) >> 8).clamp(0, 255) as u8;
                    }
                }
                PixelLayout::I420 => {
                    let u_row = &d.frame.u[uv_row * us..uv_row * us + ((w + 1) >> 1)];
                    let v_row = &d.frame.v[uv_row * vs..uv_row * vs + ((w + 1) >> 1)];
                    for col in 0..w {
                        let c = (y_row[col] as i32 - 16).max(0) * 298;
                        let cb = u_row[col >> 1] as i32 - 128;
                        let cr = v_row[col >> 1] as i32 - 128;
                        let p = col * 4;
                        out_row[p] = ((c + 409 * cr + 128) >> 8).clamp(0, 255) as u8;
                        out_row[p + 1] = ((c - 100 * cb - 208 * cr + 128) >> 8).clamp(0, 255) as u8;
                        out_row[p + 2] = ((c + 516 * cb + 128) >> 8).clamp(0, 255) as u8;
                    }
                }
                PixelLayout::GpuShared => return None,
            }
        }
        Some((w, h, dst))
    }

    /// Encode latest frame directly to JPEG in RAM (~8-12ms, zero device round-trip!).
    pub fn grab_jpeg(&self, quality: u8, max_size: u32) -> Result<(Vec<u8>, VideoMeta)> {
        // Fast on-demand VRAM readback path on Windows
        #[cfg(windows)]
        if let Some(share_arc) = self.gpu_share() {
            let maybe_rgba = {
                let mut share = share_arc.lock().unwrap();
                if share.frame_id > 0 {
                    share.readback_rgba()
                } else {
                    None
                }
            };
            if let Some((w, h, rgba)) = maybe_rgba {
                let (out_w, out_h) = compute_scaled_size(w, h, max_size);
                let mut rgb = vec![0u8; out_w * out_h * 3];
                for dy in 0..out_h {
                    let sy = dy * h / out_h;
                    let src_row = sy * w * 4;
                    let dst_row = dy * out_w * 3;
                    for dx in 0..out_w {
                        let sx = dx * w / out_w;
                        let s = src_row + sx * 4;
                        let d = dst_row + dx * 3;
                        rgb[d] = rgba[s];
                        rgb[d + 1] = rgba[s + 1];
                        rgb[d + 2] = rgba[s + 2];
                    }
                }
                let mut jpeg = Vec::with_capacity(65536);
                let encoder = Encoder::new(&mut jpeg, quality.clamp(15, 95));
                encoder
                    .encode(&rgb, out_w as u16, out_h as u16, ColorType::Rgb)
                    .map_err(|e| anyhow!("JPEG encode failed: {e}"))?;
                return Ok((jpeg, self.meta()));
            }
        }

        let (layout, w, h, ys, us, vs, y_buf, u_buf, v_buf, fid, ratio) = {
            let guard = self.decoded.lock().unwrap();
            let d = guard
                .as_ref()
                .ok_or_else(|| anyhow!("No decoded video frame available yet"))?;
            let layout = d
                .frame
                .layout
                .ok_or_else(|| anyhow!("No pixel layout yet"))?;
            (
                layout,
                d.frame.width,
                d.frame.height,
                d.frame.y_stride,
                d.frame.u_stride,
                d.frame.v_stride,
                d.frame.y.clone(),
                d.frame.u.clone(),
                d.frame.v.clone(),
                d.frame_id,
                d.changed_ratio,
            )
        };

        let (out_w, out_h) = compute_scaled_size(w, h, max_size);
        let mut ycbcr = vec![0u8; out_w * out_h * 3];
        for dy in 0..out_h {
            let sy = dy * h / out_h;
            let y_row = sy * ys;
            let uv_row = sy >> 1;
            let dst_row = dy * out_w * 3;
            match layout {
                PixelLayout::Nv12 => {
                    let uv_base = uv_row * us;
                    for dx in 0..out_w {
                        let sx = dx * w / out_w;
                        let dst = dst_row + dx * 3;
                        let uvi = uv_base + (sx & !1);
                        ycbcr[dst] = y_buf[y_row + sx];
                        ycbcr[dst + 1] = u_buf[uvi];
                        ycbcr[dst + 2] = u_buf[uvi + 1];
                    }
                }
                PixelLayout::I420 => {
                    let u_row = uv_row * us;
                    let v_row = uv_row * vs;
                    for dx in 0..out_w {
                        let sx = dx * w / out_w;
                        let dst = dst_row + dx * 3;
                        ycbcr[dst] = y_buf[y_row + sx];
                        ycbcr[dst + 1] = u_buf[u_row + (sx >> 1)];
                        ycbcr[dst + 2] = v_buf[v_row + (sx >> 1)];
                    }
                }
                PixelLayout::GpuShared => {
                    return Err(anyhow!("GPU shared frame unavailable for CPU fallback"));
                }
            }
        }

        let mut jpeg = Vec::with_capacity(65536);
        let encoder = Encoder::new(&mut jpeg, quality.clamp(15, 95));
        encoder
            .encode(&ycbcr, out_w as u16, out_h as u16, ColorType::Ycbcr)
            .map_err(|e| anyhow!("JPEG encode failed: {e}"))?;

        let mut meta = self.meta();
        meta.frame_id = fid;
        meta.changed_ratio = ratio;
        Ok((jpeg, meta))
    }

    pub fn export_clip_h264(&self, seconds: u64) -> Result<Vec<u8>> {
        let c = self.cache.lock().unwrap();
        let cutoff = Instant::now() - Duration::from_secs(seconds.clamp(1, RING_MAX_SECONDS));
        let mut out = Vec::with_capacity(c.ring_bytes.min(8 * 1024 * 1024));
        if !c.sps_pps_raw.is_empty() {
            out.extend_from_slice(&c.sps_pps_raw);
        }
        let mut started = false;
        for pkt in &c.ring {
            if !started {
                if pkt.ts >= cutoff && pkt.is_key {
                    started = true;
                } else {
                    continue;
                }
            }
            out.extend_from_slice(&pkt.data);
        }
        if !started {
            for pkt in &c.ring {
                if !started && pkt.is_key {
                    started = true;
                }
                if started {
                    out.extend_from_slice(&pkt.data);
                }
            }
        }
        if out.is_empty() {
            return Err(anyhow!("Ring buffer is empty"));
        }
        Ok(out)
    }

    /// Encode latest frame to JPEG, optionally drawing a numbered coordinate grid (for Games/Canvas!).
    pub fn grab_jpeg_with_grid(
        &self,
        quality: u8,
        max_size: u32,
        draw_grid: bool,
    ) -> Result<(Vec<u8>, VideoMeta)> {
        if !draw_grid {
            return self.grab_jpeg(quality, max_size);
        }
        let (w, h, rgba) = self
            .grab_rgba_snapshot()
            .ok_or_else(|| anyhow!("No decoded video frame available yet"))?;
        let meta = self.meta();
        let (out_w, out_h) = compute_scaled_size(w, h, max_size);
        let mut rgb = downscale_rgba_to_rgb(&rgba, w, h, out_w, out_h);
        draw_coord_grid_rgb(
            &mut rgb,
            out_w,
            out_h,
            meta.device_width.max(w as u32),
            meta.device_height.max(h as u32),
        );
        let mut jpeg = Vec::with_capacity(65536);
        let encoder = Encoder::new(&mut jpeg, quality.clamp(15, 95));
        encoder
            .encode(&rgb, out_w as u16, out_h as u16, ColorType::Rgb)
            .map_err(|e| anyhow!("JPEG encode failed: {e}"))?;
        Ok((jpeg, meta))
    }

    /// Capture 4 live frames spaced by `interval_ms` and stitch into a 2x2 timestamped RGBA contact sheet.
    pub async fn capture_motion_storyboard_rgba(
        &self,
        interval_ms: u64,
        tile_max_dim: u32,
    ) -> Result<(usize, usize, Vec<u8>, Vec<u64>)> {
        let step = Duration::from_millis(interval_ms.clamp(120, 1200));
        let mut frames: Vec<(usize, usize, Vec<u8>, u64)> = Vec::with_capacity(4);
        let mut fids = Vec::with_capacity(4);
        let t0 = Instant::now();

        for idx in 0..4 {
            if idx > 0 {
                tokio::time::sleep(step).await;
            }
            let (w, h, rgba) = self
                .grab_rgba_snapshot()
                .ok_or_else(|| anyhow!("No decoded frame available for storyboard"))?;
            let fid = self.meta().frame_id;
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            frames.push((w, h, rgba, elapsed_ms));
            fids.push(fid);
        }

        let (fw, fh) = (frames[0].0, frames[0].1);
        let (tw, th) = compute_scaled_size(fw, fh, tile_max_dim.clamp(240, 960));
        let gap = 6usize;
        let out_w = tw * 2 + gap;
        let out_h = th * 2 + gap;
        let mut canvas = vec![0u8; out_w * out_h * 4];
        // Dark slate background for divider lines
        for px in canvas.chunks_exact_mut(4) {
            px[0] = 15;
            px[1] = 20;
            px[2] = 28;
            px[3] = 255;
        }

        for (i, (w, h, rgba, ms)) in frames.into_iter().enumerate() {
            let ox = (i % 2) * (tw + gap);
            let oy = (i / 2) * (th + gap);
            for dy in 0..th {
                let sy = dy * h / th;
                let src_row = sy * w * 4;
                let dst_row = (oy + dy) * out_w * 4 + ox * 4;
                for dx in 0..tw {
                    let sx = dx * w / tw;
                    let s = src_row + sx * 4;
                    let d = dst_row + dx * 4;
                    canvas[d] = rgba[s];
                    canvas[d + 1] = rgba[s + 1];
                    canvas[d + 2] = rgba[s + 2];
                    canvas[d + 3] = 255;
                }
            }
            let label = if i == 0 {
                "#1 0MS".to_string()
            } else {
                format!("#{} +{}MS", i + 1, ms)
            };
            draw_badge_rgba(&mut canvas, out_w, out_h, ox + 8, oy + 8, &label);
        }

        Ok((out_w, out_h, canvas, fids))
    }

    /// Capture 2x2 timestamped Motion Storyboard encoded directly as compact JPEG (~15ms stitch).
    pub async fn capture_motion_storyboard_jpeg(
        &self,
        interval_ms: u64,
        quality: u8,
        tile_max_dim: u32,
    ) -> Result<(Vec<u8>, usize, usize, Vec<u64>)> {
        let (w, h, rgba, fids) = self
            .capture_motion_storyboard_rgba(interval_ms, tile_max_dim)
            .await?;
        let mut rgb = Vec::with_capacity(w * h * 3);
        for px in rgba.chunks_exact(4) {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        }
        let mut jpeg = Vec::with_capacity(96 * 1024);
        let encoder = Encoder::new(&mut jpeg, quality.clamp(20, 95));
        encoder
            .encode(&rgb, w as u16, h as u16, ColorType::Rgb)
            .map_err(|e| anyhow!("Storyboard JPEG encode failed: {e}"))?;
        Ok((jpeg, w, h, fids))
    }
}

fn downscale_rgba_to_rgb(rgba: &[u8], w: usize, h: usize, out_w: usize, out_h: usize) -> Vec<u8> {
    let mut rgb = vec![0u8; out_w * out_h * 3];
    for dy in 0..out_h {
        let sy = dy * h / out_h;
        let src_row = sy * w * 4;
        let dst_row = dy * out_w * 3;
        for dx in 0..out_w {
            let sx = dx * w / out_w;
            let s = src_row + sx * 4;
            let d = dst_row + dx * 3;
            rgb[d] = rgba[s];
            rgb[d + 1] = rgba[s + 1];
            rgb[d + 2] = rgba[s + 2];
        }
    }
    rgb
}

fn draw_coord_grid_rgb(rgb: &mut [u8], w: usize, h: usize, dev_w: u32, dev_h: u32) {
    let cols = 4usize;
    let rows = 8usize;
    // Subtle cyan alpha-blended grid lines
    for c in 1..cols {
        let x = c * w / cols;
        for y in 0..h {
            let p = (y * w + x) * 3;
            rgb[p] = (rgb[p] as u16 * 65 / 100 + 12) as u8;
            rgb[p + 1] = (rgb[p + 1] as u16 * 65 / 100 + 74) as u8;
            rgb[p + 2] = (rgb[p + 2] as u16 * 65 / 100 + 84) as u8;
        }
    }
    for r in 1..rows {
        let y = r * h / rows;
        for x in 0..w {
            let p = (y * w + x) * 3;
            rgb[p] = (rgb[p] as u16 * 65 / 100 + 12) as u8;
            rgb[p + 1] = (rgb[p + 1] as u16 * 65 / 100 + 74) as u8;
            rgb[p + 2] = (rgb[p + 2] as u16 * 65 / 100 + 84) as u8;
        }
    }
    // Cell center labels with device pixel coordinates (e.g. "A1 135,146")
    for r in 0..rows {
        for c in 0..cols {
            let gx = c * w / cols + 4;
            let gy = r * h / rows + 4;
            let cx_dev = ((c as f32 + 0.5) * dev_w as f32 / cols as f32).round() as u32;
            let cy_dev = ((r as f32 + 0.5) * dev_h as f32 / rows as f32).round() as u32;
            let col_ch = (b'A' + c as u8) as char;
            let lbl = format!("{}{} {},{}", col_ch, r + 1, cx_dev, cy_dev);
            draw_badge_rgb(rgb, w, h, gx, gy, &lbl);
        }
    }
}

fn draw_badge_rgba(buf: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, text: &str) {
    let bw = text.len() * 6 + 8;
    let bh = 13usize;
    for dy in 0..bh {
        let y = y0 + dy;
        if y >= h {
            break;
        }
        for dx in 0..bw {
            let x = x0 + dx;
            if x >= w {
                break;
            }
            let p = (y * w + x) * 4;
            buf[p] = (buf[p] as u16 * 22 / 100 + 10) as u8;
            buf[p + 1] = (buf[p + 1] as u16 * 22 / 100 + 14) as u8;
            buf[p + 2] = (buf[p + 2] as u16 * 22 / 100 + 22) as u8;
            buf[p + 3] = 255;
        }
    }
    for (ci, ch) in text.chars().enumerate() {
        let glyph = tiny_glyph(ch);
        for (ry, row_bits) in glyph.iter().enumerate() {
            for rx in 0..5 {
                if (row_bits >> (4 - rx)) & 1 != 0 {
                    let x = x0 + 4 + ci * 6 + rx;
                    let y = y0 + 3 + ry;
                    if x < w && y < h {
                        let p = (y * w + x) * 4;
                        buf[p] = 56;
                        buf[p + 1] = 235;
                        buf[p + 2] = 245;
                        buf[p + 3] = 255;
                    }
                }
            }
        }
    }
}

fn draw_badge_rgb(buf: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, text: &str) {
    let bw = text.len() * 6 + 6;
    let bh = 11usize;
    for dy in 0..bh {
        let y = y0 + dy;
        if y >= h {
            break;
        }
        for dx in 0..bw {
            let x = x0 + dx;
            if x >= w {
                break;
            }
            let p = (y * w + x) * 3;
            buf[p] = (buf[p] as u16 * 25 / 100 + 8) as u8;
            buf[p + 1] = (buf[p + 1] as u16 * 25 / 100 + 12) as u8;
            buf[p + 2] = (buf[p + 2] as u16 * 25 / 100 + 18) as u8;
        }
    }
    for (ci, ch) in text.chars().enumerate() {
        let glyph = tiny_glyph(ch);
        for (ry, row_bits) in glyph.iter().enumerate() {
            for rx in 0..5 {
                if (row_bits >> (4 - rx)) & 1 != 0 {
                    let x = x0 + 3 + ci * 6 + rx;
                    let y = y0 + 2 + ry;
                    if x < w && y < h {
                        let p = (y * w + x) * 3;
                        buf[p] = 56;
                        buf[p + 1] = 235;
                        buf[p + 2] = 245;
                    }
                }
            }
        }
    }
}

/// Compact 5x7 pixel font for crisp storyboard timestamps & coordinate grid labels.
fn tiny_glyph(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x06, 0x04, 0x08],
        _ => [0x00; 7],
    }
}

fn compute_scaled_size(w: usize, h: usize, max_size: u32) -> (usize, usize) {
    if max_size > 0 && (w.max(h) as u32) > max_size {
        let scale = max_size as f32 / (w.max(h) as f32);
        (
            ((w as f32 * scale).round() as usize).max(2),
            ((h as f32 * scale).round() as usize).max(2),
        )
    } else {
        (w, h)
    }
}

fn compute_luma_diff(
    frame: &DecodedFrame,
    #[cfg(windows)] gpu_share: Option<&Arc<Mutex<GpuSharedFrame>>>,
    prev_luma: &mut Option<Vec<u8>>,
) -> f32 {
    let mut small = vec![0u8; DIFF_SIZE * DIFF_SIZE];
    let mut diff_px = 0usize;

    if frame.layout == Some(PixelLayout::GpuShared) {
        #[cfg(windows)]
        {
            let Some(share) = gpu_share else {
                return 0.0;
            };
            let Some((w, h, rgba)) = share.lock().unwrap().readback_rgba() else {
                return 0.0;
            };
            for dy in 0..DIFF_SIZE {
                let sy = dy * h / DIFF_SIZE;
                let row_off = sy * w * 4;
                for dx in 0..DIFF_SIZE {
                    let sx = dx * w / DIFF_SIZE;
                    let p = row_off + sx * 4;
                    let val = ((rgba[p] as u16 * 77 + rgba[p + 1] as u16 * 150 + rgba[p + 2] as u16 * 29) >> 8) as u8;
                    let idx = dy * DIFF_SIZE + dx;
                    small[idx] = val;
                    if let Some(ref prev) = prev_luma {
                        if (prev[idx] as i16 - val as i16).abs() > 12 {
                            diff_px += 1;
                        }
                    }
                }
            }
        }
        #[cfg(not(windows))]
        return 0.0;
    } else {
        let w = frame.width;
        let h = frame.height;
        let ys = frame.y_stride;
        if ys == 0 || frame.y.len() < h * ys {
            return 0.0;
        }
        for dy in 0..DIFF_SIZE {
            let sy = dy * h / DIFF_SIZE;
            let row_off = sy * ys;
            for dx in 0..DIFF_SIZE {
                let sx = dx * w / DIFF_SIZE;
                let val = frame.y[row_off + sx];
                let idx = dy * DIFF_SIZE + dx;
                small[idx] = val;
                if let Some(ref prev) = prev_luma {
                    if (prev[idx] as i16 - val as i16).abs() > 12 {
                        diff_px += 1;
                    }
                }
            }
        }
    }

    let r = if prev_luma.is_some() {
        diff_px as f32 / (DIFF_SIZE * DIFF_SIZE) as f32
    } else {
        1.0
    };
    *prev_luma = Some(small);
    r
}
