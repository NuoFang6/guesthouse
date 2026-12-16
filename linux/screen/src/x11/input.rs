//! X11 XI2 raw motion (`XI_RawMotion`), pointer lock (`XGrabPointer` confine + `XFixesHideCursor`),
//! keyboard grab (`XGrabKeyboard`), `XRender` custom guest cursor, and `xkbcommon` shortcuts.

use crate::frames::guest_cursor::CursorPicture;
use crate::wayland::input::{HostShortcut, match_keysym};
use std::collections::HashMap;
use x11rb::connection::Connection;
use x11rb::protocol::render::{self, ConnectionExt as RenderExt};
use x11rb::protocol::xfixes::ConnectionExt as XFixesExt;
use x11rb::protocol::xinput::{self, ConnectionExt as XInputExt, EventMask as XiEventMask, XIEventMask};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt, Cursor, EventMask, Font, GrabMode, GrabStatus, ImageFormat,
    KeyButMask, Window,
};
use x11rb::xcb_ffi::XCBConnection;
use xkbcommon::xkb;

pub struct X11Input {
    pub xi_opcode: Option<u8>,
    pub pointer_grabbed: bool,
    pub keyboard_grabbed: bool,
    pub cursor_hidden: bool,
    custom_cursor: Option<Cursor>,
    cursor_font: Option<Font>,
    glyph_cursors: HashMap<u16, Cursor>,
    override_glyph: Option<u16>,
    render_argb32: Option<u32>,
    xkb_ctx: xkb::Context,
    xkb_keymap: Option<xkb::Keymap>,
    xkb_state: Option<xkb::State>,
}

impl X11Input {
    pub fn new(conn: &XCBConnection, root: Window) -> Self {
        // Initialize XInput2 for raw relative mouse motion (`XI_RawMotion`).
        let xi_opcode = conn
            .query_extension(b"XInputExtension")
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| r.present)
            .map(|r| r.major_opcode);
        if xi_opcode.is_some() {
            let _ = conn.xinput_xi_query_version(2, 2).ok().and_then(|c| c.reply().ok());
            let mask = XiEventMask {
                deviceid: xinput::Device::ALL_MASTER.into(),
                mask: vec![XIEventMask::RAW_MOTION],
            };
            let _ = conn.xinput_xi_select_events(root, &[mask]);
        }

        // Initialize XFixes for HideCursor/ShowCursor.
        let _ = conn.xfixes_query_version(4, 0).ok().and_then(|c| c.reply().ok());

        // Locate XRender ARGB32 pictformat for custom guest cursors.
        let render_argb32 =
            conn.render_query_pict_formats().ok().and_then(|c| c.reply().ok()).and_then(|pf| {
                pf.formats
                    .iter()
                    .find(|f| {
                        f.depth == 32
                            && f.type_ == render::PictType::DIRECT
                            && f.direct.alpha_mask == 0xff
                            && f.direct.red_shift == 16
                            && f.direct.green_shift == 8
                            && f.direct.blue_shift == 0
                    })
                    .map(|f| f.id)
            });

        // Build xkbcommon keymap for host shortcut detection.
        let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let xkb_keymap =
            xkb::Keymap::new_from_names(&xkb_ctx, "", "", "", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS);
        let xkb_state = xkb_keymap.as_ref().map(xkb::State::new);

