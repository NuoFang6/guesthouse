//! X11 window-management helpers: CSD edge/corner hit-testing, EWMH `_NET_WM_MOVERESIZE`
//! directions, standard cursor font glyphs, `WM_NORMAL_HINTS` minimum size, and `_NET_WM_STATE`
//! synchronization.

use super::X11Screen;
use super::clipboard::X11Atoms;
use crate::bar_state::MenuAction;
use crate::session::capture_state::Step;
use crate::wayland::input::HostShortcut;
use guesthouse_app_core::screen::app_request::AppRequest;
use guesthouse_basics::screen_bar::{Edge, Hit};
use std::time::Instant;
use x11rb::connection::Connection;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageData, ClientMessageEvent, ConnectionExt, EventMask, Window,
};
use x11rb::xcb_ffi::XCBConnection;

const NET_WM_STATE_REMOVE: u32 = 0;
const NET_WM_STATE_ADD: u32 = 1;

pub(super) enum UiClick {
    PassThrough,
    Consumed,
    WmAction,
}

/// EWMH `_NET_WM_MOVERESIZE` directions.
pub const NET_WM_MOVERESIZE_SIZE_TOPLEFT: u32 = 0;
pub const NET_WM_MOVERESIZE_SIZE_TOP: u32 = 1;
pub const NET_WM_MOVERESIZE_SIZE_TOPRIGHT: u32 = 2;
pub const NET_WM_MOVERESIZE_SIZE_RIGHT: u32 = 3;
pub const NET_WM_MOVERESIZE_SIZE_BOTTOMRIGHT: u32 = 4;
pub const NET_WM_MOVERESIZE_SIZE_BOTTOM: u32 = 5;
pub const NET_WM_MOVERESIZE_SIZE_BOTTOMLEFT: u32 = 6;
pub const NET_WM_MOVERESIZE_SIZE_LEFT: u32 = 7;
pub const NET_WM_MOVERESIZE_MOVE: u32 = 8;

/// Standard X11 `cursor` font glyph indices (`X11/cursorfont.h`).
pub const XC_BOTTOM_LEFT_CORNER: u16 = 12;
pub const XC_BOTTOM_RIGHT_CORNER: u16 = 14;
pub const XC_BOTTOM_SIDE: u16 = 16;
pub const XC_LEFT_PTR: u16 = 68;
pub const XC_LEFT_SIDE: u16 = 70;
pub const XC_RIGHT_SIDE: u16 = 96;
pub const XC_TOP_LEFT_CORNER: u16 = 134;
pub const XC_TOP_RIGHT_CORNER: u16 = 136;
pub const XC_TOP_SIDE: u16 = 138;

/// X11 physical-pixel border and corner hit zones for client-side resizing.
const RESIZE_EDGE_PX: i32 = 8;
const RESIZE_CORNER_PX: i32 = 20;

/// Returns which window edge or corner `(x, y)` lies on, for a window of size `width` x `height`.
pub fn resize_edge_at(x: f32, y: f32, width: i32, height: i32) -> Option<Edge> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let left = xi < RESIZE_EDGE_PX;
    let right = xi >= width - RESIZE_EDGE_PX;
    let top = yi < RESIZE_EDGE_PX;
    let bottom = yi >= height - RESIZE_EDGE_PX;
    let left_corner = xi < RESIZE_CORNER_PX;
    let right_corner = xi >= width - RESIZE_CORNER_PX;
    let top_corner = yi < RESIZE_CORNER_PX;
    let bottom_corner = yi >= height - RESIZE_CORNER_PX;
    match () {
        _ if (top && left_corner) || (left && top_corner) => Some(Edge::TopLeft),
        _ if (top && right_corner) || (right && top_corner) => Some(Edge::TopRight),
        _ if (bottom && left_corner) || (left && bottom_corner) => Some(Edge::BottomLeft),
        _ if (bottom && right_corner) || (right && bottom_corner) => Some(Edge::BottomRight),
        _ if left => Some(Edge::Left),
        _ if right => Some(Edge::Right),
        _ if top => Some(Edge::Top),
        _ if bottom => Some(Edge::Bottom),
        _ => None,
    }
}

