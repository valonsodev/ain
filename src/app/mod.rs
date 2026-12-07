mod wayland;

use anyhow::{Context, Result};
use smithay_client_toolkit::{
    compositor::CompositorState,
    globals::GlobalData,
    output::OutputState,
    registry::RegistryState,
    seat::{SeatState, pointer::ThemedPointer},
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerSurface},
    },
    shm::{Shm, slot::SlotPool},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::{GlobalList, registry_queue_init},
    protocol::{wl_keyboard, wl_output, wl_shm},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use crate::{
    config::Config,
    filter::OneEuroFilter,
    gpu::{RenderParams, Renderer, StaticStyle, TexLayout},
    stroke::{STROKE_FLOATS_PER_VERTEX, StrokeTessellator},
};

// Mouse button codes from linux/input-event-codes.h.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

struct ViewState {
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    mouse_x: f64,
    mouse_y: f64,
    dragging: bool,
    drag_last_x: f64,
    drag_last_y: f64,
    mouse_known: bool,
    path_active: bool,
    // Raw points and tessellated source-space strip for the stroke currently
    // being drawn; both buffers are cleared and reused across strokes.
    active_points: Vec<(f64, f64)>,
    active_strip: Vec<f32>,
    active_dirty: bool,
    active_vbo_synced: bool,
    // Contiguous source-space vertices for all finished strokes, with
    // `(first_vertex, vertex_count)` ranges. Entries past `committed_visible`
    // form the redo stack so undo/redo are O(1) with zero re-tessellation and
    // zero GPU uploads.
    committed_vertices: Vec<f32>,
    committed_ranges: Vec<(i32, i32)>,
    committed_visible: usize,
    committed_dirty_from: usize,
    tessellator: StrokeTessellator,
    ctrl_held: bool,
    shift_held: bool,
    stroke_filter: OneEuroFilter,
}

impl ViewState {
    fn new() -> Self {
        Self {
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            mouse_x: 0.0,
            mouse_y: 0.0,
            dragging: false,
            drag_last_x: 0.0,
            drag_last_y: 0.0,
            mouse_known: false,
            path_active: false,
            active_points: Vec::new(),
            active_strip: Vec::new(),
            active_dirty: false,
            active_vbo_synced: true,
            committed_vertices: Vec::new(),
            committed_ranges: Vec::new(),
            committed_visible: 0,
            committed_dirty_from: 0,
            tessellator: StrokeTessellator::default(),
            ctrl_held: false,
            shift_held: false,
            // Tuned for mouse drawing: aggressive smoothing when the cursor
            // is slow (kills jitter), loosens when moving fast (no lag).
            stroke_filter: OneEuroFilter::new(1.0, 0.05, 1.0),
        }
    }

    fn discard_redo(&mut self) {
        if self.committed_visible < self.committed_ranges.len() {
            self.committed_ranges.truncate(self.committed_visible);
            let kept_floats = self.committed_ranges.last().map_or(0, |&(start, count)| {
                (start + count) as usize * STROKE_FLOATS_PER_VERTEX
            });
            self.committed_vertices.truncate(kept_floats);
            self.committed_dirty_from = self.committed_dirty_from.min(kept_floats);
        }
    }

    fn begin_path(&mut self) {
        self.discard_redo();
        self.path_active = true;
        self.active_points.clear();
        self.active_strip.clear();
        self.active_dirty = false;
        self.active_vbo_synced = true;
        self.stroke_filter.reset();
    }

    fn rebuild_active_strip_if_dirty(&mut self) {
        if self.active_dirty {
            self.tessellator
                .tessellate_into(&self.active_points, &mut self.active_strip);
            self.active_dirty = false;
            self.active_vbo_synced = false;
        }
    }

