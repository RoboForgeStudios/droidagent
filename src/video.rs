use anyhow::{anyhow, Result};
use bytes::{BufMut, Bytes, BytesMut};
use jpeg_encoder::{ColorType, Encoder};
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use openh264::OpenH264API;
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
}

#[derive(Clone)]
struct RingPacket {
    ts: Instant,
    is_key: bool,
    data: Bytes,
}

struct LatestDecoded {
    width: usize,
    height: usize,
    y_stride: usize,
    u_stride: usize,
    v_stride: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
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
    repaint_cb: Arc<Mutex<Option<NotifyCb>>>,
    keyframe_cb: Arc<Mutex<Option<NotifyCb>>>,
    diff_enabled: Arc<AtomicBool>,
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
            },
        }));
        let decoded: Arc<Mutex<Option<LatestDecoded>>> = Arc::new(Mutex::new(None));
        let repaint_cb: Arc<Mutex<Option<NotifyCb>>> = Arc::new(Mutex::new(None));
        let keyframe_cb: Arc<Mutex<Option<NotifyCb>>> = Arc::new(Mutex::new(None));
        let diff_enabled = Arc::new(AtomicBool::new(false));
        let queued_nals = Arc::new(AtomicUsize::new(0));

        // Dedicated OpenH264 decode thread with ZERO backlog drift!
        let (dec_tx, dec_rx) = std::sync::mpsc::channel::<(u8, Bytes)>();
        {
            let decoded_ref = decoded.clone();
            let cache_ref = cache.clone();
            let repaint_ref = repaint_cb.clone();
            let keyframe_ref = keyframe_cb.clone();
            let diff_flag = diff_enabled.clone();
            let q_depth = queued_nals.clone();
            let notify = frame_notify.clone();
            std::thread::spawn(move || {
                let cfg = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
                let mut decoder = match Decoder::with_api_config(OpenH264API::from_source(), cfg) {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("OpenH264 decoder init failed: {e:?}");
                        return;
                    }
                };
                let mut prev_luma: Option<Vec<u8>> = None;
                let mut frame_id: u64 = 0;
                let mut skipping_to_key = false;
                let mut last_kf_req = Instant::now() - Duration::from_secs(5);

                while let Ok((flags, nal)) = dec_rx.recv() {
                    let rem = q_depth.fetch_sub(1, Ordering::Relaxed).saturating_sub(1);

                    // Prevent 30-second queue buildup completely! If software decode ever
                    // falls > 10 frames behind a 60 FPS burst, jump cleanly to the next IDR.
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

                    if let Ok(Some(yuv)) = decoder.decode(&nal) {
                        let (w, h) = yuv.dimensions();
                        if w == 0 || h == 0 {
                            continue;
                        }
                        let (y_stride, u_stride, v_stride) = yuv.strides();
                        let y_plane = yuv.y();
                        let u_plane = yuv.u();
                        let v_plane = yuv.v();

                        // Only run 64x64 luma diff when an AI/MCP settle check needs it
                        let ratio = if diff_flag.load(Ordering::Relaxed) {
                            let mut small = vec![0u8; DIFF_SIZE * DIFF_SIZE];
                            let mut diff_px = 0usize;
                            for dy in 0..DIFF_SIZE {
                                let sy = dy * h / DIFF_SIZE;
                                let row_off = sy * y_stride;
                                for dx in 0..DIFF_SIZE {
                                    let sx = dx * w / DIFF_SIZE;
                                    let val = y_plane[row_off + sx];
                                    let idx = dy * DIFF_SIZE + dx;
                                    small[idx] = val;
                                    if let Some(ref prev) = prev_luma {
                                        if (prev[idx] as i16 - val as i16).abs() > 12 {
                                            diff_px += 1;
                                        }
                                    }
                                }
                            }
                            let r = if prev_luma.is_some() {
                                diff_px as f32 / (DIFF_SIZE * DIFF_SIZE) as f32
                            } else {
                                1.0
                            };
                            prev_luma = Some(small);
                            r
                        } else {
                            0.0
                        };

                        frame_id += 1;
                        let now = Instant::now();
                        {
                            let mut d = decoded_ref.lock().unwrap();
                            let last_change = if ratio >= 0.008 {
                                now
                            } else {
                                d.as_ref().map(|x| x.last_change_at).unwrap_or(now)
                            };
                            if let Some(ref mut prev) = *d {
                                prev.width = w;
                                prev.height = h;
                                prev.y_stride = y_stride;
                                prev.u_stride = u_stride;
                                prev.v_stride = v_stride;
                                prev.y.clear();
                                prev.y.extend_from_slice(y_plane);
                                prev.u.clear();
                                prev.u.extend_from_slice(u_plane);
                                prev.v.clear();
                                prev.v.extend_from_slice(v_plane);
                                prev.frame_id = frame_id;
                                prev.changed_ratio = ratio;
                                prev.last_change_at = last_change;
                            } else {
                                *d = Some(LatestDecoded {
                                    width: w,
                                    height: h,
                                    y_stride,
                                    u_stride,
                                    v_stride,
                                    y: y_plane.to_vec(),
                                    u: u_plane.to_vec(),
                                    v: v_plane.to_vec(),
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
            repaint_cb,
            keyframe_cb,
            diff_enabled,
            ws_tx: ws_tx.clone(),
            frame_notify,
        });

        let q_depth_tx = queued_nals;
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

                    // 1. Feed native OpenH264 decoder with depth tracking
                    q_depth_tx.fetch_add(1, Ordering::Relaxed);
                    let _ = dec_tx.send((flags, raw_bytes.clone()));

                    // 2. Broadcast to optional --web WebSocket clients
                    if has_ws {
                        if let Some(ref wb) = ws_bytes {
                            let _ = ws_tx.send(wb.clone());
                        }
                    }

                    // 3. Compact 8 MB ring buffer & telemetry (zero duplicate GOP when native-only!)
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
        });

        hub
    }

    pub fn set_repaint_callback(&self, cb: NotifyCb) {
        *self.repaint_cb.lock().unwrap() = Some(cb);
    }

    pub fn set_keyframe_callback(&self, cb: NotifyCb) {
        *self.keyframe_cb.lock().unwrap() = Some(cb);
    }

    /// Zero-copy read access to the latest YUV420 planes for direct GPU shader upload.
    pub fn with_latest_yuv<F>(&self, last_fid: u64, f: F)
    where
        F: FnOnce(u64, usize, usize, usize, usize, usize, &[u8], &[u8], &[u8]),
    {
        let guard = self.decoded.lock().unwrap();
        if let Some(ref d) = *guard {
            if d.frame_id != last_fid && d.width > 0 && d.height > 0 {
                f(
                    d.frame_id,
                    d.width,
                    d.height,
                    d.y_stride,
                    d.u_stride,
                    d.v_stride,
                    &d.y,
                    &d.u,
                    &d.v,
                );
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

    /// On-demand RGBA8 snapshot (used ONLY when copying a screenshot to the clipboard via Ctrl+S!).
    pub fn grab_rgba_snapshot(&self) -> Option<(usize, usize, Vec<u8>)> {
        let guard = self.decoded.lock().unwrap();
        let d = guard.as_ref()?;
        let w = d.width;
        let h = d.height;
        let mut dst = vec![255u8; w * h * 4];
        let ys = d.y_stride;
        let us = d.u_stride;
        let vs = d.v_stride;
        for row in 0..h {
            let y_row = &d.y[row * ys..row * ys + w];
            let uv_row = row >> 1;
            let u_row = &d.u[uv_row * us..uv_row * us + ((w + 1) >> 1)];
            let v_row = &d.v[uv_row * vs..uv_row * vs + ((w + 1) >> 1)];
            let out_row = &mut dst[row * w * 4..(row + 1) * w * 4];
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
        Some((w, h, dst))
    }

    /// Encode the latest live-decoded H.264 frame to JPEG in RAM (~10ms, zero device round-trip!).
    pub fn grab_jpeg(&self, quality: u8, max_size: u32) -> Result<(Vec<u8>, VideoMeta)> {
        let (w, h, ys, us, vs, y_buf, u_buf, v_buf, fid, ratio) = {
            let guard = self.decoded.lock().unwrap();
            let d = guard
                .as_ref()
                .ok_or_else(|| anyhow!("No decoded video frame available yet"))?;
            (
                d.width,
                d.height,
                d.y_stride,
                d.u_stride,
                d.v_stride,
                d.y.clone(),
                d.u.clone(),
                d.v.clone(),
                d.frame_id,
                d.changed_ratio,
            )
        };

        let (out_w, out_h) = if max_size > 0 && (w.max(h) as u32) > max_size {
            let scale = max_size as f32 / (w.max(h) as f32);
            (
                ((w as f32 * scale).round() as usize).max(2),
                ((h as f32 * scale).round() as usize).max(2),
            )
        } else {
            (w, h)
        };

        let mut ycbcr = vec![0u8; out_w * out_h * 3];
        for dy in 0..out_h {
            let sy = dy * h / out_h;
            let y_row = sy * ys;
            let u_row = (sy >> 1) * us;
            let v_row = (sy >> 1) * vs;
            let dst_row = dy * out_w * 3;
            for dx in 0..out_w {
                let sx = dx * w / out_w;
                let dst = dst_row + dx * 3;
                ycbcr[dst] = y_buf[y_row + sx];
                ycbcr[dst + 1] = u_buf[u_row + (sx >> 1)];
                ycbcr[dst + 2] = v_buf[v_row + (sx >> 1)];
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
}
