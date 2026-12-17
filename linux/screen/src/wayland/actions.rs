//! Interactive actions, pointer/shortcut/capture handling, overlay sync, and window controls for
//! `WaylandScreen`. Kept separate from `mod.rs` so each file stays well under 1000 lines.

use super::{WaylandScreen, dispatch};
use crate::bar_state::MenuAction;
use crate::frames::FrameSource;
use crate::session::capture_state::Step;
use crate::size;
use crate::wayland::input::HostShortcut;
use guesthouse_app_core::screen::Showing;
use guesthouse_app_core::screen::app_request::AppRequest;
use guesthouse_basics::screen_bar::Hit;
use std::time::Instant;
use wayland_client::QueueHandle;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_protocols::xdg::shell::client::xdg_toplevel;

const RESIZE_EDGE_PX: f32 = 5.0;

impl WaylandScreen {
    pub(super) fn sync_overlays(&mut self) {
        self.overlay_dirty = false;
        if self.use_vulkan {
            let cpu = self.session.last_cpu_frame.clone();
            self.present_vulkan(None, cpu.as_ref());
            return;
        }
        if let (Some(ov), Some(shm)) = (&mut self.overlays, &self.shm)
            && ov.sync(
                &mut self.painter,
                &mut self.session.bar,
                &self.session.palette,
                shm,
                self.width,
                self.height,
                self.scale as f32,
                self.spinner_phase,
                &self.qh,
            )
            && let Some(surf) = &self.surface
        {
            // Wayland `wl_subsurface::set_position` is double-buffered on the parent surface.
            surf.commit();
        }
    }

    pub(super) fn sync_captured_cursor(&mut self) {
        if self.use_vulkan {
            return;
        }
        if let (Some(ov), Some(shm)) = (&mut self.overlays, &self.shm) {
            let drawn = if self.session.capture.held() {
                self.session.gpu_socket.as_ref().and_then(FrameSource::drawn_cursor)
            } else {
                None
            };
            if ov.sync_captured_cursor(
                shm,
                drawn.as_ref(),
                self.seat.guest_cursor_gen(),
                self.placement.x.round() as i32,
                self.placement.y.round() as i32,
                self.placement.width,
                self.placement.height,
                self.session.frame_size,
                &self.qh,
            ) && let Some(surf) = &self.surface
            {
                // Commit parent so `captured_cursor.subsurface.set_position` applies immediately.
                surf.commit();
                ov.damage_captured_cursor();
            }
        }
    }

    pub(super) fn tick_250ms(&mut self) {
        if !self.session.check_machine_running() {
            self.session.running = false;
            return;
        }
        self.sync_window_size_request();
        self.ensure_sources();
        if self.socket_fd_token.is_none()
            && (self.session.gpu_socket.is_some() || self.session.forwarded_frames.is_some())
        {
            self.register_socket_wake();
        }
    }

    pub(super) fn tick_1s(&mut self) {
        let now = Instant::now();
        if self.session.bar.expire_toast(now) {
            self.overlay_dirty = true;
        }
        if self.session.bar.overlay_on {
            self.session.update_overlay_text();
            self.overlay_dirty = true;
        }
    }

    pub(super) fn on_pointer_motion(&mut self, x: f64, y: f64, qh: &QueueHandle<Self>) {
        if self.session.capture.asked() {
            self.seat.hide_pointer_cursor();
            return;
        }
        // While dragging inside the guest (mouse button held), keep forwarding motion smoothly
        // without summoning the hover bar or switching to host CSD resize cursors.
        let dragging_guest = !self.session.buttons_down.is_empty();
        if dragging_guest {
            let px = x - f64::from(self.placement.x);
            let py = y - f64::from(self.placement.y);
            self.session.send_abs_motion(px, py, self.placement.width, self.placement.height);
            return;
        }
        let xf = x as f32;
        let yf = y as f32;
        let sit = self.session.bar.situation();
        let over_pill = self.session.bar.bar_shown() && self.session.bar.layout.pill.contains(xf, yf);
        let over_menu = self.session.bar.menu_open && self.session.bar.menu_rect.contains(xf, yf);
        let over_ui = over_pill || over_menu || self.session.bar.confirm_force_off;

        let bar_bottom = self.session.bar.layout.bottom().round() as i32;
        if self.session.bar.bar.pointer_at(yf.round() as i32, bar_bottom, sit, Instant::now()) {
            self.overlay_dirty = true;
        }
        let new_hov = if over_pill {
            match self.session.bar.layout.hit(xf, yf) {
                Some(Hit::Guest | Hit::Drag | Hit::Edge(_)) | None => None,
                Some(h) => Some(h),
            }
        } else {
            None
        };
        if self.session.bar.hovered != new_hov {
            self.session.bar.hovered = new_hov;
            self.overlay_dirty = true;
        }
        if self.session.bar.menu_open {
            let hm = self.session.bar.hit_menu(xf, yf);
            if self.session.bar.hovered_menu != hm {
                self.session.bar.hovered_menu = hm;
                self.overlay_dirty = true;
            }
        }
        if self.session.bar.confirm_force_off {
            let hc = self.session.bar.hit_confirm(xf, yf, self.width as f32, self.height as f32);
            if self.session.bar.hovered_confirm != hc {
                self.session.bar.hovered_confirm = hc;
                self.overlay_dirty = true;
            }
        }

        if !self.fullscreen
            && !self.session.capture.held()
            && !over_ui
            && let Some(edge) = resize_edge_at(xf, yf, self.width as f32, self.height as f32)
        {
            self.seat.set_cursor_shape(dispatch::edge_to_cursor(edge));
            return;
        }
        if let (Some(comp), Some(shm)) = (&self.compositor, &self.shm) {
            self.seat.apply_guest_cursor(comp, shm, self.session.capture.held(), over_ui, qh);
        }

        if !over_ui && !self.session.capture.held() {
            let px = x - f64::from(self.placement.x);
            let py = y - f64::from(self.placement.y);
            self.session.send_abs_motion(px, py, self.placement.width, self.placement.height);
        }
    }

