mod openh264_sw;
#[cfg(windows)]
pub mod d3d11_share;
#[cfg(windows)]
mod mf_win;

use anyhow::Result;
#[cfg(windows)]
use std::sync::{Arc, Mutex};

/// Pixel format produced by the active H.264 decoder:
/// - `GpuShared`: Zero-copy VRAM texture (Windows D3D11 NVDEC + VideoProcessor + WGL_NV_DX_interop2)
/// - `Nv12`: Native hardware GPU decoder CPU-mapped output (fallback when GL interop unavailable)
/// - `I420`: Planar Y/U/V fallback (OpenH264 software decoder for Linux / macOS / headless)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelLayout {
    GpuShared,
    Nv12,
    I420,
}

/// Reusable decoded video frame buffer (zero per-frame heap allocation once warmed up).
#[derive(Default)]
pub struct DecodedFrame {
    pub layout: Option<PixelLayout>,
    pub width: usize,
    pub height: usize,
    pub y_stride: usize,
    pub u_stride: usize, // UV stride for Nv12, U stride for I420
    pub v_stride: usize, // unused for Nv12, V stride for I420
    pub y: Vec<u8>,
    pub u: Vec<u8>, // interleaved UV plane for Nv12, U plane for I420
    pub v: Vec<u8>, // empty for Nv12, V plane for I420
}

pub trait H264Decoder: Send {
    fn name(&self) -> &'static str;
    /// Decode one Annex-B H.264 packet. Returns `Ok(true)` if a new frame is ready.
    fn decode(&mut self, flags: u8, nal: &[u8], out: &mut DecodedFrame) -> Result<bool>;
    #[cfg(windows)]
    fn gpu_share(&self) -> Option<Arc<Mutex<d3d11_share::GpuSharedFrame>>> {
        None
    }
}

/// Auto-select the fastest zero-DLL H.264 decoder for the current platform:
/// - Windows: Hardware D3D11 Media Foundation + Zero-Copy VRAM VideoProcessor -> ~1% CPU!
/// - Linux / macOS / fallback: Built-in OpenH264 (zero external deps).
pub fn create_best_decoder(width: u32, height: u32) -> Result<Box<dyn H264Decoder>> {
    #[cfg(windows)]
    {
        if std::env::var("DROIDAGENT_SW_DECODE").ok().as_deref() != Some("1") {
            match mf_win::MfD3d11Decoder::new(width, height) {
                Ok(dec) => {
                    return Ok(Box::new(dec));
                }
                Err(e) => {
                    eprintln!("[droidagent] Hardware D3D11 MF decoder unavailable ({e}), falling back to OpenH264");
                }
            }
        }
    }
    let _ = (width, height);
    Ok(Box::new(openh264_sw::OpenH264Decoder::new()?))
}