pub fn edge_to_moveresize(edge: Edge) -> u32 {
    match edge {
        Edge::TopLeft => NET_WM_MOVERESIZE_SIZE_TOPLEFT,
        Edge::Top => NET_WM_MOVERESIZE_SIZE_TOP,
        Edge::TopRight => NET_WM_MOVERESIZE_SIZE_TOPRIGHT,
        Edge::Right => NET_WM_MOVERESIZE_SIZE_RIGHT,
        Edge::BottomRight => NET_WM_MOVERESIZE_SIZE_BOTTOMRIGHT,
        Edge::Bottom => NET_WM_MOVERESIZE_SIZE_BOTTOM,
        Edge::BottomLeft => NET_WM_MOVERESIZE_SIZE_BOTTOMLEFT,
        Edge::Left => NET_WM_MOVERESIZE_SIZE_LEFT,
    }
}

pub fn edge_to_cursor_glyph(edge: Edge) -> u16 {
    match edge {
        Edge::TopLeft => XC_TOP_LEFT_CORNER,
        Edge::Top => XC_TOP_SIDE,
        Edge::TopRight => XC_TOP_RIGHT_CORNER,
        Edge::Right => XC_RIGHT_SIDE,
        Edge::BottomRight => XC_BOTTOM_RIGHT_CORNER,
        Edge::Bottom => XC_BOTTOM_SIDE,
        Edge::BottomLeft => XC_BOTTOM_LEFT_CORNER,
        Edge::Left => XC_LEFT_SIDE,
    }
}

/// Sets `WM_NORMAL_HINTS` with a minimum size so X11 WMs know the window is freely resizable
/// down to `(min_w, min_h)`.
pub fn set_min_size_hints(conn: &XCBConnection, window: Window, min_w: i32, min_h: i32) {
    let mut hints = WmSizeHints::new();
    hints.min_size = Some((min_w, min_h));
    let _ = hints.set_normal_hints(conn, window);
}

/// Reads `_NET_WM_STATE` from `window` and returns `(fullscreen, maximized)`.
pub fn read_wm_state(conn: &XCBConnection, window: Window, atoms: &X11Atoms) -> Option<(bool, bool)> {
    let reply =
        conn.get_property(false, window, atoms.net_wm_state, AtomEnum::ATOM, 0, 64).ok()?.reply().ok()?;
    let states: Vec<u32> = reply.value32()?.collect();
    let fullscreen = states.contains(&atoms.net_wm_state_fullscreen);
    let max_v = states.contains(&atoms.net_wm_state_maximized_vert);
    let max_h = states.contains(&atoms.net_wm_state_maximized_horz);
    Some((fullscreen, max_v && max_h))
}

