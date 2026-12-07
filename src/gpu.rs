//! GPU rendering: EGL context bound to a Wayland surface.
//!
//! The screenshot, zoom/pan and spotlight are drawn by a single fullscreen
//! triangle shader. Annotation paths are tessellated once in source space into
//! persistent GPU buffers and transformed by zoom/pan/half-width in the vertex
//! shader.

use std::ffi::c_void;

use glow::HasContext;
use khronos_egl as egl;
use wayland_client::{Proxy, protocol::wl_surface::WlSurface};
use wayland_egl::WlEglSurface;

use crate::stroke::STROKE_FLOATS_PER_VERTEX;

const VERT_SRC: &str = include_str!("shaders/highlight.vert");
const FRAG_SRC: &str = include_str!("shaders/highlight.frag");
const PATH_VERT_SRC: &str = include_str!("shaders/path.vert");
const PATH_FRAG_SRC: &str = include_str!("shaders/path.frag");

/// Immutable visual style configured from CLI options at startup.
#[derive(Clone, Copy)]
pub struct StaticStyle {
    pub background: [f32; 4],
    pub line_color: [f32; 4],
    pub spotlight_floor: f32,
}

pub struct RenderParams<'a> {
    pub surface_size: (u32, u32),
    pub pan: (f32, f32),
    pub zoom: f32,
    pub mouse: (f32, f32),
    pub spotlight: bool,
    pub spotlight_radius: f32,
    pub spotlight_feather: f32,
    pub path_half_width: f32,
    /// `(first_vertex, vertex_count)` ranges inside the committed stroke VBO.
    pub committed_ranges: &'a [(i32, i32)],
    /// Vertex count in the active (currently being drawn) stroke VBO.
    pub active_vertex_count: i32,
}

/// How the captured pixels differ from plain top-down RGBA.
#[derive(Default, Clone, Copy)]
pub struct TexLayout {
    /// The bytes are BGRA-ordered (e.g. little-endian Xrgb8888).
    pub swap_rb: bool,
    /// Rows are stored bottom-up (wlr-screencopy's `y_invert` flag).
    pub flip_y: bool,
}

pub struct Renderer {
    egl: egl::Instance<egl::Static>,
    display: egl::Display,
    context: egl::Context,
    egl_surface: egl::Surface,
    // Must outlive `egl_surface`; `Drop` destroys that surface before the
    // fields are dropped.
    wl_egl: WlEglSurface,

    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    path_program: glow::Program,
    committed_vao: glow::VertexArray,
    committed_vbo: glow::Buffer,
    committed_vbo_cap_floats: usize,
    active_vao: glow::VertexArray,
    active_vbo: glow::Buffer,
    texture: Option<glow::Texture>,

    surface_size: (u32, u32),
    highlight_size_dirty: bool,
    path_size_dirty: bool,
    spotlight_rf: Option<(f32, f32)>,

    u_surface_size: glow::UniformLocation,
    u_has_tex: glow::UniformLocation,
    u_tex_size: glow::UniformLocation,
    u_pan: glow::UniformLocation,
    u_zoom: glow::UniformLocation,
    u_mouse: glow::UniformLocation,
    u_spotlight: glow::UniformLocation,
    u_spotlight_geom: glow::UniformLocation,
    u_spotlight_r_over_f: glow::UniformLocation,
    u_flip_y: glow::UniformLocation,

    u_path_ndc_scale: glow::UniformLocation,
    u_path_pan: glow::UniformLocation,
    u_path_zoom: glow::UniformLocation,
    u_path_half_width: glow::UniformLocation,
}

