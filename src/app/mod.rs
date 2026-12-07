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
    gpu::{RenderParams, Renderer, TexLayout},
    stroke::{build_stroke_strip, smooth_stroke},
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
    paths: Vec<Vec<(f64, f64)>>,
    redo_paths: Vec<Vec<(f64, f64)>>,
    // Cached tessellated triangle-strip per stroke, kept in lockstep with
    // `paths`. `None` means "needs rebuild on next draw". Invalidated either
    // per-slot (when the source stroke changes) or globally (when the view
    // key in `cache_view` no longer matches the current pan/zoom/half-width).
    strip_cache: Vec<Option<Vec<f32>>>,
    cache_view: Option<(f32, f32, f32, f64)>,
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
            paths: Vec::new(),
            redo_paths: Vec::new(),
            strip_cache: Vec::new(),
            cache_view: None,
            ctrl_held: false,
            shift_held: false,
            // Tuned for mouse drawing: aggressive smoothing when the cursor
            // is slow (kills jitter), loosens when moving fast (no lag).
            stroke_filter: OneEuroFilter::new(1.0, 0.05, 1.0),
        }
    }

    fn push_path(&mut self, path: Vec<(f64, f64)>) {
        self.paths.push(path);
        self.strip_cache.push(None);
    }

    fn pop_path(&mut self) -> Option<Vec<(f64, f64)>> {
        self.strip_cache.pop();
        self.paths.pop()
    }

    fn clear_all_paths(&mut self) {
        self.paths.clear();
        self.redo_paths.clear();
        self.strip_cache.clear();
    }

    fn invalidate_active_strip(&mut self) {
        if let Some(slot) = self.strip_cache.last_mut() {
            *slot = None;
        }
    }
}

/// State for an in-flight wlr-screencopy capture.
struct CaptureState {
    frame: ZwlrScreencopyFrameV1,
    width: u32,
    height: u32,
    stride: u32,
    format: wl_shm::Format,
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
    pool: SlotPool,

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
    // Start tiny; the pool grows to fit the capture buffer.
    let pool = SlotPool::new(1, &shm).context("create shared memory slot pool")?;

    let wl_display_ptr = conn.backend().display_ptr() as *mut _;

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        shm,
        pool,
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

    fn source_to_buffer(&self, x: f64, y: f64) -> (f64, f64) {
        let zoom = self.view.zoom as f64;
        (
            x * zoom + self.view.pan_x as f64,
            y * zoom + self.view.pan_y as f64,
        )
    }

    fn tessellate_path(&self, stroke: &[(f64, f64)], half_width: f64) -> Vec<f32> {
        let smoothed = smooth_stroke(stroke);
        build_stroke_strip(&smoothed, half_width, |x, y| self.source_to_buffer(x, y))
    }

    fn add_path_point(&mut self, x: f64, y: f64, time_ms: u32) {
        if !self.view.path_active {
            return;
        }

        if self.view.paths.is_empty() {
            self.view.push_path(Vec::new());
        }

        // Low-pass the raw cursor at input time. This kills mouse jitter at
        // the source so Chaikin downstream only has to round corners, not
        // also low-pass noise.
        let (fx, fy) = self.view.stroke_filter.filter(x, y, time_ms);
        let current_source = self.screen_to_source(fx, fy);
        let zoom = self.view.zoom as f64;
        let stroke = self.view.paths.last_mut().expect("path stroke exists");

        // After filtering, identical/near-identical samples can still occur
        // when the cursor is genuinely still. Drop them so the strip
        // tessellator doesn't emit degenerate triangles.
        if let Some(&(lx, ly)) = stroke.last() {
            let dx = (current_source.0 - lx) * zoom;
            let dy = (current_source.1 - ly) * zoom;
            const MIN_SPACING_PX: f64 = 0.5;
            if dx * dx + dy * dy < MIN_SPACING_PX * MIN_SPACING_PX {
                return;
            }
        }

        stroke.push(current_source);
        self.view.invalidate_active_strip();
    }