impl X11Screen {
    pub(super) fn on_pointer_motion(&mut self, x: f32, y: f32) {
        if self.session.capture.held() {
            return;
        }
        if !self.session.buttons_down.is_empty() {
            let px = f64::from(x - self.placement.x);
            let py = f64::from(y - self.placement.y);
            self.session.send_abs_motion(px, py, self.placement.width, self.placement.height);
            return;
        }
        let sit = self.session.bar.situation();
        let over_pill = self.session.bar.bar_shown() && self.session.bar.layout.pill.contains(x, y);
        let over_menu = self.session.bar.menu_open && self.session.bar.menu_rect.contains(x, y);
        let over_ui = over_pill || over_menu || self.session.bar.confirm_force_off;

        let bar_bottom = self.session.bar.layout.bottom().round() as i32;
        if self.session.bar.bar.pointer_at(y.round() as i32, bar_bottom, sit, Instant::now()) {
            self.overlay_dirty = true;
        }
        let new_hov = if over_pill {
            match self.session.bar.layout.hit(x, y) {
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
            let hm = self.session.bar.hit_menu(x, y);
            if self.session.bar.hovered_menu != hm {
                self.session.bar.hovered_menu = hm;
                self.overlay_dirty = true;
            }
        }
        if self.session.bar.confirm_force_off {
            let hc = self.session.bar.hit_confirm(x, y, self.width as f32, self.height as f32);
            if self.session.bar.hovered_confirm != hc {
                self.session.bar.hovered_confirm = hc;
                self.overlay_dirty = true;
            }
        }
        if over_ui {
            self.input.set_override_cursor(&self.conn, self.window, Some(XC_LEFT_PTR));
            return;
        }
        if !self.fullscreen
            && !self.maximized
            && let Some(edge) = resize_edge_at(x, y, self.width, self.height)
        {
            self.input.set_override_cursor(&self.conn, self.window, Some(edge_to_cursor_glyph(edge)));
            return;
        }
        self.input.set_override_cursor(&self.conn, self.window, None);
        let px = f64::from(x - self.placement.x);
        let py = f64::from(y - self.placement.y);
        self.session.send_abs_motion(px, py, self.placement.width, self.placement.height);
    }

    pub(super) fn handle_ui_click(&mut self, x: f32, y: f32, root_x: i16, root_y: i16) -> UiClick {
        if self.session.bar.confirm_force_off {
            if let Some(confirmed) = self.session.bar.hit_confirm(x, y, self.width as f32, self.height as f32)
            {
                self.session.bar.confirm_force_off = false;
                if confirmed {
                    self.session.launch_task("force-off");
                }
                self.overlay_dirty = true;
            }
            return UiClick::Consumed;
        }
        if self.session.bar.menu_open {
            if let Some(idx) = self.session.bar.hit_menu(x, y)
                && let Some(action) = self.session.bar.menu_items.get(idx).map(|i| i.action.clone())
            {
                self.session.bar.menu_open = false;
                self.handle_menu_action(action);
                return UiClick::Consumed;
            }
            if !self.session.bar.layout.pill.contains(x, y) {
                self.session.bar.menu_open = false;
                self.overlay_dirty = true;
                return UiClick::Consumed;
            }
        }
        if self.session.bar.bar_shown()
            && let Some(hit) = self.session.bar.layout.hit(x, y)
        {
            match hit {
                Hit::Drag => {
                    if !self.fullscreen {
                        self.send_wm_moveresize(root_x, root_y, NET_WM_MOVERESIZE_MOVE);
                        return UiClick::WmAction;
                    }
                    return UiClick::Consumed;
                }
                Hit::Capture => {
                    self.handle_shortcut(HostShortcut::ToggleCapture);
                    return UiClick::Consumed;
                }
                Hit::Fullscreen => {
                    self.set_fullscreen(!self.fullscreen);
                    return UiClick::Consumed;
                }
                Hit::More => {
                    self.session.bar.menu_open = !self.session.bar.menu_open;
                    self.overlay_dirty = true;
                    return UiClick::Consumed;
                }
                Hit::Minimize => {
                    let _ = self.conn.unmap_window(self.window);
                    let _ = self.conn.flush();
                    return UiClick::Consumed;
                }
                Hit::Maximize => {
                    self.set_maximized(!self.maximized);
                    return UiClick::Consumed;
                }
                Hit::Close => {
                    self.session.running = false;
                    return UiClick::Consumed;
                }
                Hit::Guest | Hit::Edge(_) => {}
            }
        }
        if !self.fullscreen
            && !self.maximized
            && let Some(edge) = resize_edge_at(x, y, self.width, self.height)
        {
            self.send_wm_moveresize(root_x, root_y, edge_to_moveresize(edge));
            return UiClick::WmAction;
        }
        UiClick::PassThrough
    }

    fn handle_menu_action(&mut self, action: MenuAction) {
        match action {
            MenuAction::FullscreenOn(_) => self.set_fullscreen(true),
            MenuAction::ToggleOverlay => self.session.toggle_overlay(),
            MenuAction::ToggleBarHides => self.session.toggle_bar_hides(),
            MenuAction::Settings => {
                self.session.ask_app(&AppRequest::Settings(self.session.machine.id.clone()), None)
            }
            MenuAction::Report => self.session.ask_app(&AppRequest::Report, None),
            MenuAction::ShutDown => self.session.launch_task("stop"),
            MenuAction::ForceOff => self.session.bar.confirm_force_off = true,
        }
        self.overlay_dirty = true;
    }

    pub(super) fn handle_shortcut(&mut self, sc: HostShortcut) {
        match sc {
            HostShortcut::ToggleCapture => {
                let (next, step) = self.session.capture.toggled();
                self.session.capture = next;
                self.apply_capture(step);
            }
            HostShortcut::ToggleFullscreen => self.set_fullscreen(!self.fullscreen),
            HostShortcut::ToggleOverlay => {
                self.session.toggle_overlay();
                self.overlay_dirty = true;
            }
            HostShortcut::ReleaseAndUnfullscreen => {
                let (next, step) = self.session.capture.dropped();
                self.session.capture = next;
                self.apply_capture(step);
                if self.fullscreen {
                    self.set_fullscreen(false);
                }
                self.input.set_keyboard_grab(&self.conn, self.window, false);
            }
        }
    }

    pub(super) fn apply_capture(&mut self, step: Step) {
        match step {
            Step::Ask => {
                if self.input.grab_pointer(&self.conn, self.window) {
                    let alive = self.session.guest_input.as_ref().is_some_and(|g| g.alive());
                    let (next, s2) = self.session.capture.followed(true, false, alive);
                    self.session.capture = next;
                    self.apply_capture(s2);
                } else {
                    let (next, s2) = self.session.capture.dropped();
                    self.session.capture = next;
                    self.session.apply_capture_step(s2);
                }
            }
            Step::Enter => {
                self.session.apply_capture_step(Step::Enter);
                self.input.set_keyboard_grab(
                    &self.conn,
                    self.window,
                    self.session.should_inhibit_shortcuts(),
                );
                self.overlay_dirty = true;
            }
            Step::Leave { had_mouse } => {
                self.input.ungrab_pointer(&self.conn, self.window);
                self.session.apply_capture_step(Step::Leave { had_mouse });
                self.input.set_keyboard_grab(
                    &self.conn,
                    self.window,
                    self.session.should_inhibit_shortcuts(),
                );
                self.overlay_dirty = true;
            }
            Step::Nothing => {}
        }
    }

    fn send_wm_state(&self, action: u32, prop1: u32, prop2: u32) {
        let msg = ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: self.window,
            type_: self.atoms.net_wm_state,
            data: ClientMessageData::from([action, prop1, prop2, 1, 0]),
        };
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            msg,
        );
        let _ = self.conn.flush();
    }

    fn send_wm_moveresize(&self, rx: i16, ry: i16, dir: u32) {
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        let msg = ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: self.window,
            type_: self.atoms.net_wm_moveresize,
            data: ClientMessageData::from([rx as u32, ry as u32, dir, 1, 1]),
        };
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            msg,
        );
        let _ = self.conn.flush();
    }

    pub(super) fn set_fullscreen(&mut self, on: bool) {
        self.fullscreen = on;
        self.session.bar.fullscreen = on;
        self.session.bar.buttons = crate::theme::pill_buttons(self.session.button_layout.as_deref(), on);
        self.session.bar.bar.dismiss();
        self.session.bar.hovered = None;
        self.session.bar.menu_open = false;
        self.send_wm_state(
            if on { NET_WM_STATE_ADD } else { NET_WM_STATE_REMOVE },
            self.atoms.net_wm_state_fullscreen,
            0,
        );
        self.overlay_dirty = true;
    }

    pub(super) fn set_maximized(&mut self, on: bool) {
        self.maximized = on;
        self.send_wm_state(
            if on { NET_WM_STATE_ADD } else { NET_WM_STATE_REMOVE },
            self.atoms.net_wm_state_maximized_vert,
            self.atoms.net_wm_state_maximized_horz,
        );
    }

    pub(super) fn sync_wm_state(&mut self) {
        let Some((fullscreen, maximized)) = read_wm_state(&self.conn, self.window, &self.atoms) else {
            return;
        };
        self.maximized = maximized;
        if self.fullscreen != fullscreen {
            self.fullscreen = fullscreen;
            self.session.bar.fullscreen = fullscreen;
            self.session.bar.buttons =
                crate::theme::pill_buttons(self.session.button_layout.as_deref(), fullscreen);
            self.overlay_dirty = true;
        }
    }

    pub(super) fn raise_window(&self) {
        let msg = ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: self.window,
            type_: self.atoms.net_active_window,
            data: ClientMessageData::from([1, x11rb::CURRENT_TIME, 0, 0, 0]),
        };
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            msg,
        );
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_edge_detects_all_corners_and_edges() {
        let (w, h) = (1920, 1080);
        assert_eq!(resize_edge_at(0.0, 0.0, w, h), Some(Edge::TopLeft));
        assert_eq!(resize_edge_at(15.0, 3.0, w, h), Some(Edge::TopLeft));
        assert_eq!(resize_edge_at(3.0, 15.0, w, h), Some(Edge::TopLeft));
        assert_eq!(resize_edge_at(1919.0, 2.0, w, h), Some(Edge::TopRight));
        assert_eq!(resize_edge_at(2.0, 1079.0, w, h), Some(Edge::BottomLeft));
        assert_eq!(resize_edge_at(1915.0, 1075.0, w, h), Some(Edge::BottomRight));
        assert_eq!(resize_edge_at(1905.0, 1079.0, w, h), Some(Edge::BottomRight));
        assert_eq!(resize_edge_at(960.0, 2.0, w, h), Some(Edge::Top));
        assert_eq!(resize_edge_at(960.0, 1075.0, w, h), Some(Edge::Bottom));
        assert_eq!(resize_edge_at(2.0, 540.0, w, h), Some(Edge::Left));
        assert_eq!(resize_edge_at(1915.0, 540.0, w, h), Some(Edge::Right));
        assert_eq!(resize_edge_at(50.0, 50.0, w, h), None);
        assert_eq!(resize_edge_at(15.0, 15.0, w, h), None);
    }

    #[test]
    fn moveresize_and_cursor_glyphs_cover_all_edges() {
        let all = [
            (Edge::TopLeft, NET_WM_MOVERESIZE_SIZE_TOPLEFT, XC_TOP_LEFT_CORNER),
            (Edge::Top, NET_WM_MOVERESIZE_SIZE_TOP, XC_TOP_SIDE),
            (Edge::TopRight, NET_WM_MOVERESIZE_SIZE_TOPRIGHT, XC_TOP_RIGHT_CORNER),
            (Edge::Right, NET_WM_MOVERESIZE_SIZE_RIGHT, XC_RIGHT_SIDE),
            (Edge::BottomRight, NET_WM_MOVERESIZE_SIZE_BOTTOMRIGHT, XC_BOTTOM_RIGHT_CORNER),
            (Edge::Bottom, NET_WM_MOVERESIZE_SIZE_BOTTOM, XC_BOTTOM_SIDE),
            (Edge::BottomLeft, NET_WM_MOVERESIZE_SIZE_BOTTOMLEFT, XC_BOTTOM_LEFT_CORNER),
            (Edge::Left, NET_WM_MOVERESIZE_SIZE_LEFT, XC_LEFT_SIDE),
        ];
        for (edge, dir, glyph) in all {
            assert_eq!(edge_to_moveresize(edge), dir);
            assert_eq!(edge_to_cursor_glyph(edge), glyph);
        }
    }
}