impl Renderer {
    pub fn new(
        wl_display_ptr: *mut c_void,
        surface: &WlSurface,
        width: u32,
        height: u32,
        style: StaticStyle,
    ) -> Result<Self, String> {
        let egl = egl::Instance::new(egl::Static);

        let display = unsafe { egl.get_display(wl_display_ptr) }
            .ok_or_else(|| "eglGetDisplay returned null".to_string())?;
        egl.initialize(display)
            .map_err(|e| format!("eglInitialize: {e:?}"))?;
        egl.bind_api(egl::OPENGL_ES_API)
            .map_err(|e| format!("eglBindAPI: {e:?}"))?;

        let config_attribs = [
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::ALPHA_SIZE,
            8,
            egl::NONE,
        ];
        let config = egl
            .choose_first_config(display, &config_attribs)
            .map_err(|e| format!("eglChooseConfig: {e:?}"))?
            .ok_or_else(|| "no matching EGL config".to_string())?;

        let context_attribs = [
            egl::CONTEXT_MAJOR_VERSION,
            3,
            egl::CONTEXT_MINOR_VERSION,
            0,
            egl::NONE,
        ];
        let context = egl
            .create_context(display, config, None, &context_attribs)
            .map_err(|e| format!("eglCreateContext: {e:?}"))?;

        let wl_egl = WlEglSurface::new(surface.id(), width as i32, height as i32)
            .map_err(|e| format!("WlEglSurface::new: {e:?}"))?;

        let egl_surface = unsafe {
            egl.create_window_surface(display, config, wl_egl.ptr() as *mut c_void, None)
        }
        .map_err(|e| format!("eglCreateWindowSurface: {e:?}"))?;

        egl.make_current(display, Some(egl_surface), Some(egl_surface), Some(context))
            .map_err(|e| format!("eglMakeCurrent: {e:?}"))?;

        // Render to display VSync (1 = swap with each refresh).
        let _ = egl.swap_interval(display, 1);

        let gl = unsafe {
            glow::Context::from_loader_function(|name| match egl.get_proc_address(name) {
                Some(f) => f as *const _,
                None => std::ptr::null(),
            })
        };

        let (program, locs) = build_program(&gl)?;
        let vao = unsafe {
            gl.create_vertex_array()
                .map_err(|e| format!("create_vertex_array: {e}"))?
        };
        unsafe {
            gl.viewport(0, 0, width as i32, height as i32);
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(vao));
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(Some(&locs.u_tex), 0);
            gl.uniform_1_f32(Some(&locs.u_has_tex), 0.0);
            gl.uniform_2_f32(Some(&locs.u_tex_size), 1.0, 1.0);
            gl.uniform_1_f32(Some(&locs.u_flip_y), 0.0);
            gl.uniform_2_f32(Some(&locs.u_surface_size), width as f32, height as f32);
            gl.uniform_4_f32(
                Some(&locs.u_bg),
                style.background[0],
                style.background[1],
                style.background[2],
                style.background[3],
            );
            gl.uniform_1_f32(Some(&locs.u_spotlight_floor), style.spotlight_floor);
            gl.uniform_3_f32(
                Some(&locs.u_spotlight_outside_tint),
                style.spotlight_floor * 0.956,
                style.spotlight_floor * 0.9835,
                style.spotlight_floor * 1.0385,
            );
            // Premultiplied "over" for strokes; see path.frag.
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
        }

        let (path_program, path_locs) = build_path_program(&gl)?;
        let (committed_vao, committed_vbo) = create_stroke_vao(&gl)?;
        let (active_vao, active_vbo) = create_stroke_vao(&gl)?;
        unsafe {
            gl.use_program(Some(path_program));
            let a = style.line_color[3];
            gl.uniform_4_f32(
                Some(&path_locs.u_color),
                style.line_color[0] * a,
                style.line_color[1] * a,
                style.line_color[2] * a,
                a,
            );
            gl.uniform_2_f32(
                Some(&path_locs.u_ndc_scale),
                2.0 / width.max(1) as f32,
                2.0 / height.max(1) as f32,
            );
            gl.bind_vertex_array(Some(vao));
        }

