use crate::decoder::PixelLayout;
use crate::video::VideoHub;
use eframe::glow::{self, HasContext};
use std::sync::Arc;

const VERT_SRC: &str = r#"#version 330 core
const vec2 POS[4] = vec2[4](
    vec2(-1.0,  1.0),
    vec2(-1.0, -1.0),
    vec2( 1.0,  1.0),
    vec2( 1.0, -1.0)
);
const vec2 UV[4] = vec2[4](
    vec2(0.0, 0.0),
    vec2(0.0, 1.0),
    vec2(1.0, 0.0),
    vec2(1.0, 1.0)
);
out vec2 v_uv;
void main() {
    v_uv = UV[gl_VertexID];
    gl_Position = vec4(POS[gl_VertexID], 0.0, 1.0);
}
"#;

const FRAG_SRC: &str = r#"#version 330 core
in vec2 v_uv;
out vec4 frag_color;
uniform sampler2D u_tex_y;
uniform sampler2D u_tex_u;
uniform sampler2D u_tex_v;
uniform int u_mode; // 0 = I420, 1 = NV12, 2 = RGBA zero-copy VRAM
uniform vec2 u_size;
uniform float u_radius;
void main() {
    vec3 rgb;
    if (u_mode == 2) {
        rgb = texture(u_tex_y, v_uv).rgb;
    } else {
        float y = max(texture(u_tex_y, v_uv).r - 0.0627451, 0.0) * 1.16438356;
        float u;
        float v;
        if (u_mode == 1) {
            vec2 uv = texture(u_tex_u, v_uv).rg;
            u = uv.r - 0.5019608;
            v = uv.g - 0.5019608;
        } else {
            u = texture(u_tex_u, v_uv).r - 0.5019608;
            v = texture(u_tex_v, v_uv).r - 0.5019608;
        }
        rgb = clamp(vec3(
            y + 1.5960268 * v,
            y - 0.3917623 * u - 0.8129676 * v,
            y + 2.0172321 * u
        ), 0.0, 1.0);
    }
    if (u_radius > 0.5 && u_size.x > 1.0 && u_size.y > 1.0) {
        vec2 p = (v_uv - 0.5) * u_size;
        vec2 b = 0.5 * u_size - vec2(u_radius);
        vec2 q = abs(p) - b;
        float dist = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - u_radius;
        float alpha = 1.0 - smoothstep(-0.75, 0.75, dist);
        if (alpha <= 0.005) discard;
        frag_color = vec4(rgb, alpha);
    } else {
        frag_color = vec4(rgb, 1.0);
    }
}
"#;

#[cfg(windows)]
mod wgl_interop {
    use std::ffi::c_void;
    use windows::core::PCSTR;
    use windows::Win32::Graphics::OpenGL::wglGetProcAddress;

    const WGL_ACCESS_READ_WRITE_NV: u32 = 0x0001;

