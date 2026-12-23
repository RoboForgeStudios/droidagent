use super::d3d11_share::GpuSharedFrame;
use super::{DecodedFrame, H264Decoder, PixelLayout};
use crate::video::{FLAG_CONFIG, FLAG_KEYFRAME};
use anyhow::{anyhow, Context, Result};
use std::sync::{Arc, Mutex};
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::{E_FAIL, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Resource,
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CODECAPI_AVDecVideoAcceleration_H264, CODECAPI_AVLowLatencyMode,
    IMF2DBuffer, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample,
    IMFTransform, MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFStartup, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFMediaType_Video, MFSTARTUP_NOSOCKET,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

struct VideoProcState {
    video_dev: ID3D11VideoDevice,
    video_ctx: ID3D11VideoContext,
    vp_enum: Option<ID3D11VideoProcessorEnumerator>,
    vp: Option<ID3D11VideoProcessor>,
    out_view: Option<ID3D11VideoProcessorOutputView>,
    dims: (u32, u32, u32, u32), // (src_w, src_h, dst_w, dst_h)
}

/// Zero-DLL Windows 10/11 Hardware D3D11 H.264 Decoder via Media Foundation.
/// Decodes on GPU NVDEC/QuickSync/VCN -> D3D11 VideoProcessor NV12->RGBA8 in VRAM
/// -> WGL_NV_DX_interop2 direct OpenGL draw (~1% CPU, 0 bytes copied over PCIe!).
pub struct MfD3d11Decoder {
    mft: IMFTransform,
    d3d_device: ID3D11Device,
    d3d_ctx: ID3D11DeviceContext,
    _dxgi_mgr: IMFDXGIDeviceManager,
    gpu_share: Arc<Mutex<GpuSharedFrame>>,
    vp_state: Option<VideoProcState>,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    width: u32,
    height: u32,
    req_width: u32,
    req_height: u32,
    stride: u32,
    provides_samples: bool,
    hw_active: bool,
    zero_copy_active: bool,
    debug_log: bool,
    frame_count: u64,
    last_path: &'static str,
    config_nal: Vec<u8>,
    pts_100ns: i64,
}

// SAFETY: Decoder lives exclusively on the dedicated decode thread.
unsafe impl Send for MfD3d11Decoder {}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn unpack_u64(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32)
}

impl MfD3d11Decoder {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup failed")?;