        Ok(Renderer {
            egl,
            display,
            context,
            egl_surface,
            wl_egl,
            gl,
            program,
            vao,
            path_program,
            committed_vao,
            committed_vbo,
            committed_vbo_cap_floats: 0,
            active_vao,
            active_vbo,
            texture: None,
            surface_size: (width, height),
            highlight_size_dirty: false,
            path_size_dirty: false,
            spotlight_rf: None,
            u_surface_size: locs.u_surface_size,
            u_has_tex: locs.u_has_tex,
            u_tex_size: locs.u_tex_size,
            u_pan: locs.u_pan,
            u_zoom: locs.u_zoom,
            u_mouse: locs.u_mouse,
            u_spotlight: locs.u_spotlight,
            u_spotlight_geom: locs.u_spotlight_geom,
            u_spotlight_r_over_f: locs.u_spotlight_r_over_f,
            u_flip_y: locs.u_flip_y,
            u_path_ndc_scale: path_locs.u_ndc_scale,
            u_path_pan: path_locs.u_pan,
            u_path_zoom: path_locs.u_zoom,
            u_path_half_width: path_locs.u_half_width,
        })
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.wl_egl.resize(width as i32, height as i32, 0, 0);
    }

    /// Upload (or replace) the screenshot texture. Bytes are uploaded as
    /// 4-byte-per-pixel RGBA; channel order is handled via GLES 3.0 texture
    /// swizzle and Y orientation is applied in the vertex shader.
    pub fn upload_screenshot(
        &mut self,
        pixels: &[u8],
        width: u32,
        height: u32,
        stride_bytes: u32,
        layout: TexLayout,
    ) -> Result<(), String> {
        if !stride_bytes.is_multiple_of(4) {
            return Err(format!("expected 4-byte pixels, got stride {stride_bytes}"));
        }
        let min_len = (stride_bytes as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "texture buffer size overflow".to_string())?;
        if pixels.len() < min_len {
            return Err(format!(
                "texture buffer too small: {} < {min_len}",
                pixels.len()
            ));
        }

        unsafe {
            if let Some(t) = self.texture.take() {
                self.gl.delete_texture(t);
            }
            let tex = self
                .gl
                .create_texture()
                .map_err(|e| format!("create_texture: {e}"))?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            if layout.swap_rb {
                self.gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_SWIZZLE_R,
                    glow::BLUE as i32,
                );
                self.gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_SWIZZLE_B,
                    glow::RED as i32,
                );
            }
            // Screenshots are always opaque (Xrgb/Xbgr alpha is undefined).
            self.gl
                .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_SWIZZLE_A, glow::ONE as i32);
            // Stride in pixels (4 bytes per pixel) lets the compositor pad
            // rows; GLES3 supports UNPACK_ROW_LENGTH so we don't need to copy.
            let row_len_px = (stride_bytes / 4) as i32;
            self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, row_len_px);
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(pixels)),
            );
            self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);

            self.gl.use_program(Some(self.program));
            self.gl.uniform_1_f32(Some(&self.u_has_tex), 1.0);
            self.gl.uniform_2_f32(
                Some(&self.u_tex_size),
                width.max(1) as f32,
                height.max(1) as f32,
            );
            self.gl
                .uniform_1_f32(Some(&self.u_flip_y), if layout.flip_y { 1.0 } else { 0.0 });
            self.texture = Some(tex);
        }
        Ok(())
    }

    /// Upload newly appended or replaced committed stroke vertices to the GPU.
    /// `dirty_from` is the float index from which GPU memory may be stale.
    pub fn sync_committed_paths(&mut self, vertices: &[f32], dirty_from: usize) {
        if vertices.is_empty() {
            return;
        }
        let dirty_from = dirty_from.min(vertices.len());
        let needs_grow = vertices.len() > self.committed_vbo_cap_floats;
        if !needs_grow && dirty_from >= vertices.len() {
            return;
        }

        unsafe {
            self.gl
                .bind_buffer(glow::ARRAY_BUFFER, Some(self.committed_vbo));
            if needs_grow {
                let new_cap = vertices
                    .len()
                    .checked_next_power_of_two()
                    .unwrap_or(vertices.len())
                    .max(self.committed_vbo_cap_floats.saturating_mul(2))
                    .max(4096);
                let Ok(cap_bytes) =
                    i32::try_from(new_cap.saturating_mul(std::mem::size_of::<f32>()))
                else {
                    return;
                };
                self.gl
                    .buffer_data_size(glow::ARRAY_BUFFER, cap_bytes, glow::DYNAMIC_DRAW);
                self.gl.buffer_sub_data_u8_slice(
                    glow::ARRAY_BUFFER,
                    0,
                    f32_slice_as_bytes(vertices),
                );
                self.committed_vbo_cap_floats = new_cap;
            } else {
                let slice = &vertices[dirty_from..];
                let Ok(byte_offset) =
                    i32::try_from(dirty_from.saturating_mul(std::mem::size_of::<f32>()))
                else {
                    return;
                };
                self.gl.buffer_sub_data_u8_slice(
                    glow::ARRAY_BUFFER,
                    byte_offset,
                    f32_slice_as_bytes(slice),
                );
            }
        }
    }

    /// Stream the currently-drawn stroke into the dedicated active VBO.
    pub fn upload_active_path(&mut self, vertices: &[f32]) {
        if vertices.len() < 4 * STROKE_FLOATS_PER_VERTEX {
            return;
        }
        unsafe {
            self.gl
                .bind_buffer(glow::ARRAY_BUFFER, Some(self.active_vbo));
            self.gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                f32_slice_as_bytes(vertices),
                glow::STREAM_DRAW,
            );
        }
    }

    pub fn render(&mut self, p: &RenderParams<'_>) {
        unsafe {
            if p.surface_size != self.surface_size {
                self.surface_size = p.surface_size;
                self.gl
                    .viewport(0, 0, p.surface_size.0 as i32, p.surface_size.1 as i32);
                self.highlight_size_dirty = true;
                self.path_size_dirty = true;
            }

            self.gl.use_program(Some(self.program));
            self.gl.bind_vertex_array(Some(self.vao));

            if self.highlight_size_dirty {
                self.gl.uniform_2_f32(
                    Some(&self.u_surface_size),
                    p.surface_size.0 as f32,
                    p.surface_size.1 as f32,
                );
                self.highlight_size_dirty = false;
            }
            self.gl.uniform_2_f32(Some(&self.u_pan), p.pan.0, p.pan.1);
            self.gl.uniform_1_f32(Some(&self.u_zoom), p.zoom);
            self.gl
                .uniform_1_f32(Some(&self.u_spotlight), if p.spotlight { 1.0 } else { 0.0 });
            if p.spotlight {
                self.gl
                    .uniform_2_f32(Some(&self.u_mouse), p.mouse.0, p.mouse.1);
                let rf = (p.spotlight_radius, p.spotlight_feather);
                if self.spotlight_rf != Some(rf) {
                    let r = p.spotlight_radius.max(1e-6);
                    let f = p.spotlight_feather.max(1.0);
                    let outer = r + f;
                    self.gl.uniform_4_f32(
                        Some(&self.u_spotlight_geom),
                        r * r,
                        outer * outer,
                        1.0 / r,
                        1.0 / f,
                    );
                    self.gl
                        .uniform_1_f32(Some(&self.u_spotlight_r_over_f), r / f);
                    self.spotlight_rf = Some(rf);
                }
            }
            self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }

        self.render_paths(p);

        if let Err(e) = self.egl.swap_buffers(self.display, self.egl_surface) {
            eprintln!("eglSwapBuffers failed: {e:?}");
        }
    }

    fn render_paths(&mut self, p: &RenderParams<'_>) {
        let has_committed = p.committed_ranges.iter().any(|&(_, count)| count >= 4);
        let has_active = p.active_vertex_count >= 4;
        if !has_committed && !has_active {
            return;
        }

        unsafe {
            self.gl.use_program(Some(self.path_program));
            if self.path_size_dirty {
                self.gl.uniform_2_f32(
                    Some(&self.u_path_ndc_scale),
                    2.0 / p.surface_size.0.max(1) as f32,
                    2.0 / p.surface_size.1.max(1) as f32,
                );
                self.path_size_dirty = false;
            }
            self.gl
                .uniform_2_f32(Some(&self.u_path_pan), p.pan.0, p.pan.1);
            self.gl.uniform_1_f32(Some(&self.u_path_zoom), p.zoom);
            self.gl
                .uniform_1_f32(Some(&self.u_path_half_width), p.path_half_width);
            self.gl.enable(glow::BLEND);

            if has_committed {
                self.gl.bind_vertex_array(Some(self.committed_vao));
                for &(start, count) in p.committed_ranges {
                    if count >= 4 {
                        self.gl.draw_arrays(glow::TRIANGLE_STRIP, start, count);
                    }
                }
            }
            if has_active {
                self.gl.bind_vertex_array(Some(self.active_vao));
                self.gl
                    .draw_arrays(glow::TRIANGLE_STRIP, 0, p.active_vertex_count);
            }

            self.gl.disable(glow::BLEND);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            if let Some(t) = self.texture.take() {
                self.gl.delete_texture(t);
            }
            self.gl.delete_buffer(self.active_vbo);
            self.gl.delete_vertex_array(self.active_vao);
            self.gl.delete_buffer(self.committed_vbo);
            self.gl.delete_vertex_array(self.committed_vao);
            self.gl.delete_program(self.path_program);
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_program(self.program);
        }
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_surface(self.display, self.egl_surface);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}