    pub(super) fn refresh_cursor(&mut self) {
        if let (Some(comp), Some(shm)) = (&self.compositor, &self.shm) {
            let (xf, yf) = (self.seat.pointer_x as f32, self.seat.pointer_y as f32);
            let over_pill = self.session.bar.bar_shown() && self.session.bar.layout.pill.contains(xf, yf);
            let over_menu = self.session.bar.menu_open && self.session.bar.menu_rect.contains(xf, yf);
            let over_ui = over_pill || over_menu || self.session.bar.confirm_force_off;
            let qh = self.qh.clone();
            self.seat.apply_guest_cursor(comp, shm, self.session.capture.held(), over_ui, &qh);
        }
    }

    pub(super) fn sync_shortcuts_inhibit(&mut self, qh: &QueueHandle<Self>) {
        if let Some(surf) = &self.surface {
            self.seat.set_shortcuts_inhibited(
                self.session.should_inhibit_shortcuts(),
                self.shortcuts_inhibit_mgr.as_ref(),
                surf,
                qh,
            );
        }
    }

    pub(super) fn apply_capture(&mut self, step: Step, qh: &QueueHandle<Self>) {
        match step {
            Step::Ask => {
                self.rel_rem_x = 0.0;
                self.rel_rem_y = 0.0;
                if let Some(surf) = &self.surface
                    && !self.seat.lock_pointer(
                        self.pointer_constraints.as_ref(),
                        self.rel_pointer_mgr.as_ref(),
                        surf,
                        qh,
                    )
                {
                    let (next, s2) = self.session.capture.dropped();
                    self.session.capture = next;
                    self.session.apply_capture_step(s2);
                }
            }
            Step::Enter => {
                self.rel_rem_x = 0.0;
                self.rel_rem_y = 0.0;
                self.session.apply_capture_step(Step::Enter);
                self.session.bar.bar.dismiss();
                self.session.bar.hovered = None;
                self.session.bar.menu_open = false;
                self.sync_shortcuts_inhibit(qh);
                self.sync_captured_cursor();
                self.overlay_dirty = true;
            }
            Step::Leave { had_mouse } => {
                self.rel_rem_x = 0.0;
                self.rel_rem_y = 0.0;
                self.seat.unlock_pointer();
                self.session.apply_capture_step(Step::Leave { had_mouse });
                self.sync_shortcuts_inhibit(qh);
                self.sync_captured_cursor();
                self.refresh_cursor();
                self.overlay_dirty = true;
            }
            Step::Nothing => {}
        }
    }

    pub(super) fn handle_shortcut(&mut self, sc: HostShortcut, qh: &QueueHandle<Self>) {
        match sc {
            HostShortcut::ToggleCapture => {
                let (next, step) = self.session.capture.toggled();
                self.session.capture = next;
                self.apply_capture(step, qh);
            }
            HostShortcut::ToggleFullscreen => self.toggle_fullscreen(None),
            HostShortcut::ToggleOverlay => {
                self.session.toggle_overlay();
                self.overlay_dirty = true;
            }
            HostShortcut::ReleaseAndUnfullscreen => {
                let (next, step) = self.session.capture.dropped();
                self.session.capture = next;
                self.apply_capture(step, qh);
                if self.fullscreen {
                    self.toggle_fullscreen(None);
                }
                if let Some(surf) = &self.surface {
                    self.seat.set_shortcuts_inhibited(false, self.shortcuts_inhibit_mgr.as_ref(), surf, qh);
                }
            }
        }
    }