    /// Move the active stroke into the committed buffer. When `make_visible` is
    /// false (mid-stroke undo), the stroke is stored on the redo tail instead
    /// of advancing `committed_visible`.
    fn commit_active_path(&mut self, make_visible: bool) {
        self.path_active = false;
        if self.active_points.len() >= 2 {
            self.rebuild_active_strip_if_dirty();
            let start_vert = (self.committed_vertices.len() / STROKE_FLOATS_PER_VERTEX) as i32;
            let vert_count = (self.active_strip.len() / STROKE_FLOATS_PER_VERTEX) as i32;
            self.committed_vertices
                .extend_from_slice(&self.active_strip);
            self.committed_ranges.push((start_vert, vert_count));
            if make_visible {
                self.committed_visible = self.committed_ranges.len();
            }
        } else if !make_visible && !self.active_points.is_empty() {
            let end_vert = (self.committed_vertices.len() / STROKE_FLOATS_PER_VERTEX) as i32;
            self.committed_ranges.push((end_vert, 0));
        }
        self.active_points.clear();
        self.active_strip.clear();
        self.active_dirty = false;
        self.active_vbo_synced = true;
    }

    fn clear_all_paths(&mut self) {
        self.path_active = false;
        self.active_points.clear();
        self.active_strip.clear();
        self.active_dirty = false;
        self.active_vbo_synced = true;
        self.committed_vertices.clear();
        self.committed_ranges.clear();
        self.committed_visible = 0;
        self.committed_dirty_from = 0;
    }
}

/// State for an in-flight wlr-screencopy capture. Owns its `SlotPool` so the
/// full-screen shared memory mapping (30+ MB at 4K) is released immediately
/// once the screenshot is uploaded to the GPU.
struct CaptureState {
    frame: ZwlrScreencopyFrameV1,
    width: u32,
    height: u32,
    stride: u32,
    format: wl_shm::Format,
    pool: Option<SlotPool>,
    slot: Option<smithay_client_toolkit::shm::slot::Slot>,
    buffer: Option<smithay_client_toolkit::shm::slot::Buffer>,
    copied: bool,
    flip_y: bool,
}

struct App {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    shm: Shm,

    screencopy: ZwlrScreencopyManagerV1,
    capture: Option<CaptureState>,
    /// Size of the uploaded screenshot texture; `None` until the capture completes.
    screenshot_size: Option<(u32, u32)>,

    layer: Option<LayerSurface>,
    capture_output: Option<wl_output::WlOutput>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<ThemedPointer>,

    width: u32,
    height: u32,
    scale: u32,
    first_configure: bool,
    exit: bool,
    needs_redraw: bool,

    renderer: Option<Renderer>,
    wl_display_ptr: *mut std::ffi::c_void,

    view: ViewState,
    config: Config,
}

pub(crate) fn run(config: Config) -> Result<()> {
    let conn = Connection::connect_to_env().context("connect to the Wayland compositor")?;
    let (globals, mut event_queue) =
        registry_queue_init(&conn).context("initialize the Wayland registry queue")?;
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).context("bind wl_compositor")?;
    let layer_shell = LayerShell::bind(&globals, &qh).context("bind wlr layer shell")?;
    let shm = Shm::bind(&globals, &qh).context("bind wl_shm")?;
    let screencopy: ZwlrScreencopyManagerV1 = bind_screencopy(&globals, &qh)?;

    let wl_display_ptr = conn.backend().display_ptr() as *mut _;

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        shm,
        screencopy,
        capture: None,
        screenshot_size: None,
        layer: None,
        capture_output: None,
        keyboard: None,
        pointer: None,
        width: 0,
        height: 0,
        scale: 1,
        first_configure: true,
        exit: false,
        needs_redraw: false,
        renderer: None,
        wl_display_ptr,
        view: ViewState::new(),
        config,
    };

    // Let the compositor choose the output. Layer-shell compositors generally
    // use the active/recently-used output for a null output; surface_enter then
    // gives us the authoritative wl_output for screencopy.
    let surface = app.compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("ain"), None);
    layer.set_anchor(Anchor::TOP | Anchor::LEFT | Anchor::BOTTOM | Anchor::RIGHT);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    layer.set_size(0, 0); // 0+anchors = full screen
    layer.commit();
    app.layer = Some(layer);

    while !app.exit {
        event_queue.blocking_dispatch(&mut app)?;
        if app.exit {
            break;
        }
        app.try_finish_capture();
        if app.needs_redraw && app.renderer.is_some() {
            app.draw();
        }
    }

    // Tear down EGL before the Wayland surface it renders to.
    drop(app.renderer.take());
    Ok(())
}