fn create_stroke_vao(gl: &glow::Context) -> Result<(glow::VertexArray, glow::Buffer), String> {
    let vao = unsafe {
        gl.create_vertex_array()
            .map_err(|e| format!("create path vertex array: {e}"))?
    };
    let vbo = unsafe {
        gl.create_buffer()
            .map_err(|e| format!("create path buffer: {e}"))?
    };
    let stride = (STROKE_FLOATS_PER_VERTEX * std::mem::size_of::<f32>()) as i32;
    unsafe {
        // Stroke vertices are interleaved (x, y, ox, oy, side): 5 floats / 20 bytes
        // per vertex. Source position at 0, unit miter offset at 1, side at 2.
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 8);
        gl.enable_vertex_attrib_array(2);
        gl.vertex_attrib_pointer_f32(2, 1, glow::FLOAT, false, stride, 16);
    }
    Ok((vao, vbo))
}

fn f32_slice_as_bytes(slice: &[f32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice)) }
}

struct UniformLocs {
    u_tex: glow::UniformLocation,
    u_has_tex: glow::UniformLocation,
    u_surface_size: glow::UniformLocation,
    u_tex_size: glow::UniformLocation,
    u_pan: glow::UniformLocation,
    u_zoom: glow::UniformLocation,
    u_mouse: glow::UniformLocation,
    u_spotlight: glow::UniformLocation,
    u_spotlight_geom: glow::UniformLocation,
    u_spotlight_r_over_f: glow::UniformLocation,
    u_spotlight_floor: glow::UniformLocation,
    u_spotlight_outside_tint: glow::UniformLocation,
    u_flip_y: glow::UniformLocation,
    u_bg: glow::UniformLocation,
}