    type FnDxOpenDevice = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
    type FnDxCloseDevice = unsafe extern "system" fn(*mut c_void) -> i32;
    type FnDxRegisterObject =
        unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32) -> *mut c_void;
    type FnDxUnregisterObject = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    type FnDxLockObjects = unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32;
    type FnDxUnlockObjects = unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32;

    pub struct WglDxInterop {
        open_device: FnDxOpenDevice,
        close_device: FnDxCloseDevice,
        register_object: FnDxRegisterObject,
        unregister_object: FnDxUnregisterObject,
        lock_objects: FnDxLockObjects,
        unlock_objects: FnDxUnlockObjects,
        dx_dev_handle: *mut c_void,
        dx_obj_handle: *mut c_void,
        registered_gen: u64,
        disabled: bool,
    }

    // SAFETY: Used exclusively on the OpenGL render thread.
    unsafe impl Send for WglDxInterop {}

    unsafe fn load_fn<T>(name: &'static [u8]) -> Option<T> {
        let p = wglGetProcAddress(PCSTR(name.as_ptr()))?;
        let addr = p as usize;
        if addr <= 3 || addr == usize::MAX {
            return None;
        }
        Some(std::mem::transmute_copy(&p))
    }

    impl WglDxInterop {
        pub fn try_load() -> Option<Self> {
            unsafe {
                Some(Self {
                    open_device: load_fn(b"wglDXOpenDeviceNV\0")?,
                    close_device: load_fn(b"wglDXCloseDeviceNV\0")?,
                    register_object: load_fn(b"wglDXRegisterObjectNV\0")?,
                    unregister_object: load_fn(b"wglDXUnregisterObjectNV\0")?,
                    lock_objects: load_fn(b"wglDXLockObjectsNV\0")?,
                    unlock_objects: load_fn(b"wglDXUnlockObjectsNV\0")?,
                    dx_dev_handle: std::ptr::null_mut(),
                    dx_obj_handle: std::ptr::null_mut(),
                    registered_gen: 0,
                    disabled: false,
                })
            }
        }

        pub fn ensure_registered(
            &mut self,
            d3d_device_raw: *mut c_void,
            d3d_tex_raw: *mut c_void,
            gl_tex_id: u32,
            gl_target: u32,
            generation: u64,
        ) -> bool {
            if self.disabled {
                return false;
            }
            unsafe {
                if self.dx_dev_handle.is_null() {
                    let h = (self.open_device)(d3d_device_raw);
                    if h.is_null() {
                        self.disabled = true;
                        return false;
                    }
                    self.dx_dev_handle = h;
                }
                if self.registered_gen != generation || self.dx_obj_handle.is_null() {
                    if !self.dx_obj_handle.is_null() {
                        let _ = (self.unregister_object)(self.dx_dev_handle, self.dx_obj_handle);
                        self.dx_obj_handle = std::ptr::null_mut();
                    }
                    let obj = (self.register_object)(
                        self.dx_dev_handle,
                        d3d_tex_raw,
                        gl_tex_id,
                        gl_target,
                        WGL_ACCESS_READ_WRITE_NV,
                    );
                    if obj.is_null() {
                        self.disabled = true;
                        return false;
                    }
                    self.dx_obj_handle = obj;
                    self.registered_gen = generation;
                }
                true
            }
        }

        pub fn lock(&mut self) -> bool {
            if self.dx_dev_handle.is_null() || self.dx_obj_handle.is_null() {
                return false;
            }
            unsafe { (self.lock_objects)(self.dx_dev_handle, 1, &mut self.dx_obj_handle) != 0 }
        }

        pub fn unlock(&mut self) {
            if !self.dx_dev_handle.is_null() && !self.dx_obj_handle.is_null() {
                unsafe {
                    let _ = (self.unlock_objects)(self.dx_dev_handle, 1, &mut self.dx_obj_handle);
                }
            }
        }

        pub fn destroy(&mut self) {
            unsafe {
                if !self.dx_dev_handle.is_null() && !self.dx_obj_handle.is_null() {
                    let _ = (self.unregister_object)(self.dx_dev_handle, self.dx_obj_handle);
                    self.dx_obj_handle = std::ptr::null_mut();
                }
                if !self.dx_dev_handle.is_null() {
                    let _ = (self.close_device)(self.dx_dev_handle);
                    self.dx_dev_handle = std::ptr::null_mut();
                }
            }
        }
    }
}

pub struct YuvGlRenderer {
    program: glow::Program,
    vao: glow::VertexArray,
    tex_y: glow::Texture,
    tex_u: glow::Texture, // RG8 UV plane in NV12 mode, R8 U plane in I420 mode
    tex_v: glow::Texture, // unused in NV12 mode, R8 V plane in I420 mode
    #[cfg(windows)]
    tex_interop: glow::Texture, // Zero-copy VRAM texture registered via WGL_NV_DX_interop2
    #[cfg(windows)]
    wgl_dx: Option<wgl_interop::WglDxInterop>,
    loc_y: Option<glow::UniformLocation>,
    loc_u: Option<glow::UniformLocation>,
    loc_v: Option<glow::UniformLocation>,
    loc_mode: Option<glow::UniformLocation>,
    loc_size: Option<glow::UniformLocation>,
    loc_radius: Option<glow::UniformLocation>,
    alloc_w: usize,
    alloc_h: usize,
    alloc_layout: Option<PixelLayout>,
    uploaded_fid: u64,
}

impl YuvGlRenderer {
    pub fn new(gl: &glow::Context) -> Self {
        unsafe {
            let program = compile_program(gl, VERT_SRC, FRAG_SRC);
            let vao = gl.create_vertex_array().expect("create VAO");
            let tex_y = create_tex(gl);
            let tex_u = create_tex(gl);
            let tex_v = create_tex(gl);
            #[cfg(windows)]
            let tex_interop = create_tex(gl);
            #[cfg(windows)]
            let wgl_dx = wgl_interop::WglDxInterop::try_load();
            let loc_y = gl.get_uniform_location(program, "u_tex_y");
            let loc_u = gl.get_uniform_location(program, "u_tex_u");
            let loc_v = gl.get_uniform_location(program, "u_tex_v");
            let loc_mode = gl.get_uniform_location(program, "u_mode");
            let loc_size = gl.get_uniform_location(program, "u_size");
            let loc_radius = gl.get_uniform_location(program, "u_radius");
            Self {
                program,
                vao,
                tex_y,
                tex_u,
                tex_v,
                #[cfg(windows)]
                tex_interop,
                #[cfg(windows)]
                wgl_dx,
                loc_y,
                loc_u,
                loc_v,
                loc_mode,
                loc_size,
                loc_radius,
                alloc_w: 0,
                alloc_h: 0,
                alloc_layout: None,
                uploaded_fid: 0,
            }
        }
    }