        let cursor_font = conn.generate_id().ok().filter(|&font| conn.open_font(font, b"cursor").is_ok());
        Self {
            xi_opcode,
            pointer_grabbed: false,
            keyboard_grabbed: false,
            cursor_hidden: false,
            custom_cursor: None,
            cursor_font,
            glyph_cursors: HashMap::new(),
            override_glyph: None,
            render_argb32,
            xkb_ctx,
            xkb_keymap,
            xkb_state,
        }
    }

    /// Detects host shortcuts (`Ctrl+Alt+M/Return/P/G`) from an X11 keycode & modifier mask.
    pub fn match_shortcut(&self, x11_keycode: u8, state: KeyButMask) -> Option<HostShortcut> {
        let ctrl = state.contains(KeyButMask::CONTROL);
        let alt = state.contains(KeyButMask::MOD1);
        let shift = state.contains(KeyButMask::SHIFT);
        let super_key = state.contains(KeyButMask::MOD4);
        if !(ctrl && alt && !shift && !super_key) {
            return None;
        }
        if let Some(st) = &self.xkb_state {
            let sym = st.key_get_one_sym(xkb::Keycode::new(u32::from(x11_keycode))).raw();
            return match_keysym(sym);
        }
        None
    }

    pub fn grab_pointer(&mut self, conn: &XCBConnection, win: Window) -> bool {
        if self.pointer_grabbed {
            return true;
        }
        let mask = EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
        let ok = conn
            .grab_pointer(
                false,
                win,
                mask,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                win,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS);
        if ok {
            self.pointer_grabbed = true;
            self.set_cursor_hidden(conn, win, true);
            let _ = conn.flush();
        }
        ok
    }

    pub fn ungrab_pointer(&mut self, conn: &XCBConnection, win: Window) {
        if self.pointer_grabbed {
            let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
            self.pointer_grabbed = false;
            self.set_cursor_hidden(conn, win, false);
            let _ = conn.flush();
        }
    }

    pub fn set_keyboard_grab(&mut self, conn: &XCBConnection, win: Window, grab: bool) {
        if grab == self.keyboard_grabbed {
            return;
        }
        if grab {
            let ok = conn
                .grab_keyboard(false, win, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|r| r.status == GrabStatus::SUCCESS);
            self.keyboard_grabbed = ok;
        } else {
            let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
            self.keyboard_grabbed = false;
        }
        let _ = conn.flush();
    }

    pub fn set_cursor_hidden(&mut self, conn: &XCBConnection, win: Window, hidden: bool) {
        if hidden == self.cursor_hidden {
            return;
        }
        if hidden {
            let _ = conn.xfixes_hide_cursor(win);
        } else {
            let _ = conn.xfixes_show_cursor(win);
        }
        self.cursor_hidden = hidden;
        let _ = conn.flush();
    }

    /// Shows a standard X11 cursor font glyph (resize edge/corner or default UI pointer), or
    /// restores the active guest cursor when `glyph` is `None`.
    pub fn set_override_cursor(&mut self, conn: &XCBConnection, win: Window, glyph: Option<u16>) {
        if self.override_glyph == glyph {
            return;
        }
        self.override_glyph = glyph;
        let cursor = match glyph {
            Some(g) => self.glyph_cursor(conn, g).unwrap_or(x11rb::NONE),
            None => self.custom_cursor.unwrap_or(x11rb::NONE),
        };
        let _ = conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().cursor(cursor));
        let _ = conn.flush();
    }

    fn glyph_cursor(&mut self, conn: &XCBConnection, glyph: u16) -> Option<Cursor> {
        if let Some(&c) = self.glyph_cursors.get(&glyph) {
            return Some(c);
        }
        let font = self.cursor_font?;
        let cursor = conn.generate_id().ok()?;
        if conn
            .create_glyph_cursor(cursor, font, font, glyph, glyph + 1, 0, 0, 0, 65535, 65535, 65535)
            .is_ok()
        {
            self.glyph_cursors.insert(glyph, cursor);
            Some(cursor)
        } else {
            None
        }
    }

    /// Uploads a custom ARGB guest cursor via XRender `CreateCursor` and applies it to `win`
    /// unless a host UI or resize cursor override is active.
    pub fn apply_guest_cursor(&mut self, conn: &XCBConnection, win: Window, pic: Option<&CursorPicture>) {
        if let Some(old) = self.custom_cursor.take() {
            if self.override_glyph.is_none() {
                let _ =
                    conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().cursor(x11rb::NONE));
            }
            let _ = conn.free_cursor(old);
        }
        let (Some(pic), Some(fmt)) = (pic, self.render_argb32) else {
            let _ = conn.flush();
            return;
        };
        if pic.width == 0 || pic.height == 0 || pic.width > 256 || pic.height > 256 {
            return;
        }
        let Ok(pixmap) = conn.generate_id() else { return };
        let Ok(gc) = conn.generate_id() else { return };
        let Ok(picture) = conn.generate_id() else { return };
        let Ok(cursor) = conn.generate_id() else { return };

        if conn.create_pixmap(32, pixmap, win, pic.width as u16, pic.height as u16).is_ok()
            && conn.create_gc(gc, pixmap, &Default::default()).is_ok()
            && conn
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    pixmap,
                    gc,
                    pic.width as u16,
                    pic.height as u16,
                    0,
                    0,
                    0,
                    32,
                    &pic.pixels,
                )
                .is_ok()
            && conn.render_create_picture(picture, pixmap, fmt, &Default::default()).is_ok()
            && conn
                .render_create_cursor(cursor, picture, pic.hot_x.max(0) as u16, pic.hot_y.max(0) as u16)
                .is_ok()
        {
            if self.override_glyph.is_none() {
                let _ = conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().cursor(cursor));
            }
            self.custom_cursor = Some(cursor);
        }
        let _ = conn.render_free_picture(picture);
        let _ = conn.free_gc(gc);
        let _ = conn.free_pixmap(pixmap);
        let _ = conn.flush();
    }

    pub fn keep_context_alive(&self) {
        let _ = (&self.xkb_ctx, &self.xkb_keymap);
    }
}

/// Decodes fixed-point 32.32 XI2 raw motion valuators into integer `(dx, dy)` deltas.
pub fn decode_xi_raw_motion(ev: &xinput::RawMotionEvent, rem_x: &mut f64, rem_y: &mut f64) -> (i64, i64) {
    let mut vals = ev.axisvalues_raw.iter();
    let mut dx = 0.0;
    let mut dy = 0.0;
    if let Some(&mask) = ev.valuator_mask.first() {
        if (mask & 1) != 0
            && let Some(v) = vals.next()
        {
            dx = f64::from(v.integral) + f64::from(v.frac) / 4_294_967_296.0;
        }
        if (mask & 2) != 0
            && let Some(v) = vals.next()
        {
            dy = f64::from(v.integral) + f64::from(v.frac) / 4_294_967_296.0;
        }
    }
    *rem_x += dx;
    *rem_y += dy;
    let ix = rem_x.trunc() as i64;
    let iy = rem_y.trunc() as i64;
    *rem_x -= ix as f64;
    *rem_y -= iy as f64;
    (ix, iy)
}