struct PathLocs {
    u_ndc_scale: glow::UniformLocation,
    u_pan: glow::UniformLocation,
    u_zoom: glow::UniformLocation,
    u_half_width: glow::UniformLocation,
    u_color: glow::UniformLocation,
}

fn build_program(gl: &glow::Context) -> Result<(glow::Program, UniformLocs), String> {
    let program = link_program(gl, VERT_SRC, FRAG_SRC)?;
    let get = |name: &str| uniform_location(gl, program, name);

    let locs = UniformLocs {
        u_tex: get("u_tex")?,
        u_has_tex: get("u_has_tex")?,
        u_surface_size: get("u_surface_size")?,
        u_tex_size: get("u_tex_size")?,
        u_pan: get("u_pan")?,
        u_zoom: get("u_zoom")?,
        u_mouse: get("u_mouse")?,
        u_spotlight: get("u_spotlight")?,
        u_spotlight_geom: get("u_spotlight_geom")?,
        u_spotlight_r_over_f: get("u_spotlight_r_over_f")?,
        u_spotlight_floor: get("u_spotlight_floor")?,
        u_spotlight_outside_tint: get("u_spotlight_outside_tint")?,
        u_flip_y: get("u_flip_y")?,
        u_bg: get("u_bg")?,
    };
    Ok((program, locs))
}

fn build_path_program(gl: &glow::Context) -> Result<(glow::Program, PathLocs), String> {
    let program = link_program(gl, PATH_VERT_SRC, PATH_FRAG_SRC)?;
    let get = |name: &str| uniform_location(gl, program, name);
    Ok((
        program,
        PathLocs {
            u_ndc_scale: get("u_ndc_scale")?,
            u_pan: get("u_pan")?,
            u_zoom: get("u_zoom")?,
            u_half_width: get("u_half_width")?,
            u_color: get("u_color")?,
        },
    ))
}

fn uniform_location(
    gl: &glow::Context,
    program: glow::Program,
    name: &str,
) -> Result<glow::UniformLocation, String> {
    unsafe { gl.get_uniform_location(program, name) }
        .ok_or_else(|| format!("uniform '{name}' not found"))
}

fn link_program(
    gl: &glow::Context,
    vert_src: &str,
    frag_src: &str,
) -> Result<glow::Program, String> {
    unsafe {
        let program = gl
            .create_program()
            .map_err(|e| format!("create_program: {e}"))?;

        let vs = compile_shader(gl, glow::VERTEX_SHADER, vert_src)?;
        let fs = compile_shader(gl, glow::FRAGMENT_SHADER, frag_src)?;
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        gl.delete_shader(vs);
        gl.delete_shader(fs);

        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(format!("link program: {log}"));
        }

        Ok(program)
    }
}

fn compile_shader(gl: &glow::Context, kind: u32, src: &str) -> Result<glow::Shader, String> {
    unsafe {
        let s = gl
            .create_shader(kind)
            .map_err(|e| format!("create_shader: {e}"))?;
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            let log = gl.get_shader_info_log(s);
            gl.delete_shader(s);
            return Err(format!("compile shader: {log}"));
        }
        Ok(s)
    }
}