    /// Zero-copy VRAM draw on Windows (WGL_NV_DX_interop2) or direct GPU NV12/I420 shader draw.
    /// `corner_radius` > 0 applies crisp anti-aliased SDF OLED rounded corners directly in the shader.
    pub fn paint(
        &mut self,
        gl: &glow::Context,
        video: &Arc<VideoHub>,
        rect_w: f32,
        rect_h: f32,
        corner_radius: f32,
    ) {
        // Tier 1 (Windows): 100% Zero-Copy VRAM D3D11 -> OpenGL via WGL_NV_DX_interop2!
        #[cfg(windows)]
        if let Some(share_arc) = video.gpu_share() {
            let share = share_arc.lock().unwrap();
            if !share.is_interop_failed() && share.frame_id > 0 {
                if let Some(tex_raw) = share.rgba_tex_raw() {
                    let dev_raw = share.d3d_device_raw();
                    let gen = share.generation;
                    if let Some(ref mut interop) = self.wgl_dx {
                        if interop.ensure_registered(
                            dev_raw,
                            tex_raw,
                            self.tex_interop.0.get(),
                            glow::TEXTURE_2D,
                            gen,
                        ) && interop.lock()
                        {
                            unsafe {
                                if corner_radius > 0.5 {
                                    gl.enable(glow::BLEND);
                                    gl.blend_func_separate(
                                        glow::SRC_ALPHA,
                                        glow::ONE_MINUS_SRC_ALPHA,
                                        glow::ONE,
                                        glow::ONE_MINUS_SRC_ALPHA,
                                    );
                                } else {
                                    gl.disable(glow::BLEND);
                                }
                                gl.use_program(Some(self.program));
                                gl.bind_vertex_array(Some(self.vao));
                                if let Some(ref loc) = self.loc_mode {
                                    gl.uniform_1_i32(Some(loc), 2);
                                }
                                if let Some(ref loc) = self.loc_size {
                                    gl.uniform_2_f32(Some(loc), rect_w, rect_h);
                                }
                                if let Some(ref loc) = self.loc_radius {
                                    gl.uniform_1_f32(Some(loc), corner_radius);
                                }
                                gl.active_texture(glow::TEXTURE0);
                                gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_interop));
                                gl.tex_parameter_i32(
                                    glow::TEXTURE_2D,
                                    glow::TEXTURE_MIN_FILTER,
                                    glow::LINEAR as i32,
                                );
                                gl.tex_parameter_i32(
                                    glow::TEXTURE_2D,
                                    glow::TEXTURE_MAG_FILTER,
                                    glow::LINEAR as i32,
                                );
                                if let Some(ref loc) = self.loc_y {
                                    gl.uniform_1_i32(Some(loc), 0);
                                }
                                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                                gl.flush();
                                gl.bind_texture(glow::TEXTURE_2D, None);
                                gl.bind_vertex_array(None);
                                gl.use_program(None);
                                gl.enable(glow::BLEND);
                            }
                            interop.unlock();
                            return;
                        } else {
                            share.mark_interop_failed();
                        }
                    } else {
                        share.mark_interop_failed();
                    }
                }
            }
        }

        // Tier 2 (Linux / macOS / Windows fallback): GPU NV12 or I420 shader upload
        video.with_latest_yuv(self.uploaded_fid, |fid, layout, w, h, ys, us, vs, y, u, v| {
            if layout == PixelLayout::GpuShared {
                return;
            }
            let uw = (w + 1) >> 1;
            let uh = (h + 1) >> 1;
            let resized = w != self.alloc_w || h != self.alloc_h || self.alloc_layout != Some(layout);

            unsafe {
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);

                // Y plane (R8)
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_y));
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, ys as i32);
                upload_plane(gl, w as i32, h as i32, glow::R8 as i32, glow::RED, y, resized);

                match layout {
                    PixelLayout::Nv12 => {
                        gl.active_texture(glow::TEXTURE1);
                        gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_u));
                        gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, (us / 2) as i32);
                        upload_plane(gl, uw as i32, uh as i32, glow::RG8 as i32, glow::RG, u, resized);
                    }
                    PixelLayout::I420 => {
                        gl.active_texture(glow::TEXTURE1);
                        gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_u));
                        gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, us as i32);
                        upload_plane(gl, uw as i32, uh as i32, glow::R8 as i32, glow::RED, u, resized);

                        gl.active_texture(glow::TEXTURE2);
                        gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_v));
                        gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, vs as i32);
                        upload_plane(gl, uw as i32, uh as i32, glow::R8 as i32, glow::RED, v, resized);
                    }
                    PixelLayout::GpuShared => {}
                }

                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            }
            self.alloc_w = w;
            self.alloc_h = h;
            self.alloc_layout = Some(layout);
            self.uploaded_fid = fid;
        });

        let Some(layout) = self.alloc_layout else {
            return;
        };
        if self.alloc_w == 0 || self.alloc_h == 0 || layout == PixelLayout::GpuShared {
            return;
        }

        unsafe {
            if corner_radius > 0.5 {
                gl.enable(glow::BLEND);
                gl.blend_func_separate(
                    glow::SRC_ALPHA,
                    glow::ONE_MINUS_SRC_ALPHA,
                    glow::ONE,
                    glow::ONE_MINUS_SRC_ALPHA,
                );
            } else {
                gl.disable(glow::BLEND);
            }
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));

            if let Some(ref loc) = self.loc_mode {
                gl.uniform_1_i32(Some(loc), if layout == PixelLayout::Nv12 { 1 } else { 0 });
            }
            if let Some(ref loc) = self.loc_size {
                gl.uniform_2_f32(Some(loc), rect_w, rect_h);
            }
            if let Some(ref loc) = self.loc_radius {
                gl.uniform_1_f32(Some(loc), corner_radius);
            }

            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_y));
            if let Some(ref loc) = self.loc_y {
                gl.uniform_1_i32(Some(loc), 0);
            }

            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_u));
            if let Some(ref loc) = self.loc_u {
                gl.uniform_1_i32(Some(loc), 1);
            }

            if layout == PixelLayout::I420 {
                gl.active_texture(glow::TEXTURE2);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_v));
                if let Some(ref loc) = self.loc_v {
                    gl.uniform_1_i32(Some(loc), 2);
                }
            }

            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.enable(glow::BLEND);
        }
    }

    pub fn destroy(&mut self, gl: &glow::Context) {
        #[cfg(windows)]
        if let Some(ref mut interop) = self.wgl_dx {
            interop.destroy();
        }
        unsafe {
            gl.delete_program(self.program);
            gl.delete_vertex_array(self.vao);
            gl.delete_texture(self.tex_y);
            gl.delete_texture(self.tex_u);
            gl.delete_texture(self.tex_v);
            #[cfg(windows)]
            gl.delete_texture(self.tex_interop);
        }
    }
}