    fn set_mouse_position(&mut self, x: f64, y: f64) -> bool {
        // Some compositors send a synthetic pointer enter (with the cursor's
        // global position) when keyboard focus is granted to a layer surface
        // on another output. In that case x/y can be far outside the surface
        // bounds — treat that as "no cursor here" so the spotlight stays
        // hidden and clicks don't seed a stale drag origin.
        let inside = x >= 0.0 && y >= 0.0 && x < self.width as f64 && y < self.height as f64;
        let changed = self.view.mouse_known != inside
            || (x - self.view.mouse_x).abs() + (y - self.view.mouse_y).abs() > 0.25;
        self.view.mouse_x = x;
        self.view.mouse_y = y;
        self.view.mouse_known = inside;
        changed
    }

    fn set_modifiers(&mut self, ctrl: bool, shift: bool) {
        let ctrl_was = self.view.ctrl_held;
        let shift_was = self.view.shift_held;
        self.view.ctrl_held = ctrl;
        self.view.shift_held = shift;
        if ctrl_was != self.view.ctrl_held || shift_was != self.view.shift_held {
            self.needs_redraw = true;
        }
    }

    fn undo_path(&mut self) {
        if let Some(path) = self.view.pop_path() {
            self.view.path_active = false;
            self.view.redo_paths.push(path);
            self.needs_redraw = true;
        }
    }

    fn redo_path(&mut self) {
        if let Some(path) = self.view.redo_paths.pop() {
            self.view.path_active = false;
            self.view.push_path(path);
            self.needs_redraw = true;
        }
    }

    fn clear_paths(&mut self) {
        self.view.path_active = false;
        self.view.clear_all_paths();
        self.needs_redraw = true;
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
        let len = (cap.stride as usize) * (cap.height as usize);
        let slot = match self.pool.new_slot(len) {
            Ok(slot) => slot,
            Err(e) => {
                eprintln!("screencopy: failed to allocate shm memory: {e}");
                self.cleanup_capture();
                return;
            }
        };
        match self.pool.create_buffer_in(
            &slot,
            cap.width as i32,
            cap.height as i32,
            cap.stride as i32,
            cap.format,
        ) {
            Ok(buf) => {
                cap.frame.copy(buf.wl_buffer());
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
        let Some(cap) = self.capture.as_ref() else {
            return;
        };
        if !cap.copied || self.screenshot_size.is_some() {
            return;
        }
        let Some(slot) = cap.slot.as_ref() else {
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

        if let Some(r) = self.renderer.as_mut() {
            let bytes = &self.pool.raw_data_mut(slot)[..bytes_total];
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
    }

    fn cleanup_capture(&mut self) {
        if let Some(cap) = self.capture.take() {
            cap.frame.destroy();
            drop(cap.buffer);
            drop(cap.slot);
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
        match Renderer::new(self.wl_display_ptr, layer.wl_surface(), buffer_w, buffer_h) {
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
        let half_width = (2.0 * scale) as f64;

        // Strip cache: anything in buffer-space (pan/zoom/half-width) changing
        // invalidates every cached strip. Per-stroke invalidation already
        // happens when the source points change (see invalidate_active_strip).
        let view_key = (self.view.pan_x, self.view.pan_y, self.view.zoom, half_width);
        if self.view.cache_view != Some(view_key) {
            self.view.strip_cache.fill(None);
            self.view.cache_view = Some(view_key);
        }

        debug_assert_eq!(self.view.paths.len(), self.view.strip_cache.len());
        for i in 0..self.view.paths.len() {
            if self.view.strip_cache[i].is_none() {
                let strip = self.tessellate_path(&self.view.paths[i], half_width);
                self.view.strip_cache[i] = Some(strip);
            }
        }
        let strip_refs: Vec<&[f32]> = self
            .view
            .strip_cache
            .iter()
            .map(|s| s.as_ref().expect("rebuilt above").as_slice())
            .collect();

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
            background: self.config.background,
            spotlight_radius: self.config.spotlight_radius * scale,
            spotlight_feather: self.config.spotlight_feather * scale,
            spotlight_floor: self.config.spotlight_floor,
            path_strokes: &strip_refs,
            line_color: self.config.line_color,
        };

        self.renderer
            .as_ref()
            .expect("checked above")
            .render(&params);
        self.needs_redraw = false;
    }
}
