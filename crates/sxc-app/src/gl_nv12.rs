use eframe::egui;
use eframe::glow::{self, HasContext};
use std::collections::HashMap;
use std::sync::Arc;
use sxc_session::ViewerFrame;
use tracing::warn;

const NV12_VS_SRC: &str = r#"#version 330 core
out vec2 v_uv;
void main() {
    vec2 uv = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_uv = uv;
    gl_Position = vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}
"#;

const NV12_FS_SRC: &str = r#"#version 330 core
in vec2 v_uv;
out vec4 frag_color;
uniform sampler2D u_tex_y;
uniform sampler2D u_tex_uv;

void main() {
    float y = texture(u_tex_y, v_uv).r;
    vec2 uv = texture(u_tex_uv, v_uv).rg;

    float c = max(y - 16.0 / 255.0, 0.0);
    float d = uv.x - 128.0 / 255.0;
    float e = uv.y - 128.0 / 255.0;

    float r = clamp(1.16438 * c + 1.59603 * e, 0.0, 1.0);
    float g = clamp(1.16438 * c - 0.39176 * d - 0.81297 * e, 0.0, 1.0);
    float b = clamp(1.16438 * c + 2.01723 * d, 0.0, 1.0);
    frag_color = vec4(r, g, b, 1.0);
}
"#;

/// Computes an aspect-ratio-preserving centered rectangle inside `canvas_rect`.
pub fn fit_video_rect(canvas_rect: egui::Rect, video_w: u32, video_h: u32) -> egui::Rect {
    let vw = (video_w.max(2)) as f32;
    let vh = (video_h.max(2)) as f32;
    let scale = (canvas_rect.width() / vw)
        .min(canvas_rect.height() / vh)
        .max(0.05);
    let draw_size = egui::Vec2::new(vw * scale, vh * scale);
    egui::Rect::from_center_size(canvas_rect.center(), draw_size)
}

struct GlProgramState {
    program: glow::Program,
    vao: glow::VertexArray,
    u_tex_y: Option<glow::UniformLocation>,
    u_tex_uv: Option<glow::UniformLocation>,
}

struct TabNv12State {
    pending: Option<Arc<ViewerFrame>>,
    tex_y: Option<glow::Texture>,
    tex_uv: Option<glow::Texture>,
    tex_dims: (u32, u32),
    frame_dims: Option<(u32, u32)>,
}

impl TabNv12State {
    fn new() -> Self {
        Self {
            pending: None,
            tex_y: None,
            tex_uv: None,
            tex_dims: (0, 0),
            frame_dims: None,
        }
    }
}

/// Direct GPU OpenGL NV12 renderer for `eframe::glow`:
/// uploads compact Y (`R8`) + interleaved UV (`RG8`) textures per tab and performs
/// BT.601 studio-range NV12 -> RGB conversion directly inside a GLSL fragment shader.
pub struct GlNv12Renderer {
    program: Option<GlProgramState>,
    init_failed: bool,
    tabs: HashMap<u64, TabNv12State>,
    stale_tabs: Vec<TabNv12State>,
}

impl Default for GlNv12Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl GlNv12Renderer {
    pub fn new() -> Self {
        Self {
            program: None,
            init_failed: false,
            tabs: HashMap::new(),
            stale_tabs: Vec::new(),
        }
    }

    pub fn is_failed(&self) -> bool {
        self.init_failed
    }

    pub fn submit_frame(&mut self, tab_id: u64, frame: Arc<ViewerFrame>) {
        if frame.width < 2 || frame.height < 2 {
            return;
        }
        let state = self.tabs.entry(tab_id).or_insert_with(TabNv12State::new);
        state.frame_dims = Some((frame.width, frame.height));
        state.pending = Some(frame);
    }

    pub fn frame_dims(&self, tab_id: u64) -> Option<(u32, u32)> {
        self.tabs.get(&tab_id).and_then(|s| s.frame_dims)
    }