unsafe fn create_tex(gl: &glow::Context) -> glow::Texture {
    let tex = gl.create_texture().expect("create GL texture");
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
    tex
}

unsafe fn upload_plane(
    gl: &glow::Context,
    w: i32,
    h: i32,
    internal_fmt: i32,
    fmt: u32,
    data: &[u8],
    alloc: bool,
) {
    if alloc {
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal_fmt,
            w,
            h,
            0,
            fmt,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(data)),
        );
    } else {
        gl.tex_sub_image_2d(
            glow::TEXTURE_2D,
            0,
            0,
            0,
            w,
            h,
            fmt,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(data)),
        );
    }
}

unsafe fn compile_program(gl: &glow::Context, vert: &str, frag: &str) -> glow::Program {
    let program = gl.create_program().expect("create GL program");
    let vs = gl.create_shader(glow::VERTEX_SHADER).expect("create VS");
    gl.shader_source(vs, vert);
    gl.compile_shader(vs);
    assert!(
        gl.get_shader_compile_status(vs),
        "VS error: {}",
        gl.get_shader_info_log(vs)
    );

    let fs = gl.create_shader(glow::FRAGMENT_SHADER).expect("create FS");
    gl.shader_source(fs, frag);
    gl.compile_shader(fs);
    assert!(
        gl.get_shader_compile_status(fs),
        "FS error: {}",
        gl.get_shader_info_log(fs)
    );

    gl.attach_shader(program, vs);
    gl.attach_shader(program, fs);
    gl.link_program(program);
    assert!(
        gl.get_program_link_status(program),
        "Link error: {}",
        gl.get_program_info_log(program)
    );
    gl.detach_shader(program, vs);
    gl.detach_shader(program, fs);
    gl.delete_shader(vs);
    gl.delete_shader(fs);
    program
}