fn bind_screencopy(globals: &GlobalList, qh: &QueueHandle<App>) -> Result<ZwlrScreencopyManagerV1> {
    // v1 and v2 are supported too; see the `buffer` event handling.
    globals
        .bind(qh, 1..=3, GlobalData)
        .context("bind zwlr_screencopy_manager_v1 (is this a wlroots-based compositor?)")
}

fn is_supported_capture_format(format: wl_shm::Format) -> bool {
    matches!(
        format,
        wl_shm::Format::Xrgb8888
            | wl_shm::Format::Argb8888
            | wl_shm::Format::Xbgr8888
            | wl_shm::Format::Abgr8888
    )
}

impl App {
    const PAN_LIMIT_MULTIPLIER: f32 = 2.0;

    fn buffer_size(&self) -> (u32, u32) {
        (
            self.width.saturating_mul(self.scale),
            self.height.saturating_mul(self.scale),
        )
    }

    fn clamp_pan(&mut self) {
        let (buffer_w, buffer_h) = self.buffer_size();
        let Some((tex_w, tex_h)) = self.screenshot_size else {
            let limit_x = buffer_w as f32 * Self::PAN_LIMIT_MULTIPLIER;
            let limit_y = buffer_h as f32 * Self::PAN_LIMIT_MULTIPLIER;
            self.view.pan_x = self.view.pan_x.clamp(-limit_x, limit_x);
            self.view.pan_y = self.view.pan_y.clamp(-limit_y, limit_y);
            return;
        };
        let image_w = tex_w as f32 * self.view.zoom;
        let image_h = tex_h as f32 * self.view.zoom;
        let limit_x = (buffer_w as f32).max(image_w) * Self::PAN_LIMIT_MULTIPLIER;
        let limit_y = (buffer_h as f32).max(image_h) * Self::PAN_LIMIT_MULTIPLIER;
        self.view.pan_x = self.view.pan_x.clamp(-limit_x, limit_x);
        self.view.pan_y = self.view.pan_y.clamp(-limit_y, limit_y);
    }

    fn screen_to_source(&self, x: f64, y: f64) -> (f64, f64) {
        let scale = self.scale as f64;
        let zoom = self.view.zoom as f64;
        (
            (x * scale - self.view.pan_x as f64) / zoom,
            (y * scale - self.view.pan_y as f64) / zoom,
        )
    }

    /// Append a filtered point to the active stroke. Returns `true` when the
    /// active stroke now has visible geometry (`>= 2` points) and changed.
    fn add_path_point(&mut self, x: f64, y: f64, time_ms: u32) -> bool {
        if !self.view.path_active {
            return false;
        }

        // Low-pass the raw cursor at input time. This kills mouse jitter at
        // the source so Chaikin downstream only has to round corners, not
        // also low-pass noise.
        let (fx, fy) = self.view.stroke_filter.filter(x, y, time_ms);
        let current_source = self.screen_to_source(fx, fy);
        let zoom = self.view.zoom as f64;

        // After filtering, identical/near-identical samples can still occur
        // when the cursor is genuinely still. Drop them so the strip
        // tessellator doesn't emit degenerate triangles.
        if let Some(&(lx, ly)) = self.view.active_points.last() {
            let dx = (current_source.0 - lx) * zoom;
            let dy = (current_source.1 - ly) * zoom;
            const MIN_SPACING_PX: f64 = 0.5;
            if dx * dx + dy * dy < MIN_SPACING_PX * MIN_SPACING_PX {
                return false;
            }
        }

        self.view.active_points.push(current_source);
        if self.view.active_points.len() >= 2 {
            self.view.active_dirty = true;
            true
        } else {
            false
        }
    }

