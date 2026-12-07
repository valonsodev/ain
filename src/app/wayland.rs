use std::num::NonZeroU32;

use smithay_client_toolkit::{
    compositor::CompositorHandler,
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    globals::GlobalData,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
    shm::{Shm, ShmHandler},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use super::{App, BTN_LEFT, BTN_RIGHT, is_supported_capture_format};

// ---------- Compositor / Output / LayerShell ----------

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        let Some(layer) = self.layer.as_ref() else {
            return;
        };
        if surface != layer.wl_surface() {
            return;
        }

        let new_scale = u32::try_from(new_factor.max(1)).unwrap_or(1);
        if new_scale == self.scale {
            return;
        }
        self.scale = new_scale;
        let _ = layer.set_buffer_scale(self.scale);
        let (buffer_w, buffer_h) = self.buffer_size();
        if let Some(r) = self.renderer.as_mut() {
            r.resize(buffer_w, buffer_h);
        }
        self.clamp_pan();
        self.needs_redraw = true;
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}

    fn surface_enter(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        let Some(layer) = self.layer.as_ref() else {
            return;
        };
        if surface != layer.wl_surface() {
            return;
        }

        if self.capture_output.is_none() {
            self.capture_output = Some(output.clone());
            self.start_capture(qh);
        }
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        // Capture waits for surface_enter so it uses the compositor-selected
        // active output, not just the first advertised output.
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if self.layer.as_ref() != Some(layer) {
            return;
        }

        let new_w =
            NonZeroU32::new(configure.new_size.0).map_or(self.width.max(1), NonZeroU32::get);
        let new_h =
            NonZeroU32::new(configure.new_size.1).map_or(self.height.max(1), NonZeroU32::get);

        let size_changed = new_w != self.width || new_h != self.height;
        self.width = new_w;
        self.height = new_h;

        if self.first_configure {
            self.first_configure = false;
            self.ensure_renderer();
        } else if size_changed {
            let (buffer_w, buffer_h) = self.buffer_size();
            if let Some(r) = self.renderer.as_mut() {
                r.resize(buffer_w, buffer_h);
            }
            self.clamp_pan();
        }

        self.needs_redraw = true;
    }
}

