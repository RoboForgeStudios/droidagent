use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

/// Shared VRAM RGBA8 texture written by D3D11 VideoProcessor (NVDEC NV12 -> RGBA8 in GPU silicon)
/// and sampled directly by OpenGL via WGL_NV_DX_interop2 — ZERO PCIe readback, ZERO memcpy!
///
/// On-demand CPU readback (`readback_rgba`) runs ONLY when the user presses Ctrl+S or an AI agent
/// calls `android_observe`, keeping live 60 FPS mirroring at ~1% CPU.
pub struct GpuSharedFrame {
    pub d3d_device: ID3D11Device,
    pub d3d_ctx: ID3D11DeviceContext,
    /// VideoProcessor render target (Video Engine domain).
    pub vp_tex: Option<ID3D11Texture2D>,
    /// Clean 3D-engine RGBA8 texture copied via VRAM CopyResource and registered in WGL_NV_DX_interop2.
    pub rgba_tex: Option<ID3D11Texture2D>,
    staging_rgba: Option<(u32, u32, ID3D11Texture2D)>,
    pub width: u32,
    pub height: u32,
    pub generation: u64,
    pub frame_id: u64,
    interop_failed: AtomicBool,
}

// SAFETY: Synchronized externally via Arc<Mutex<GpuSharedFrame>> and ID3D11Multithread.
unsafe impl Send for GpuSharedFrame {}

impl GpuSharedFrame {
    pub fn new(d3d_device: ID3D11Device, d3d_ctx: ID3D11DeviceContext) -> Self {
        Self {
            d3d_device,
            d3d_ctx,
            vp_tex: None,
            rgba_tex: None,
            staging_rgba: None,
            width: 0,
            height: 0,
            generation: 0,
            frame_id: 0,
            interop_failed: AtomicBool::new(false),
        }
    }

    pub fn is_interop_failed(&self) -> bool {
        self.interop_failed.load(Ordering::Relaxed)
    }

    pub fn mark_interop_failed(&self) {
        self.interop_failed.store(true, Ordering::Relaxed);
    }

    pub fn d3d_device_raw(&self) -> *mut c_void {
        self.d3d_device.as_raw()
    }

    pub fn rgba_tex_raw(&self) -> Option<*mut c_void> {
        self.rgba_tex.as_ref().map(|t| t.as_raw())
    }

    /// Ensure both the VideoProcessor target (`vp_tex`) and 3D-interop target (`rgba_tex`) exist for `(w, h)`.
    pub fn ensure_rgba_tex(&mut self, w: u32, h: u32) -> windows::core::Result<bool> {
        if self.vp_tex.is_some() && self.rgba_tex.is_some() && self.width == w && self.height == h {
            return Ok(false);
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut vp: Option<ID3D11Texture2D> = None;
        let mut gl: Option<ID3D11Texture2D> = None;
        unsafe {
            self.d3d_device.CreateTexture2D(&desc, None, Some(&mut vp))?;
            self.d3d_device.CreateTexture2D(&desc, None, Some(&mut gl))?;
        }
        self.vp_tex = vp;
        self.rgba_tex = gl;
        self.width = w;
        self.height = h;
        self.generation = self.generation.wrapping_add(1).max(1);
        Ok(true)
    }

    /// On-demand GPU->CPU staging readback of the latest VRAM RGBA8 frame (~2-3ms).
    /// NEVER called during normal mirroring — ONLY on Ctrl+S clipboard or MCP `android_observe`!
    pub fn readback_rgba(&mut self) -> Option<(usize, usize, Vec<u8>)> {
        let src = self.rgba_tex.as_ref()?;
        if self.frame_id == 0 || self.width == 0 || self.height == 0 {
            return None;
        }
        let w = self.width;
        let h = self.height;
        let need_new = match &self.staging_rgba {
            Some((sw, sh, _)) => *sw != w || *sh != h,
            None => true,
        };
        unsafe {
            if need_new {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut st: Option<ID3D11Texture2D> = None;
                self.d3d_device
                    .CreateTexture2D(&desc, None, Some(&mut st))
                    .ok()?;
                self.staging_rgba = Some((w, h, st?));
            }
            let (_, _, ref st) = self.staging_rgba.as_ref()?;
            self.d3d_ctx.CopyResource(st, src);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d_ctx
                .Map(st, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ok()?;

            let row_bytes = (w as usize) * 4;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            let mut out = vec![0u8; row_bytes * (h as usize)];
            if pitch == row_bytes {
                std::ptr::copy_nonoverlapping(base, out.as_mut_ptr(), out.len());
            } else {
                for y in 0..(h as usize) {
                    std::ptr::copy_nonoverlapping(
                        base.add(y * pitch),
                        out.as_mut_ptr().add(y * row_bytes),
                        row_bytes,
                    );
                }
            }
            self.d3d_ctx.Unmap(st, 0);
            Some((w as usize, h as usize, out))
        }
    }
}
