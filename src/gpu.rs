//! GPU rendering: EGL context bound to a Wayland surface.
//!
//! The screenshot, zoom/pan and spotlight are drawn by a single fullscreen
//! triangle shader. Annotation paths are drawn on top as anti-aliased
//! triangle strips streamed into a vertex buffer each frame.

use std::ffi::c_void;

use glow::HasContext;
use khronos_egl as egl;
use wayland_client::{Proxy, protocol::wl_surface::WlSurface};
use wayland_egl::WlEglSurface;

const VERT_SRC: &str = include_str!("shaders/highlight.vert");
const FRAG_SRC: &str = include_str!("shaders/highlight.frag");
const PATH_VERT_SRC: &str = include_str!("shaders/path.vert");
const PATH_FRAG_SRC: &str = include_str!("shaders/path.frag");

pub struct RenderParams<'a> {
    pub surface_size: (u32, u32),
    pub pan: (f32, f32),
    pub zoom: f32,
    pub mouse: (f32, f32),
    pub spotlight: bool,
    pub background: [f32; 4],
    pub spotlight_radius: f32,
    pub spotlight_feather: f32,
    pub spotlight_floor: f32,
    /// Interleaved triangle-strip vertices per stroke: `[x, y, side, ...]`,
    /// with `side = ±1` flagging the two edges of the stroke. Empty or
    /// fewer than 4 vertices is a no-op.
    pub path_strokes: &'a [&'a [f32]],
    pub line_color: [f32; 4],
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
    path_vao: glow::VertexArray,
    path_vbo: glow::Buffer,
    texture: Option<glow::Texture>,
    tex_w: u32,
    tex_h: u32,
    layout: TexLayout,

    u_surface_size: glow::UniformLocation,
    u_has_tex: glow::UniformLocation,
    u_tex_size: glow::UniformLocation,
    u_pan: glow::UniformLocation,
    u_zoom: glow::UniformLocation,
    u_mouse: glow::UniformLocation,
    u_spotlight: glow::UniformLocation,
    u_spotlight_radius: glow::UniformLocation,
    u_spotlight_feather: glow::UniformLocation,
    u_spotlight_floor: glow::UniformLocation,
    u_swap_rb: glow::UniformLocation,
    u_flip_y: glow::UniformLocation,
    u_bg: glow::UniformLocation,

    u_path_surface_size: glow::UniformLocation,
    u_path_color: glow::UniformLocation,
}

