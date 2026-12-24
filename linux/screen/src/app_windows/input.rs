//! The pointer, buttons and keys of the app windows, as the guest is told them.

use super::dispatch::BLUR_AFTER;
use super::dispatch::apply_hover_cursor;
use super::hub::AppWindowsHub;
use super::plan::{HostChange, focus_request, follow_host_state, point_for, tablet_value};
use super::view::ViewRole;
use crate::session::{abs_flush_due, wheel_steps};
use guesthouse_app_core::app_windows::{Request, Surface};
use guesthouse_app_core::input::TABLET;
use std::time::Instant;
use wayland_client::QueueHandle;

impl AppWindowsHub {
    pub(super) fn on_toplevel_state_changed(&mut self, sid: u32) {
        let change = self.views.get_mut(&sid).map(|v| {
            let (next, hc) = follow_host_state(v.presence, v.is_activated(), v.is_suspended());
            v.presence = next;
            (v.cell_id.clone(), hc, matches!(v.role, ViewRole::Secure { .. }))
        });
        if let Some((cell_id, hc, is_sec)) = change
            && !is_sec
        {
            match hc {
                HostChange::Restore => {
                    self.send_request(Request::Restore { id: cell_id });
                }
                HostChange::Nothing => {}
            }
        }
    }

    pub(super) fn on_surface_focused(&mut self, sid: u32) {
        if let Some(view) = self.views.get(&sid)
            && !matches!(view.role, ViewRole::Secure { .. })
            && let Some(req) = focus_request(None, &view.cell)
        {
            self.send_request(req);
        }
    }

    /// The compositor has let go of a window it moved or sized for the user, and the keyboard comes back
    /// a moment after the pointer.
    pub(super) fn drag_is_over(&mut self) {
        if std::mem::take(&mut self.dragging) {
            self.blur_at = self.blur_at.map(|_| Instant::now() + BLUR_AFTER);
        }
    }

    /// The user has gone to something that isn't one of the guest's windows: the guest hears of it, so
    /// that an open menu closes and its window no longer looks like the one in use.
    pub(super) fn tell_blur(&mut self) {
        // While the compositor moves or sizes a window it can have the keyboard, and gives it back.
        if self.dragging || self.blur_at.is_none_or(|at| Instant::now() < at) {
            return;
        }
        self.blur_at = None;
        if self.focused_surface.is_none() && self.secure_surface.is_none() && !self.paused {
            self.send_request(Request::Blur);
        }
    }

    pub(super) fn on_pointer_move(&mut self, sid: u32, x: f64, y: f64, qh: &QueueHandle<Self>) {
        if self.buttons_down.is_empty() {
            apply_hover_cursor(self, sid, x, y, qh);
        }
        if let Some(pt) = self.guest_point_for(sid, x, y) {
            let pos = (tablet_value(pt.x, self.screen_size.w), tablet_value(pt.y, self.screen_size.h));
            if self.pending_abs == Some(pos) || (self.pending_abs.is_none() && self.last_pointer == Some(pos))
            {
                return;
            }
            self.pending_abs = Some(pos);
            self.flush_pending_abs_if_due();
        }
    }

    pub(super) fn flush_pending_abs_if_due(&mut self) {
        if self.pending_abs.is_some() && abs_flush_due(self.last_abs_sent, Instant::now()) {
            self.flush_pending_abs_now();
        }
    }

    pub(super) fn flush_pending_abs_now(&mut self) {
        let Some(pos) = self.pending_abs else { return };
        let Some(guest) = self.guest_input.as_mut() else { return };
        if !guest.knows_mice() {
            return;
        }
        self.pending_abs = None;
        if !self.guest_tablet_primed {
            guest.point_with(TABLET);
            self.guest_tablet_primed = true;
        }
        if self.last_pointer != Some(pos) {
            self.last_pointer = Some(pos);
            self.last_abs_sent = Some(Instant::now());
            guest.move_to(pos.0, pos.1);
            guest.flush();
        }
    }

    pub(super) fn handle_button(&mut self, sid: u32, name: &'static str, down: bool) {
        if down {
            self.on_surface_focused(sid);
        }
        self.pending_abs = None;
        if let Some(pt) = self.guest_point_for(sid, self.seat.pointer_x, self.seat.pointer_y)
            && let Some(guest) = self.guest_input.as_mut()
        {
            let pos = (tablet_value(pt.x, self.screen_size.w), tablet_value(pt.y, self.screen_size.h));
            self.last_pointer = Some(pos);
            self.last_abs_sent = Some(Instant::now());
            guest.move_to(pos.0, pos.1);
            guest.button(name, down);
            guest.flush();
            if down {
                self.buttons_down.insert(name);
            } else {
                self.buttons_down.remove(name);
            }
        }
    }

    pub(super) fn handle_key(&mut self, evdev: u32, down: bool) {
        for (x_code, pressed) in self.super_tap.key(evdev + 8, down) {
            self.send_guest_key(x_code.saturating_sub(8), pressed);
        }
    }

    pub(super) fn send_guest_key(&mut self, evdev: u32, down: bool) {
        if let Some(guest) = self.guest_input.as_mut()
            && (down || self.keys_down.contains(&evdev))
        {
            guest.key(evdev, down);
            guest.flush();
            if down {
                self.keys_down.insert(evdev);
            } else {
                self.keys_down.remove(&evdev);
            }
        }
    }

    pub(super) fn handle_scroll(&mut self, delta: f64, in_pixels: bool) {
        let steps = wheel_steps(&mut self.wheel_rest, delta, in_pixels);
        if steps == 0 {
            return;
        }
        if let Some(guest) = self.guest_input.as_mut() {
            let name = if steps > 0 { "wheel-down" } else { "wheel-up" };
            for _ in 0..steps.unsigned_abs() {
                guest.button(name, true);
                guest.button(name, false);
            }
            guest.flush();
        }
    }

    pub(super) fn release_held_input(&mut self) {
        self.super_tap.forget();
        if let Some(guest) = self.guest_input.as_mut() {
            for &code in &self.keys_down {
                guest.key(code, false);
            }
            for &btn in &self.buttons_down {
                guest.button(btn, false);
            }
            guest.flush();
        }
        self.keys_down.clear();
        self.buttons_down.clear();
    }

    pub(super) fn guest_point_for(
        &self,
        sid: u32,
        x: f64,
        y: f64,
    ) -> Option<guesthouse_app_core::app_windows::Point> {
        let view = self.views.get(&sid)?;
        let surf = Surface::shown(&view.cell, view.scale);
        Some(point_for(&view.cell, surf, Default::default(), x, y, self.screen_size))
    }
}