    pub(super) fn handle_bar_hit(&mut self, hit: Hit, qh: &QueueHandle<Self>) {
        match hit {
            Hit::Capture => self.handle_shortcut(HostShortcut::ToggleCapture, qh),
            Hit::Fullscreen => self.toggle_fullscreen(None),
            Hit::More => {
                self.session.bar.menu_open = !self.session.bar.menu_open;
                self.overlay_dirty = true;
            }
            Hit::Minimize => {
                if let Some(tl) = &self.toplevel {
                    tl.set_minimized();
                }
            }
            Hit::Maximize => {
                if let Some(tl) = &self.toplevel {
                    if self.maximized {
                        tl.unset_maximized();
                    } else {
                        tl.set_maximized();
                    }
                }
            }
            Hit::Close => self.session.running = false,
            Hit::Drag | Hit::Guest | Hit::Edge(_) => {}
        }
    }

    pub(super) fn handle_menu_action(&mut self, action: MenuAction, qh: &QueueHandle<Self>) {
        match action {
            MenuAction::FullscreenOn(idx) => {
                let out =
                    self.output_order.get(idx).and_then(|id| self.outputs.get(id)).map(|o| o.wl.clone());
                self.set_fullscreen(true, out.as_ref());
            }
            MenuAction::ToggleOverlay => self.session.toggle_overlay(),
            MenuAction::ToggleBarHides => self.session.toggle_bar_hides(),
            MenuAction::Settings => {
                self.ask_app_with_activation(AppRequest::Settings(self.session.machine.id.clone()), qh);
            }
            MenuAction::Report => self.ask_app_with_activation(AppRequest::Report, qh),
            MenuAction::ShutDown => self.session.launch_task("stop"),
            MenuAction::ForceOff => self.session.bar.confirm_force_off = true,
        }
        self.overlay_dirty = true;
    }

    fn ask_app_with_activation(&mut self, req: AppRequest, qh: &QueueHandle<Self>) {
        if let (Some(act), Some(surf), Some(seat)) = (&self.activation, &self.surface, &self.seat.seat) {
            self.pending_app_request = Some(req);
            let tok = act.get_activation_token(qh, ());
            tok.set_serial(self.seat.last_input_serial, seat);
            tok.set_surface(surf);
            tok.commit();
        } else {
            self.session.ask_app(&req, None);
        }
    }

    fn toggle_fullscreen(&mut self, output: Option<&WlOutput>) {
        self.set_fullscreen(!self.fullscreen, output);
    }

    fn set_fullscreen(&mut self, on: bool, output: Option<&WlOutput>) {
        if let Some(tl) = &self.toplevel {
            if on {
                tl.set_fullscreen(output);
            } else {
                tl.unset_fullscreen();
            }
        }
    }

    /// Fills the monitor another start asked for, by its connector's name, or the one the window is on.
    pub(super) fn show(&mut self, showing: &Showing) {
        if showing.fullscreen {
            let output = self.output_named(showing.output.as_deref());
            self.set_fullscreen(true, output.as_ref());
        }
    }

    /// The monitor with this connector's name, if the desktop has one.
    pub(super) fn output_named(&self, name: Option<&str>) -> Option<WlOutput> {
        let name = name?;
        self.outputs.values().find(|output| output.connector == name).map(|output| output.wl.clone())
    }

    pub(super) fn raise_window(&mut self, token: Option<&str>) {
        if let (Some(act), Some(surf), Some(tok)) = (&self.activation, &self.surface, token) {
            act.activate(tok.to_owned(), surf);
        }
    }

    pub(super) fn save_window_state(&self) {
        if self.fullscreen {
            return;
        }
        let _ = size::remember(
            &self.session.context,
            &self.session.machine.id,
            (self.width, self.height),
            self.maximized,
            self.session.opened,
        );
    }
}

pub(super) fn resize_edge_at(x: f32, y: f32, w: f32, h: f32) -> Option<xdg_toplevel::ResizeEdge> {
    let left = x < RESIZE_EDGE_PX;
    let right = x >= w - RESIZE_EDGE_PX;
    let top = y < RESIZE_EDGE_PX;
    let bottom = y >= h - RESIZE_EDGE_PX;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(xdg_toplevel::ResizeEdge::TopLeft),
        (_, true, true, _) => Some(xdg_toplevel::ResizeEdge::TopRight),
        (true, _, _, true) => Some(xdg_toplevel::ResizeEdge::BottomLeft),
        (_, true, _, true) => Some(xdg_toplevel::ResizeEdge::BottomRight),
        (true, _, _, _) => Some(xdg_toplevel::ResizeEdge::Left),
        (_, true, _, _) => Some(xdg_toplevel::ResizeEdge::Right),
        (_, _, true, _) => Some(xdg_toplevel::ResizeEdge::Top),
        (_, _, _, true) => Some(xdg_toplevel::ResizeEdge::Bottom),
        _ => None,
    }
}