    pub fn mark_tab_removed(&mut self, tab_id: u64) {
        if let Some(mut state) = self.tabs.remove(&tab_id) {
            state.pending = None;
            state.frame_dims = None;
            if state.tex_y.is_some() || state.tex_uv.is_some() {
                self.stale_tabs.push(state);
            }
        }
    }

    pub fn clear_all_tabs(&mut self) {
        let keys: Vec<u64> = self.tabs.keys().copied().collect();
        for id in keys {
            self.mark_tab_removed(id);
        }
    }

    fn flush_stale_textures(&mut self, gl: &glow::Context) {
        for mut st in self.stale_tabs.drain(..) {
            unsafe {
                if let Some(ty) = st.tex_y.take() {
                    gl.delete_texture(ty);
                }
                if let Some(tuv) = st.tex_uv.take() {
                    gl.delete_texture(tuv);
                }
            }
        }
    }

    fn ensure_program(&mut self, gl: &glow::Context) -> bool {
        if self.init_failed {
            return false;
        }
        if self.program.is_some() {
            return true;
        }
        match Self::compile_gl_program(gl) {
            Ok(prog) => {
                self.program = Some(prog);
                true
            }
            Err(err) => {
                warn!("GL NV12 shader unavailable, falling back to CPU RGBA upload: {err}");
                self.init_failed = true;
                false
            }
        }
    }

    fn compile_gl_program(gl: &glow::Context) -> Result<GlProgramState, String> {
        unsafe {
            let vs = gl.create_shader(glow::VERTEX_SHADER)?;
            gl.shader_source(vs, NV12_VS_SRC);
            gl.compile_shader(vs);
            if !gl.get_shader_compile_status(vs) {
                let log = gl.get_shader_info_log(vs);
                gl.delete_shader(vs);
                return Err(format!("Vertex shader error: {log}"));
            }

            let fs = gl.create_shader(glow::FRAGMENT_SHADER)?;
            gl.shader_source(fs, NV12_FS_SRC);
            gl.compile_shader(fs);
            if !gl.get_shader_compile_status(fs) {
                let log = gl.get_shader_info_log(fs);
                gl.delete_shader(vs);
                gl.delete_shader(fs);
                return Err(format!("Fragment shader error: {log}"));
            }

            let program = gl.create_program()?;
            gl.attach_shader(program, vs);
            gl.attach_shader(program, fs);
            gl.link_program(program);
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            if !gl.get_program_link_status(program) {
                let log = gl.get_program_info_log(program);
                gl.delete_program(program);
                return Err(format!("Program link error: {log}"));
            }

            let vao = gl.create_vertex_array()?;
            let u_tex_y = gl.get_uniform_location(program, "u_tex_y");
            let u_tex_uv = gl.get_uniform_location(program, "u_tex_uv");

            Ok(GlProgramState {
                program,
                vao,
                u_tex_y,
                u_tex_uv,
            })
        }
    }