            // 1. Create hardware D3D11 device with VIDEO_SUPPORT
            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut d3d_device: Option<ID3D11Device> = None;
            let mut d3d_ctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                Some(&mut d3d_ctx),
            )
            .context("D3D11CreateDevice failed")?;

            let d3d_device = d3d_device.ok_or_else(|| anyhow!("No D3D11 device"))?;
            let d3d_ctx = d3d_ctx.ok_or_else(|| anyhow!("No D3D11 context"))?;

            if let Ok(mt) = d3d_device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            // 2. Wrap D3D11 device in DXGI Device Manager for hardware MFT
            let mut reset_token = 0u32;
            let mut dxgi_mgr: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_mgr)
                .context("MFCreateDXGIDeviceManager failed")?;
            let dxgi_mgr = dxgi_mgr.ok_or_else(|| anyhow!("No DXGI manager"))?;
            dxgi_mgr
                .ResetDevice(&d3d_device, reset_token)
                .context("ResetDevice failed")?;

            // 3. Instantiate built-in Microsoft H.264 Decoder MFT (zero external DLLs!)
            let mft: IMFTransform = CoCreateInstance(
                &CLSID_MSH264DecoderMFT,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .context("CoCreateInstance(MSH264DecoderMFT) failed")?;

            // 4. Enable Hardware D3D11 DXVA Video Acceleration (NVDEC/QuickSync/VCN) + Low-Latency
            let mut hw_active = false;
            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&CODECAPI_AVDecVideoAcceleration_H264, 1);
                let _ = attrs.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
                if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0 {
                    let mgr_unk: windows::core::IUnknown = dxgi_mgr.cast()?;
                    if mft
                        .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_unk.as_raw() as usize)
                        .is_ok()
                    {
                        hw_active = true;
                    }
                }
            }

            // 5. Optional hardware VideoProcessor for 100% zero-copy VRAM NV12 -> RGBA8
            let no_interop = std::env::var("DROIDAGENT_NO_GPU_INTEROP").as_deref() == Ok("1");
            let vp_state = if hw_active && !no_interop {
                match (
                    d3d_device.cast::<ID3D11VideoDevice>(),
                    d3d_ctx.cast::<ID3D11VideoContext>(),
                ) {
                    (Ok(video_dev), Ok(video_ctx)) => Some(VideoProcState {
                        video_dev,
                        video_ctx,
                        vp_enum: None,
                        vp: None,
                        out_view: None,
                        dims: (0, 0, 0, 0),
                    }),
                    _ => None,
                }
            } else {
                None
            };

            let gpu_share = Arc::new(Mutex::new(GpuSharedFrame::new(
                d3d_device.clone(),
                d3d_ctx.clone(),
            )));

            // 6. Configure H.264 input type
            let in_type = MFCreateMediaType()?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            let _ = in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
            if width > 0 && height > 0 {
                in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
            }
            mft.SetInputType(0, &in_type, 0)
                .context("SetInputType(H264) failed")?;

            let mut dec = Self {
                mft,
                d3d_device,
                d3d_ctx,
                _dxgi_mgr: dxgi_mgr,
                gpu_share,
                vp_state,
                staging: None,
                width: width.max(16),
                height: height.max(16),
                req_width: width,
                req_height: height,
                stride: width.max(16),
                provides_samples: false,
                hw_active,
                zero_copy_active: false,
                debug_log: std::env::var("DROIDAGENT_DEBUG_DEC").as_deref() == Ok("1"),
                frame_count: 0,
                last_path: "init",
                config_nal: Vec::new(),
                pts_100ns: 0,
            };

            dec.configure_nv12_output()?;
            dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(dec)
        }
    }

    unsafe fn configure_nv12_output(&mut self) -> Result<()> {
        let mut idx = 0u32;
        loop {
            let out_type: IMFMediaType = match self.mft.GetOutputAvailableType(0, idx) {
                Ok(t) => t,
                Err(_) => return Err(anyhow!("NV12 output type not offered by H264 MFT")),
            };
            if let Ok(sub) = out_type.GetGUID(&MF_MT_SUBTYPE) {
                if sub == MFVideoFormat_NV12 {
                    self.mft
                        .SetOutputType(0, &out_type, 0)
                        .context("SetOutputType(NV12) failed")?;
                    if let Ok(fs) = out_type.GetUINT64(&MF_MT_FRAME_SIZE) {
                        let (w, h) = unpack_u64(fs);
                        if w > 0 && h > 0 {
                            self.width = w;
                            self.height = h;
                        }
                    }
                    // Respect H.264 display crop aperture (e.g. 1080x2340 inside 1088x2352 macroblocks)
                    let mut area_bytes = [0u8; std::mem::size_of::<MFVideoArea>()];
                    if out_type
                        .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area_bytes, None)
                        .is_ok()
                    {
                        let area: MFVideoArea =
                            std::ptr::read_unaligned(area_bytes.as_ptr() as *const MFVideoArea);
                        if area.Area.cx > 0 && area.Area.cy > 0 {
                            self.width = area.Area.cx as u32;
                            self.height = area.Area.cy as u32;
                        }
                    } else if self.req_width > 0
                        && self.req_height > 0
                        && self.req_width <= self.width
                        && self.req_height <= self.height
                        && (self.width - self.req_width) < 16
                        && (self.height - self.req_height) < 16
                    {
                        self.width = self.req_width;
                        self.height = self.req_height;
                    }
                    self.stride = out_type
                        .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                        .map(|s| (s as i32).unsigned_abs())
                        .unwrap_or(self.width);
                    let info = self.mft.GetOutputStreamInfo(0)?;
                    self.provides_samples = (info.dwFlags
                        & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                            as u32))
                        != 0;
                    if self.debug_log {
                        eprintln!(
                            "[MF] output NV12 {}x{} stride={} dwFlags=0x{:X} provides_samples={} hw_active={}",
                            self.width, self.height, self.stride, info.dwFlags, self.provides_samples, self.hw_active
                        );
                    }
                    return Ok(());
                }
            }
            idx += 1;
        }
    }

    /// 100% Zero-Copy GPU VideoProcessor Blit (NV12 -> RGBA8 directly inside VRAM, 0 bytes over PCIe!).
    unsafe fn try_gpu_vp_blit(
        &mut self,
        src_tex: &ID3D11Texture2D,
        sub_idx: u32,
        src_w: u32,
        src_h: u32,
        out: &mut DecodedFrame,
    ) -> bool {
        let Some(ref mut vps) = self.vp_state else {
            return false;
        };
        let mut share = self.gpu_share.lock().unwrap();
        if share.is_interop_failed() {
            return false;
        }

        let dst_w = self.width.min(src_w);
        let dst_h = self.height.min(src_h);
        if dst_w == 0 || dst_h == 0 {
            return false;
        }

        let dims = (src_w, src_h, dst_w, dst_h);
        if vps.dims != dims || vps.vp.is_none() || vps.out_view.is_none() {
            if share.ensure_rgba_tex(dst_w, dst_h).is_err() {
                return false;
            }
            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                InputWidth: src_w,
                InputHeight: src_h,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                OutputWidth: dst_w,
                OutputHeight: dst_h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let Ok(vp_enum) = vps.video_dev.CreateVideoProcessorEnumerator(&content_desc) else {
                return false;
            };
            let Ok(vp) = vps.video_dev.CreateVideoProcessor(&vp_enum, 0) else {
                return false;
            };

            let Some(ref vp_tex) = share.vp_tex else {
                return false;
            };
            let Ok(dst_res) = vp_tex.cast::<ID3D11Resource>() else {
                return false;
            };
            let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
            if vps
                .video_dev
                .CreateVideoProcessorOutputView(&dst_res, &vp_enum, &ov_desc, Some(&mut out_view))
                .is_err()
            {
                return false;
            }
            let Some(out_view) = out_view else {
                return false;
            };

            // Configure exact display crop & BT.601 limited-range YUV -> full-range RGB
            let rect = RECT {
                left: 0,
                top: 0,
                right: dst_w as i32,
                bottom: dst_h as i32,
            };
            vps.video_ctx
                .VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&rect));
            vps.video_ctx
                .VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&rect));
            let cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                // Usage=0(playback), RGB_Range=0(full), YCbCr_Matrix=0(BT.601), Nominal_Range=1(16..235)
                _bitfield: 1 << 4,
            };
            vps.video_ctx.VideoProcessorSetStreamColorSpace(&vp, 0, &cs);

            vps.vp_enum = Some(vp_enum);
            vps.vp = Some(vp);
            vps.out_view = Some(out_view);
            vps.dims = dims;
        }

        let (Some(ref vp_enum), Some(ref vp), Some(ref out_view)) =
            (&vps.vp_enum, &vps.vp, &vps.out_view)
        else {
            return false;
        };

        let Ok(src_res) = src_tex.cast::<ID3D11Resource>() else {
            return false;
        };
        let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: sub_idx,
                },
            },
        };
        let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
        if vps
            .video_dev
            .CreateVideoProcessorInputView(&src_res, vp_enum, &iv_desc, Some(&mut in_view))
            .is_err()
        {
            return false;
        }

        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(in_view),
            ..Default::default()
        }];
        let blit_ok = vps
            .video_ctx
            .VideoProcessorBlt(vp, out_view, 0, &streams)
            .is_ok();
        let _drop_iv = std::mem::ManuallyDrop::take(&mut streams[0].pInputSurface);
        if !blit_ok {
            return false;
        }

        // Blit inside VRAM from Video Engine target (`vp_tex`) to 3D interop target (`rgba_tex`)
        // so NVIDIA/AMD/Intel WGL_NV_DX_interop2 always sees every new frame immediately!
        if let (Some(ref src_vp), Some(ref dst_gl)) = (&share.vp_tex, &share.rgba_tex) {
            self.d3d_ctx.CopyResource(dst_gl, src_vp);
        }
        self.d3d_ctx.Flush();
        share.frame_id = share.frame_id.wrapping_add(1).max(1);
        drop(share);

        out.layout = Some(PixelLayout::GpuShared);
        out.width = dst_w as usize;
        out.height = dst_h as usize;
        out.y_stride = 0;
        out.u_stride = 0;
        out.v_stride = 0;
        out.y.clear();
        out.u.clear();
        out.v.clear();
        self.zero_copy_active = true;
        self.last_path = "DXGI_VRAM_ZEROCOPY";
        true
    }

    unsafe fn extract_nv12(&mut self, sample: &IMFSample, out: &mut DecodedFrame) -> Result<bool> {
        let buf: IMFMediaBuffer = sample.GetBufferByIndex(0)?;

        // Fast GPU path: D3D11 NV12 texture
        if let Ok(dxgi_buf) = buf.cast::<IMFDXGIBuffer>() {
            let mut tex_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let iid: GUID = ID3D11Texture2D::IID;
            if dxgi_buf.GetResource(&iid, &mut tex_ptr).is_ok() && !tex_ptr.is_null() {
                let src_tex = ID3D11Texture2D::from_raw(tex_ptr);
                let sub_idx = dxgi_buf.GetSubresourceIndex().unwrap_or(0);
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                src_tex.GetDesc(&mut desc);

                // Tier 1: 100% Zero-Copy VRAM VideoProcessor Blit (0 bytes over PCIe!)
                if self.try_gpu_vp_blit(&src_tex, sub_idx, desc.Width, desc.Height, out) {
                    return Ok(true);
                }

                // Tier 2 Fallback: D3D11 staging readback -> CPU NV12 -> OpenGL NV12 shader
                let need_new = match &self.staging {
                    Some((sw, sh, _)) => *sw != desc.Width || *sh != desc.Height,
                    None => true,
                };
                if need_new {
                    let st_desc = D3D11_TEXTURE2D_DESC {
                        Width: desc.Width,
                        Height: desc.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: desc.Format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut st_tex: Option<ID3D11Texture2D> = None;
                    self.d3d_device
                        .CreateTexture2D(&st_desc, None, Some(&mut st_tex))?;
                    if let Some(t) = st_tex {
                        self.staging = Some((desc.Width, desc.Height, t));
                    }
                }

                if let Some((_, _, ref st_tex)) = self.staging {
                    self.d3d_ctx.CopySubresourceRegion(
                        st_tex,
                        0,
                        0,
                        0,
                        0,
                        &src_tex,
                        sub_idx,
                        None,
                    );
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    self.d3d_ctx
                        .Map(st_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                    let pitch = mapped.RowPitch as usize;
                    let w = self.width.min(desc.Width) as usize;
                    let h = self.height.min(desc.Height) as usize;
                    let tex_h = desc.Height as usize;
                    let uv_h = (h + 1) >> 1;

                    let base = mapped.pData as *const u8;
                    let y_slice = std::slice::from_raw_parts(base, pitch * h);
                    let uv_slice = std::slice::from_raw_parts(base.add(pitch * tex_h), pitch * uv_h);

                    out.layout = Some(PixelLayout::Nv12);
                    out.width = w;
                    out.height = h;
                    out.y_stride = pitch;
                    out.u_stride = pitch;
                    out.v_stride = 0;
                    out.y.clear();
                    out.y.extend_from_slice(y_slice);
                    out.u.clear();
                    out.u.extend_from_slice(uv_slice);
                    out.v.clear();

                    self.d3d_ctx.Unmap(st_tex, 0);
                    self.last_path = "DXGI_D3D11_STAGING";
                    return Ok(true);
                }
            }
        }

        // Fallback: IMF2DBuffer or contiguous IMFMediaBuffer (NV12)
        if let Ok(buf2d) = buf.cast::<IMF2DBuffer>() {
            let mut scan0: *mut u8 = std::ptr::null_mut();
            let mut pitch: i32 = 0;
            buf2d.Lock2D(&mut scan0, &mut pitch)?;
            let p = pitch.unsigned_abs() as usize;
            let w = self.width as usize;
            let h = self.height as usize;
            let uv_h = (h + 1) >> 1;
            let y_slice = std::slice::from_raw_parts(scan0, p * h);
            let uv_slice = std::slice::from_raw_parts(scan0.add(p * h), p * uv_h);
            out.layout = Some(PixelLayout::Nv12);
            out.width = w;
            out.height = h;
            out.y_stride = p;
            out.u_stride = p;
            out.v_stride = 0;
            out.y.clear();
            out.y.extend_from_slice(y_slice);
            out.u.clear();
            out.u.extend_from_slice(uv_slice);
            out.v.clear();
            let _ = buf2d.Unlock2D();
            self.last_path = "IMF2DBuffer_CPU";
            return Ok(true);
        }

        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut cur_len: u32 = 0;
        buf.Lock(&mut ptr, None, Some(&mut cur_len))?;
        let w = self.width as usize;
        let h = self.height as usize;
        let p = self.stride.max(self.width) as usize;
        let uv_h = (h + 1) >> 1;
        let ok = if (cur_len as usize) >= p * (h + uv_h) {
            let y_slice = std::slice::from_raw_parts(ptr, p * h);
            let uv_slice = std::slice::from_raw_parts(ptr.add(p * h), p * uv_h);
            out.layout = Some(PixelLayout::Nv12);
            out.width = w;
            out.height = h;
            out.y_stride = p;
            out.u_stride = p;
            out.v_stride = 0;
            out.y.clear();
            out.y.extend_from_slice(y_slice);
            out.u.clear();
            out.u.extend_from_slice(uv_slice);
            out.v.clear();
            true
        } else {
            false
        };
        let _ = buf.Unlock();
        self.last_path = "IMFMediaBuffer_CPU";
        Ok(ok)
    }
}

impl H264Decoder for MfD3d11Decoder {
    fn name(&self) -> &'static str {
        if self.hw_active && self.vp_state.is_some() {
            "MediaFoundation D3D11 (GPU Zero-Copy VRAM)"
        } else if self.hw_active {
            "MediaFoundation D3D11 (GPU HW)"
        } else {
            "MediaFoundation (CPU)"
        }
    }

    fn gpu_share(&self) -> Option<Arc<Mutex<GpuSharedFrame>>> {
        if self.hw_active && self.vp_state.is_some() {
            Some(self.gpu_share.clone())
        } else {
            None
        }
    }

    fn decode(&mut self, flags: u8, nal: &[u8], out: &mut DecodedFrame) -> Result<bool> {
        if (flags & FLAG_CONFIG) != 0 {
            self.config_nal.clear();
            self.config_nal.extend_from_slice(nal);
            return Ok(false);
        }

        // Prepend SPS/PPS to every keyframe so hardware MFT can always init/recover cleanly
        let need_cfg = (flags & FLAG_KEYFRAME) != 0 && !self.config_nal.is_empty();
        let total_len = nal.len() + if need_cfg { self.config_nal.len() } else { 0 };

        unsafe {
            let sample = MFCreateSample()?;
            let mbuf = MFCreateMemoryBuffer(total_len as u32)?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            mbuf.Lock(&mut ptr, None, None)?;
            if need_cfg {
                std::ptr::copy_nonoverlapping(self.config_nal.as_ptr(), ptr, self.config_nal.len());
                std::ptr::copy_nonoverlapping(
                    nal.as_ptr(),
                    ptr.add(self.config_nal.len()),
                    nal.len(),
                );
            } else {
                std::ptr::copy_nonoverlapping(nal.as_ptr(), ptr, nal.len());
            }
            mbuf.Unlock()?;
            mbuf.SetCurrentLength(total_len as u32)?;
            sample.AddBuffer(&mbuf)?;
            sample.SetSampleTime(self.pts_100ns)?;
            sample.SetSampleDuration(166_667)?;
            self.pts_100ns += 166_667;

            let t0 = if self.debug_log {
                Some(std::time::Instant::now())
            } else {
                None
            };
            let _ = self.mft.ProcessInput(0, &sample, 0);

            let mut got_frame = false;
            let mut extract_us: u128 = 0;
            for _ in 0..4 {
                let mut out_sample: Option<IMFSample> = None;
                if !self.provides_samples {
                    let s = MFCreateSample()?;
                    let info = self.mft.GetOutputStreamInfo(0)?;
                    let b = MFCreateMemoryBuffer(info.cbSize.max(self.width * self.height * 2))?;
                    s.AddBuffer(&b)?;
                    out_sample = Some(s);
                }

                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(out_sample),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let hr = self.mft.ProcessOutput(0, &mut buffers, &mut status);

                // Take ownership out of ManuallyDrop so COM refcounts are NEVER leaked!
                let produced_sample = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
                let _events = std::mem::ManuallyDrop::take(&mut buffers[0].pEvents);

                match hr {
                    Ok(()) => {
                        if let Some(ref s) = produced_sample {
                            let te = if self.debug_log {
                                Some(std::time::Instant::now())
                            } else {
                                None
                            };
                            if self.extract_nv12(s, out)? {
                                got_frame = true;
                            }
                            if let Some(te) = te {
                                extract_us += te.elapsed().as_micros();
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.configure_nv12_output()?;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        break;
                    }
                    Err(e) if e.code() == E_FAIL => {
                        break;
                    }
                    Err(_) => {
                        break;
                    }
                }
            }
            if got_frame {
                self.frame_count += 1;
                if let Some(t0) = t0 {
                    if self.frame_count == 1 || self.frame_count % 30 == 0 {
                        let tot_us = t0.elapsed().as_micros();
                        eprintln!(
                            "[MF] frame #{} path={} total={:.2}ms vp_blit={:.2}ms size={}x{}",
                            self.frame_count,
                            self.last_path,
                            tot_us as f64 / 1000.0,
                            extract_us as f64 / 1000.0,
                            out.width,
                            out.height,
                        );
                    }
                }
            }
            Ok(got_frame)
        }
    }
}