    fn set_mouse_position(&mut self, x: f64, y: f64) -> bool {
        // Some compositors send a synthetic pointer enter (with the cursor's
        // global position) when keyboard focus is granted to a layer surface
        // on another output. In that case x/y can be far outside the surface
        // bounds — treat that as "no cursor here" so the spotlight stays
        // hidden and clicks don't seed a stale drag origin.
        let inside = x >= 0.0 && y >= 0.0 && x < self.width as f64 && y < self.height as f64;
        let changed = self.view.mouse_known != inside
            || (inside && (x - self.view.mouse_x).abs() + (y - self.view.mouse_y).abs() > 0.25);
        self.view.mouse_x = x;
        self.view.mouse_y = y;
        self.view.mouse_known = inside;
        changed
    }

    fn set_modifiers(&mut self, ctrl: bool, shift: bool) {
        let ctrl_was = self.view.ctrl_held;
        self.view.ctrl_held = ctrl;
        self.view.shift_held = shift;
        // Only Ctrl changes what is drawn (it toggles the spotlight); Shift is
        // only inspected on keypress for Ctrl+Shift+Z.
        if ctrl_was != self.view.ctrl_held {
            self.needs_redraw = true;
        }
    }

    fn undo_path(&mut self) {
        if self.view.path_active {
            let had_visible = self.view.active_points.len() >= 2;
            self.view.commit_active_path(false);
            if had_visible {
                self.needs_redraw = true;
            }
        } else if self.view.committed_visible > 0 {
            self.view.committed_visible -= 1;
            let (_, count) = self.view.committed_ranges[self.view.committed_visible];
            if count >= 4 {
                self.needs_redraw = true;
            }
        }
    }

    fn redo_path(&mut self) {
        if self.view.committed_visible < self.view.committed_ranges.len() {
            self.view.path_active = false;
            let (_, count) = self.view.committed_ranges[self.view.committed_visible];
            self.view.committed_visible += 1;
            if count >= 4 {
                self.needs_redraw = true;
            }
        }
    }

    fn clear_paths(&mut self) {
        let had_visible = self.view.committed_ranges[..self.view.committed_visible]
            .iter()
            .any(|&(_, count)| count >= 4)
            || (self.view.path_active && self.view.active_points.len() >= 2);
        self.view.clear_all_paths();
        if had_visible {
            self.needs_redraw = true;
        }
    }

    fn start_capture(&mut self, qh: &QueueHandle<Self>) {
        if self.capture.is_some() || self.screenshot_size.is_some() {
            return;
        }
        let Some(output) = self.capture_output.as_ref() else {
            return;
        };
        // overlay_cursor=0 keeps the captured texture cursor-free. The live
        // cursor is still shown by setting a themed pointer cursor on enter.
        let frame = self.screencopy.capture_output(0, output, qh, ());
        self.capture = Some(CaptureState {
            frame,
            width: 0,
            height: 0,
            stride: 0,
            format: wl_shm::Format::Xrgb8888,
            pool: None,
            slot: None,
            buffer: None,
            copied: false,
            flip_y: false,
        });
    }

    /// Allocate an shm buffer matching the advertised capture format and ask
    /// the compositor to copy the frame into it.
    fn start_copy(&mut self) {
        let Some(cap) = self.capture.as_mut() else {
            return;
        };
        if cap.buffer.is_some() {
            return;
        }
        let Some(len) = (cap.stride as usize).checked_mul(cap.height as usize) else {
            eprintln!("screencopy: capture buffer size overflow");
            self.cleanup_capture();
            return;
        };
        if len == 0 {
            eprintln!("screencopy: empty capture buffer");
            self.cleanup_capture();
            return;
        }
        // SlotPool aligns slot allocations to 64 bytes; sizing the pool to the
        // aligned length avoids an immediate 2x resize and re-mmap.
        let pool_len = len.checked_next_multiple_of(64).unwrap_or(len);
        let mut pool = match SlotPool::new(pool_len, &self.shm) {
            Ok(pool) => pool,
            Err(e) => {
                eprintln!("screencopy: failed to create shm pool: {e}");
                self.cleanup_capture();
                return;
            }
        };
        let slot = match pool.new_slot(len) {
            Ok(slot) => slot,
            Err(e) => {
                eprintln!("screencopy: failed to allocate shm memory: {e}");
                self.cleanup_capture();
                return;
            }
        };
        match pool.create_buffer_in(
            &slot,
            cap.width as i32,
            cap.height as i32,
            cap.stride as i32,
            cap.format,
        ) {
            Ok(buf) => {
                cap.frame.copy(buf.wl_buffer());
                cap.pool = Some(pool);
                cap.slot = Some(slot);
                cap.buffer = Some(buf);
            }
            Err(e) => {
                eprintln!("screencopy: failed to create shm buffer: {e}");
                self.cleanup_capture();
            }
        }
    }