// ---------- Seat / Keyboard / Pointer ----------

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            // Themed pointer so a system cursor renders over our layer
            // (clients are responsible for setting a cursor when the pointer
            // enters their surface, otherwise the cursor is hidden).
            let cursor_surface = self.compositor.create_surface(qh);
            match self.seat_state.get_pointer_with_theme(
                qh,
                &seat,
                self.shm.wl_shm(),
                cursor_surface,
                ThemeSpec::default(),
            ) {
                Ok(p) => self.pointer = Some(p),
                Err(e) => eprintln!("themed pointer failed: {e:?}"),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && let Some(k) = self.keyboard.take()
        {
            k.release();
        }
        if capability == Capability::Pointer {
            // ThemedPointer drops cleanly.
            self.pointer.take();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        keysyms: &[Keysym],
    ) {
        let ctrl = keysyms
            .iter()
            .any(|&k| matches!(k, Keysym::Control_L | Keysym::Control_R));
        let shift = keysyms
            .iter()
            .any(|&k| matches!(k, Keysym::Shift_L | Keysym::Shift_R));
        self.set_modifiers(ctrl, shift);
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        match event.keysym {
            Keysym::Escape | Keysym::q | Keysym::Q => self.exit = true,
            Keysym::z | Keysym::Z if self.view.ctrl_held && self.view.shift_held => {
                self.redo_path()
            }
            Keysym::z | Keysym::Z if self.view.ctrl_held => self.undo_path(),
            Keysym::c | Keysym::C if self.view.ctrl_held => self.exit = true,
            Keysym::c | Keysym::C => self.clear_paths(),
            _ => {}
        }
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.set_modifiers(modifiers.ctrl, modifiers.shift);
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        conn: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        use PointerEventKind::*;
        if self.layer.is_none() {
            return;
        }
        for event in events {
            let Some(layer) = self.layer.as_ref() else {
                break;
            };
            if &event.surface != layer.wl_surface() {
                continue;
            }
            // Sync mouse position from the event itself before dispatching.
            // Some compositors don't send Enter for a layer surface that
            // appears under an existing cursor until the pointer first moves,
            // so a Press or keyboard-driven redraw can arrive while mouse_x/y
            // are still the initial 0,0. That gave drag_last a stale origin
            // (huge first-motion pan jump) and rendered the spotlight at the
            // top-left until the cursor moved.
            let (x, y) = event.position;
            let mouse_changed = self.set_mouse_position(x, y);
            match event.kind {
                Enter { .. } => {
                    if let Some(p) = self.pointer.as_ref() {
                        let _ = p.set_cursor(conn, CursorIcon::ZoomIn);
                    }
                    if mouse_changed && self.view.ctrl_held {
                        self.needs_redraw = true;
                    }
                }
                Motion { time } => {
                    if self.view.path_active && self.add_path_point(x, y, time) {
                        self.needs_redraw = true;
                    }

                    if self.view.dragging {
                        let scale = self.scale as f32;
                        let dx = (x - self.view.drag_last_x) as f32 * scale;
                        let dy = (y - self.view.drag_last_y) as f32 * scale;
                        let old_pan = (self.view.pan_x, self.view.pan_y);
                        self.view.pan_x += dx;
                        self.view.pan_y += dy;
                        self.clamp_pan();
                        self.view.drag_last_x = x;
                        self.view.drag_last_y = y;
                        if (self.view.pan_x, self.view.pan_y) != old_pan
                            || (self.view.ctrl_held && mouse_changed)
                        {
                            self.needs_redraw = true;
                        }
                    } else if self.view.ctrl_held && mouse_changed {
                        self.needs_redraw = true;
                    }
                }
                Leave { .. } => {}
                Press { button, time, .. } => {
                    // Ignore presses delivered while the cursor isn't really
                    // inside the surface (see set_mouse_position): a drag or
                    // stroke seeded from an off-surface origin causes huge
                    // jumps the moment the cursor crosses in.
                    if !self.view.mouse_known {
                        continue;
                    }
                    if button == BTN_LEFT {
                        self.view.dragging = true;
                        self.view.drag_last_x = x;
                        self.view.drag_last_y = y;
                        if let Some(p) = self.pointer.as_ref() {
                            let _ = p.set_cursor(conn, CursorIcon::Grabbing);
                        }
                    } else if button == BTN_RIGHT {
                        self.view.begin_path();
                        self.add_path_point(x, y, time);
                    }
                    if self.view.ctrl_held && mouse_changed {
                        self.needs_redraw = true;
                    }
                }
                Release { button, .. } => {
                    if button == BTN_LEFT && self.view.dragging {
                        self.view.dragging = false;
                        if let Some(p) = self.pointer.as_ref() {
                            let _ = p.set_cursor(conn, CursorIcon::ZoomIn);
                        }
                    } else if button == BTN_RIGHT && self.view.path_active {
                        self.view.commit_active_path(true);
                    }
                }
                Axis { vertical, .. } => {
                    // Same off-surface guard as Press: zooming toward a
                    // cursor that isn't really on our surface would yank pan
                    // by thousands of pixels.
                    if !self.view.mouse_known {
                        continue;
                    }
                    let v = if vertical.discrete != 0 {
                        vertical.discrete as f32
                    } else {
                        // Wayland continuous axis values are compositor/device
                        // dependent; this normalizes common touchpad deltas to
                        // roughly the same range as wheel notches.
                        (vertical.absolute as f32) / 10.0
                    };
                    if v == 0.0 {
                        if self.view.ctrl_held && mouse_changed {
                            self.needs_redraw = true;
                        }
                        continue;
                    }
                    let step = -v * 0.05_f32;
                    let factor = (1.0_f32 + step).clamp(0.2, 5.0);
                    let new_zoom = (self.view.zoom * factor).clamp(0.05, 80.0);
                    if new_zoom == self.view.zoom {
                        if self.view.ctrl_held && mouse_changed {
                            self.needs_redraw = true;
                        }
                        continue;
                    }
                    let actual = new_zoom / self.view.zoom;

                    let scale = self.scale as f32;
                    let mx = x as f32 * scale;
                    let my = y as f32 * scale;
                    self.view.pan_x = mx - (mx - self.view.pan_x) * actual;
                    self.view.pan_y = my - (my - self.view.pan_y) * actual;
                    self.view.zoom = new_zoom;
                    self.clamp_pan();
                    self.needs_redraw = true;
                }
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

// ---------- screencopy manager (no events) ----------

impl Dispatch<ZwlrScreencopyManagerV1, GlobalData> for App {
    fn event(
        _: &mut Self,
        _: &ZwlrScreencopyManagerV1,
        _: <ZwlrScreencopyManagerV1 as Proxy>::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

// ---------- screencopy frame ----------

impl Dispatch<ZwlrScreencopyFrameV1, ()> for App {
    fn event(
        app: &mut Self,
        frame: &ZwlrScreencopyFrameV1,
        event: <ZwlrScreencopyFrameV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        use zwlr_screencopy_frame_v1::Event;

        let Some(cap) = app.capture.as_mut() else {
            return;
        };
        if &cap.frame != frame {
            return;
        }

        match event {
            Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let Ok(format) = format.into_result() else {
                    eprintln!("screencopy: compositor sent unknown shm format");
                    app.cleanup_capture();
                    return;
                };
                if !is_supported_capture_format(format) || !stride.is_multiple_of(4) {
                    eprintln!(
                        "screencopy: unsupported shm format/stride: {format:?}, stride={stride}"
                    );
                    app.cleanup_capture();
                    return;
                }
                cap.format = format;
                cap.width = width;
                cap.height = height;
                cap.stride = stride;
                // Before v3 there is no `buffer_done`: `buffer` is the only
                // buffer description, so the copy can start right away.
                if frame.version() < 3 {
                    app.start_copy();
                }
            }
            Event::BufferDone => {
                // v3+: all buffer types have been advertised; we only use shm.
                app.start_copy();
            }
            Event::Flags { flags } => {
                let y_invert = zwlr_screencopy_frame_v1::Flags::YInvert.bits();
                cap.flip_y = u32::from(flags) & y_invert != 0;
            }
            Event::Ready { .. } => {
                cap.copied = true;
                app.needs_redraw = true;
            }
            Event::Failed => {
                eprintln!("screencopy: compositor reported failure");
                app.cleanup_capture();
            }
            // LinuxDmabuf, Damage: dmabuf capture is not used.
            _ => {}
        }
    }
}

// ---------- Delegates ----------

delegate_compositor!(App);
delegate_output!(App);
delegate_seat!(App);
delegate_keyboard!(App);
delegate_pointer!(App);
delegate_layer!(App);
delegate_shm!(App);
delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}