    pub fn paint_tab(&mut self, gl: &glow::Context, tab_id: u64) {
        self.flush_stale_textures(gl);
        if !self.ensure_program(gl) {
            return;
        }
        let Some(tab) = self.tabs.get_mut(&tab_id) else {
            return;
        };

        if let Some(frame) = tab.pending.take() {
            let w = (frame.width & !1).max(2);
            let h = (frame.height & !1).max(2);
            let y_expected = (w as usize) * (h as usize);
            let uv_expected = y_expected / 2;
            if frame.y_plane.len() >= y_expected && frame.uv_plane.len() >= uv_expected {
                unsafe {
                    if tab.tex_y.is_none() {
                        tab.tex_y = gl.create_texture().ok();
                    }
                    if tab.tex_uv.is_none() {
                        tab.tex_uv = gl.create_texture().ok();
                    }

                    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);

                    let resize = tab.tex_dims != (w, h);
                    if let (Some(tex_y), Some(tex_uv)) = (tab.tex_y, tab.tex_uv) {
                        gl.bind_texture(glow::TEXTURE_2D, Some(tex_y));
                        if resize {
                            Self::configure_linear_clamp(gl);
                            gl.tex_image_2d(
                                glow::TEXTURE_2D,
                                0,
                                glow::R8 as i32,
                                w as i32,
                                h as i32,
                                0,
                                glow::RED,
                                glow::UNSIGNED_BYTE,
                                glow::PixelUnpackData::Slice(Some(&frame.y_plane[..y_expected])),
                            );
                        } else {
                            gl.tex_sub_image_2d(
                                glow::TEXTURE_2D,
                                0,
                                0,
                                0,
                                w as i32,
                                h as i32,
                                glow::RED,
                                glow::UNSIGNED_BYTE,
                                glow::PixelUnpackData::Slice(Some(&frame.y_plane[..y_expected])),
                            );
                        }

                        gl.bind_texture(glow::TEXTURE_2D, Some(tex_uv));
                        if resize {
                            Self::configure_linear_clamp(gl);
                            gl.tex_image_2d(
                                glow::TEXTURE_2D,
                                0,
                                glow::RG8 as i32,
                                (w / 2) as i32,
                                (h / 2) as i32,
                                0,
                                glow::RG,
                                glow::UNSIGNED_BYTE,
                                glow::PixelUnpackData::Slice(Some(&frame.uv_plane[..uv_expected])),
                            );
                        } else {
                            gl.tex_sub_image_2d(
                                glow::TEXTURE_2D,
                                0,
                                0,
                                0,
                                (w / 2) as i32,
                                (h / 2) as i32,
                                glow::RG,
                                glow::UNSIGNED_BYTE,
                                glow::PixelUnpackData::Slice(Some(&frame.uv_plane[..uv_expected])),
                            );
                        }

                        tab.tex_dims = (w, h);
                    }
                }
            }
        }

        let (Some(tex_y), Some(tex_uv), Some(prog)) = (tab.tex_y, tab.tex_uv, self.program.as_ref())
        else {
            return;
        };

        unsafe {
            gl.disable(glow::BLEND);
            gl.use_program(Some(prog.program));
            gl.bind_vertex_array(Some(prog.vao));

            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex_y));
            gl.uniform_1_i32(prog.u_tex_y.as_ref(), 0);

            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex_uv));
            gl.uniform_1_i32(prog.u_tex_uv.as_ref(), 1);

            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
        }
    }

    unsafe fn configure_linear_clamp(gl: &glow::Context) {
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
    }

    pub fn destroy(&mut self, gl: &glow::Context) {
        self.clear_all_tabs();
        self.flush_stale_textures(gl);
        if let Some(prog) = self.program.take() {
            unsafe {
                gl.delete_vertex_array(prog.vao);
                gl.delete_program(prog.program);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_video_rect_preserves_aspect_ratio_and_centers() {
        let canvas = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1000.0, 500.0));
        // 16:9 inside 2:1 canvas -> height-limited, centered horizontally
        let r = fit_video_rect(canvas, 1920, 1080);
        assert!((r.height() - 500.0).abs() < 0.5);
        assert!((r.width() - (500.0 * 16.0 / 9.0)).abs() < 1.0);
        assert!((r.center().x - 500.0).abs() < 0.5);
    }

    #[test]
    fn nv12_renderer_tracks_tab_frames_and_marks_removals() {
        let mut r = GlNv12Renderer::new();
        assert!(!r.is_failed());
        let frame = Arc::new(ViewerFrame {
            seq: 1,
            y_plane: vec![128; 640 * 360],
            uv_plane: vec![128; 640 * 360 / 2],
            width: 640,
            height: 360,
            timestamp_us: 0,
        });
        r.submit_frame(7, frame);
        assert_eq!(r.frame_dims(7), Some((640, 360)));
        r.mark_tab_removed(7);
        assert_eq!(r.frame_dims(7), None);
    }
}