    fn try_finish_capture(&mut self) {
        if self.screenshot_size.is_some() {
            return;
        }
        let Some(r) = self.renderer.as_mut() else {
            return;
        };
        let Some(cap) = self.capture.as_mut() else {
            return;
        };
        if !cap.copied {
            return;
        }
        let (Some(pool), Some(slot)) = (cap.pool.as_mut(), cap.slot.as_ref()) else {
            return;
        };

        let layout = TexLayout {
            swap_rb: matches!(
                cap.format,
                wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888
            ),
            flip_y: cap.flip_y,
        };
        let width = cap.width;
        let height = cap.height;
        let stride = cap.stride;
        let bytes_total = (stride as usize) * (height as usize);
        let bytes = &pool.raw_data_mut(slot)[..bytes_total];

        if let Err(e) = r.upload_screenshot(bytes, width, height, stride, layout) {
            eprintln!("texture upload failed: {e}");
            self.cleanup_capture();
            return;
        }

        let (buffer_w, buffer_h) = self.buffer_size();
        // Fit the screenshot to the surface on first upload.
        if buffer_w > 0 && buffer_h > 0 {
            let zx = buffer_w as f32 / width as f32;
            let zy = buffer_h as f32 / height as f32;
            let z = zx.min(zy);
            self.view.zoom = z;
            self.view.pan_x = (buffer_w as f32 - width as f32 * z) * 0.5;
            self.view.pan_y = (buffer_h as f32 - height as f32 * z) * 0.5;
            self.clamp_pan();
        }

        self.screenshot_size = Some((width, height));
        self.needs_redraw = true;
        self.cleanup_capture();
    }

    fn cleanup_capture(&mut self) {
        if let Some(cap) = self.capture.take() {
            cap.frame.destroy();
            drop(cap.buffer);
            drop(cap.slot);
            drop(cap.pool);
        }
    }

    fn ensure_renderer(&mut self) {
        if self.renderer.is_some() || self.width == 0 || self.height == 0 {
            return;
        }
        let Some(layer) = self.layer.as_ref() else {
            return;
        };
        let (buffer_w, buffer_h) = self.buffer_size();
        let style = StaticStyle {
            background: self.config.background,
            line_color: self.config.line_color,
            spotlight_floor: self.config.spotlight_floor,
        };
        match Renderer::new(
            self.wl_display_ptr,
            layer.wl_surface(),
            buffer_w,
            buffer_h,
            style,
        ) {
            Ok(r) => self.renderer = Some(r),
            Err(e) => eprintln!("renderer init failed: {e}"),
        }
    }

