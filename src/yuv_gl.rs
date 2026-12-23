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
void main() {
    float y = max(texture(u_tex_y, v_uv).r - 0.0627451, 0.0) * 1.16438356;
    float u = texture(u_tex_u, v_uv).r - 0.5019608;
    float v = texture(u_tex_v, v_uv).r - 0.5019608;
    vec3 rgb = vec3(
        y + 1.5960268 * v,
        y - 0.3917623 * u - 0.8129676 * v,
        y + 2.0172321 * u
    );
    frag_color = vec4(clamp(rgb, 0.0, 1.0), 1.0);
}
"#;

pub struct YuvGlRenderer {
    program: glow::Program,
    vao: glow::VertexArray,
    tex_y: glow::Texture,
    tex_u: glow::Texture,
    tex_v: glow::Texture,
    loc_y: Option<glow::UniformLocation>,
    loc_u: Option<glow::UniformLocation>,
    loc_v: Option<glow::UniformLocation>,
    alloc_w: usize,
    alloc_h: usize,
    uploaded_fid: u64,
}

impl YuvGlRenderer {
    pub fn new(gl: &glow::Context) -> Self {
        unsafe {
            let program = compile_program(gl, VERT_SRC, FRAG_SRC);
            let vao = gl.create_vertex_array().expect("create VAO");
            let tex_y = create_r8_tex(gl);
            let tex_u = create_r8_tex(gl);
            let tex_v = create_r8_tex(gl);
            let loc_y = gl.get_uniform_location(program, "u_tex_y");
            let loc_u = gl.get_uniform_location(program, "u_tex_u");
            let loc_v = gl.get_uniform_location(program, "u_tex_v");
            Self {
                program,
                vao,
                tex_y,
                tex_u,
                tex_v,
                loc_y,
                loc_u,
                loc_v,
                alloc_w: 0,
                alloc_h: 0,
                uploaded_fid: 0,
            }
        }
    }

    /// Zero-allocation GPU YUV420 upload + BT.601 shader draw (< 0.5 ms total!).
    pub fn paint(&mut self, gl: &glow::Context, video: &Arc<VideoHub>) {
        let mut uploaded = false;
        video.with_latest_yuv(self.uploaded_fid, |fid, w, h, ys, us, vs, y, u, v| {
            let uw = (w + 1) >> 1;
            let uh = (h + 1) >> 1;
            let resized = w != self.alloc_w || h != self.alloc_h;
            unsafe {
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);

                // Y plane (full res)
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_y));
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, ys as i32);
                upload_r8(gl, w as i32, h as i32, y, resized);

                // U plane (half res)
                gl.active_texture(glow::TEXTURE1);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_u));
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, us as i32);
                upload_r8(gl, uw as i32, uh as i32, u, resized);

                // V plane (half res)
                gl.active_texture(glow::TEXTURE2);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_v));
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, vs as i32);
                upload_r8(gl, uw as i32, uh as i32, v, resized);

                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            }
            self.alloc_w = w;
            self.alloc_h = h;
            self.uploaded_fid = fid;
            uploaded = true;
        });

        if self.alloc_w == 0 || self.alloc_h == 0 {
            return;
        }

        unsafe {
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));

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

            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_v));
            if let Some(ref loc) = self.loc_v {
                gl.uniform_1_i32(Some(loc), 2);
            }

            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

            // Clean GL state restore for egui's overlays
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.enable(glow::BLEND);
        }
        let _ = uploaded;
    }

    pub fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_vertex_array(self.vao);
            gl.delete_texture(self.tex_y);
            gl.delete_texture(self.tex_u);
            gl.delete_texture(self.tex_v);
        }
    }
}

unsafe fn create_r8_tex(gl: &glow::Context) -> glow::Texture {
    let tex = gl.create_texture().expect("create GL texture");
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
    tex
}

unsafe fn upload_r8(gl: &glow::Context, w: i32, h: i32, data: &[u8], alloc: bool) {
    if alloc {
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::R8 as i32,
            w,
            h,
            0,
            glow::RED,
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
            glow::RED,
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