impl Renderer {
    pub fn new(
        wl_display_ptr: *mut c_void,
        surface: &WlSurface,
        width: u32,
        height: u32,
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
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(vao));
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(Some(&locs.u_tex), 0);
        }

        let (path_program, path_locs) = build_path_program(&gl)?;
        let path_vao = unsafe {
            gl.create_vertex_array()
                .map_err(|e| format!("create path vertex array: {e}"))?
        };
        let path_vbo = unsafe {
            gl.create_buffer()
                .map_err(|e| format!("create path buffer: {e}"))?
        };
        unsafe {
            // Stroke vertices are interleaved (x, y, side): 3 floats / 12 bytes
            // per vertex. Position in location 0, signed side in location 1.
            gl.bind_vertex_array(Some(path_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(path_vbo));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 12, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 1, glow::FLOAT, false, 12, 8);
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
            path_vao,
            path_vbo,
            texture: None,
            tex_w: 0,
            tex_h: 0,
            u_surface_size: locs.u_surface_size,
            u_has_tex: locs.u_has_tex,
            u_tex_size: locs.u_tex_size,
            u_pan: locs.u_pan,
            u_zoom: locs.u_zoom,
            u_mouse: locs.u_mouse,
            u_spotlight: locs.u_spotlight,
            u_spotlight_radius: locs.u_spotlight_radius,
            u_spotlight_feather: locs.u_spotlight_feather,
            u_spotlight_floor: locs.u_spotlight_floor,
            u_swap_rb: locs.u_swap_rb,
            u_flip_y: locs.u_flip_y,
            u_bg: locs.u_bg,
            u_path_surface_size: path_locs.u_surface_size,
            u_path_color: path_locs.u_color,
            layout: TexLayout::default(),
        })
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.wl_egl.resize(width as i32, height as i32, 0, 0);
    }

    /// Upload (or replace) the screenshot texture. Bytes are uploaded as
    /// 4-byte-per-pixel RGBA; channel order and Y orientation are taken from
    /// `layout` and applied in the shader.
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
            self.texture = Some(tex);
            self.tex_w = width;
            self.tex_h = height;
            self.layout = layout;
        }
        Ok(())
    }

    pub fn render(&self, p: &RenderParams<'_>) {
        unsafe {
            self.gl
                .viewport(0, 0, p.surface_size.0 as i32, p.surface_size.1 as i32);
            self.gl.use_program(Some(self.program));
            self.gl.bind_vertex_array(Some(self.vao));
            if let Some(tex) = self.texture {
                self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            }
            self.gl.uniform_1_f32(
                Some(&self.u_has_tex),
                if self.texture.is_some() { 1.0 } else { 0.0 },
            );
            self.gl.uniform_2_f32(
                Some(&self.u_surface_size),
                p.surface_size.0 as f32,
                p.surface_size.1 as f32,
            );
            self.gl.uniform_2_f32(
                Some(&self.u_tex_size),
                self.tex_w.max(1) as f32,
                self.tex_h.max(1) as f32,
            );
            self.gl.uniform_2_f32(Some(&self.u_pan), p.pan.0, p.pan.1);
            self.gl.uniform_1_f32(Some(&self.u_zoom), p.zoom);
            self.gl
                .uniform_2_f32(Some(&self.u_mouse), p.mouse.0, p.mouse.1);
            self.gl
                .uniform_1_f32(Some(&self.u_spotlight), if p.spotlight { 1.0 } else { 0.0 });
            self.gl
                .uniform_1_f32(Some(&self.u_spotlight_radius), p.spotlight_radius);
            self.gl
                .uniform_1_f32(Some(&self.u_spotlight_feather), p.spotlight_feather);
            self.gl
                .uniform_1_f32(Some(&self.u_spotlight_floor), p.spotlight_floor);
            self.gl.uniform_1_f32(
                Some(&self.u_swap_rb),
                if self.layout.swap_rb { 1.0 } else { 0.0 },
            );
            self.gl.uniform_1_f32(
                Some(&self.u_flip_y),
                if self.layout.flip_y { 1.0 } else { 0.0 },
            );
            self.gl.uniform_4_f32(
                Some(&self.u_bg),
                p.background[0],
                p.background[1],
                p.background[2],
                p.background[3],
            );
            self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }

        self.render_paths(p);

        if let Err(e) = self.egl.swap_buffers(self.display, self.egl_surface) {
            eprintln!("eglSwapBuffers failed: {e:?}");
        }
    }

    fn render_paths(&self, p: &RenderParams<'_>) {
        // 3 floats / vertex, triangle-strip needs >= 4 vertices (12 floats).
        if p.path_strokes.iter().all(|stroke| stroke.len() < 12) {
            return;
        }

        unsafe {
            self.gl.use_program(Some(self.path_program));
            self.gl.bind_vertex_array(Some(self.path_vao));
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.path_vbo));
            self.gl.uniform_2_f32(
                Some(&self.u_path_surface_size),
                p.surface_size.0 as f32,
                p.surface_size.1 as f32,
            );
            self.gl.uniform_4_f32(
                Some(&self.u_path_color),
                p.line_color[0],
                p.line_color[1],
                p.line_color[2],
                p.line_color[3],
            );
            self.gl.enable(glow::BLEND);
            // Premultiplied "over"; see path.frag.
            self.gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);

            for &stroke in p.path_strokes {
                let vertex_count = stroke.len() / 3;
                if vertex_count < 4 {
                    continue;
                }

                let bytes = std::slice::from_raw_parts(
                    stroke.as_ptr() as *const u8,
                    std::mem::size_of_val(stroke),
                );
                self.gl
                    .buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
                self.gl
                    .draw_arrays(glow::TRIANGLE_STRIP, 0, vertex_count as i32);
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
            self.gl.delete_buffer(self.path_vbo);
            self.gl.delete_vertex_array(self.path_vao);
            self.gl.delete_program(self.path_program);
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_program(self.program);
        }
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_surface(self.display, self.egl_surface);
        let _ = self.egl.destroy_context(self.display, self.context);
    }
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
    u_spotlight_radius: glow::UniformLocation,
    u_spotlight_feather: glow::UniformLocation,
    u_spotlight_floor: glow::UniformLocation,
    u_swap_rb: glow::UniformLocation,
    u_flip_y: glow::UniformLocation,
    u_bg: glow::UniformLocation,
}

struct PathLocs {
    u_surface_size: glow::UniformLocation,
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
        u_spotlight_radius: get("u_spotlight_radius")?,
        u_spotlight_feather: get("u_spotlight_feather")?,
        u_spotlight_floor: get("u_spotlight_floor")?,
        u_swap_rb: get("u_swap_rb")?,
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
            u_surface_size: get("u_surface_size")?,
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