    fn draw(&mut self) {
        if self.renderer.is_none() {
            return;
        }
        let (buffer_w, buffer_h) = self.buffer_size();
        let scale = self.scale as f32;
        let half_width = 2.0 * scale;

        self.view.rebuild_active_strip_if_dirty();

        let renderer = self.renderer.as_mut().expect("checked above");
        if self.view.committed_dirty_from < self.view.committed_vertices.len() {
            renderer.sync_committed_paths(
                &self.view.committed_vertices,
                self.view.committed_dirty_from,
            );
            self.view.committed_dirty_from = self.view.committed_vertices.len();
        }

        let active_vertex_count = if self.view.path_active
            && self.view.active_strip.len() >= 4 * STROKE_FLOATS_PER_VERTEX
        {
            if !self.view.active_vbo_synced {
                renderer.upload_active_path(&self.view.active_strip);
                self.view.active_vbo_synced = true;
            }
            (self.view.active_strip.len() / STROKE_FLOATS_PER_VERTEX) as i32
        } else {
            0
        };

        // Until we've seen an in-surface pointer event, fall back to the
        // surface center. Some compositors send a stale Enter position (e.g.
        // negative coords reflecting the prior keyboard-focus owner on
        // another output) so we can't trust mouse_x/y yet — but the user
        // still wants Ctrl to light something up. The fallback snaps to the
        // real cursor as soon as a Motion arrives in-bounds.
        let mouse_px = if self.view.mouse_known {
            (
                self.view.mouse_x as f32 * scale,
                self.view.mouse_y as f32 * scale,
            )
        } else {
            (buffer_w as f32 * 0.5, buffer_h as f32 * 0.5)
        };
        let params = RenderParams {
            surface_size: (buffer_w, buffer_h),
            pan: (self.view.pan_x, self.view.pan_y),
            zoom: self.view.zoom,
            mouse: mouse_px,
            spotlight: self.view.ctrl_held,
            spotlight_radius: self.config.spotlight_radius * scale,
            spotlight_feather: self.config.spotlight_feather * scale,
            path_half_width: half_width,
            committed_ranges: &self.view.committed_ranges[..self.view.committed_visible],
            active_vertex_count,
        };

        renderer.render(&params);
        self.needs_redraw = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_undo_redo_and_overwrite_tracks_dirty_watermark() {
        let mut view = ViewState::new();

        // Draw and commit stroke 1.
        view.begin_path();
        view.active_points
            .extend_from_slice(&[(0.0, 0.0), (10.0, 0.0)]);
        view.active_dirty = true;
        view.commit_active_path(true);
        assert_eq!(view.committed_visible, 1);
        assert_eq!(view.committed_ranges.len(), 1);
        let len1 = view.committed_vertices.len();
        assert_eq!(len1, 4 * STROKE_FLOATS_PER_VERTEX);
        assert_eq!(view.committed_dirty_from, 0);
        // Simulate GPU sync.
        view.committed_dirty_from = view.committed_vertices.len();

        // Draw and commit stroke 2.
        view.begin_path();
        view.active_points
            .extend_from_slice(&[(0.0, 5.0), (10.0, 5.0)]);
        view.active_dirty = true;
        view.commit_active_path(true);
        assert_eq!(view.committed_visible, 2);
        let len2 = view.committed_vertices.len();
        assert_eq!(len2, 8 * STROKE_FLOATS_PER_VERTEX);
        assert_eq!(view.committed_dirty_from, len1);
        view.committed_dirty_from = view.committed_vertices.len();

        // Undo stroke 2: no buffer truncation or dirtying.
        view.committed_visible -= 1;
        assert_eq!(view.committed_dirty_from, len2);
        assert_eq!(view.committed_vertices.len(), len2);

        // Start a new stroke 3 of the exact same length as stroke 2:
        // discard_redo must pull committed_dirty_from back to len1 so stroke 3
        // is guaranteed to overwrite stroke 2 on the GPU.
        view.begin_path();
        assert_eq!(view.committed_vertices.len(), len1);
        assert_eq!(view.committed_dirty_from, len1);

        view.active_points
            .extend_from_slice(&[(0.0, 20.0), (10.0, 20.0)]);
        view.active_dirty = true;
        view.commit_active_path(true);
        assert_eq!(view.committed_vertices.len(), len2);
        assert_eq!(view.committed_dirty_from, len1);
    }

    #[test]
    fn mid_stroke_undo_places_stroke_on_redo_stack() {
        let mut view = ViewState::new();
        view.begin_path();
        view.active_points
            .extend_from_slice(&[(1.0, 2.0), (10.0, 12.0)]);
        view.active_dirty = true;

        // Undo before release.
        view.commit_active_path(false);
        assert!(!view.path_active);
        assert_eq!(view.committed_visible, 0);
        assert_eq!(view.committed_ranges.len(), 1);
        assert_eq!(view.committed_ranges[0], (0, 4));
        assert_eq!(view.committed_dirty_from, 0);

        // Redo restores it.
        view.committed_visible += 1;
        assert_eq!(view.committed_visible, 1);
    }
}
