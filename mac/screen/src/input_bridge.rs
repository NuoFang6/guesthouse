// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Keyboard, mouse, scroll, pointer capture, hardware cursor, and clipboard helpers.

use crate::chord::{
    MOD_COMMAND, MOD_CONTROL, MOD_OPTION, ReleaseChord, modifier_flag_for_key, send_keys_for_kind,
};
use crate::cursor::{CursorAppearance, GuestCursorGlyph, appearance};
use crate::ffi::{
    GHScreenUIPtr, cstr, gh_screen_prefs_bool, gh_screen_ui_capture_pointer,
    gh_screen_ui_make_first_responder, gh_screen_ui_query_view_metrics, gh_screen_ui_set_capture_badge,
    gh_screen_ui_set_cursor, gh_screen_ui_set_pointer_note, gh_screen_ui_set_toolbar_state,
};
use crate::pasteboard::Bridge;
use crate::sizing::ScreenPrefs;
use guesthouse_core::input::{self, Button, Fit, Input, Pointer};
use guesthouse_core::link::Link;
use guesthouse_core::scroll::Gesture;
use serde_json::Value;
use std::path::PathBuf;

pub struct InputConn {
    pub input: Input,
    pub link: Link,
}

impl InputConn {
    pub fn open(qmp_path: PathBuf) -> Self {
        Self { input: Input::default(), link: Link::open(qmp_path) }
    }

    pub fn send(&self, events: Vec<Value>) {
        if !events.is_empty() {
            self.link.send(input::command(&events));
        }
    }

    pub fn pointer(&mut self, x: f64, y: f64, vw: f64, vh: f64, pw: i32, ph: i32) {
        let fit = Fit {
            view_width: vw,
            view_height: vh,
            picture_width: f64::from(pw),
            picture_height: f64::from(ph),
        };
        let events = self.input.pointer(fit, x, y);
        if !events.is_empty() {
            self.link.send_pointer(input::command(&events));
        }
    }

    pub fn motion(&mut self, dx: f64, dy: f64) {
        if let Some((x, y)) = self.input.motion_delta(dx, dy) {
            self.link.send_motion(x, y);
        }
    }

    pub fn take_pointer(&mut self, taken: bool) -> bool {
        if taken && !self.link.has_mouse() {
            return false;
        }
        let events = self.input.take_pointer(taken);
        self.send(events);
        self.link.point_with(if taken { Pointer::Mouse } else { Pointer::Tablet });
        true
    }
}

// Default keeps the focus gate closed until AppKit reports an active key window.
#[derive(Default)]
pub struct InputState {
    pub conn: Option<InputConn>,
    pub clipboard: Option<Bridge>,
    pub transfers: crate::pasteboard::TransferStatus,
    pub captured: bool,
    pub pointer_taken: bool,
    pub pointer_inside: bool,
    pub live_resizing: bool,
    pub key_window: bool,
    pub cursor_glyph: Option<GuestCursorGlyph>,
    pub cursor_shown: bool,
    pub release_chord: ReleaseChord,
    pub last_pointer_xy: (f64, f64),
    pub machine_kind: String,
    pub machine_name: String,
    pub system_name: String,
    pub note_seq: u64,
}

impl InputState {
    pub fn shortcuts_on_focus() -> bool {
        let suite = ScreenPrefs::shared_suite().map(cstr);
        let sp = suite.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
        unsafe { gh_screen_prefs_bool(sp, cstr(ScreenPrefs::SHORTCUTS_ON_FOCUS_KEY).as_ptr(), true) }
    }

    pub fn handle_capture(&mut self, ui: GHScreenUIPtr) {
        if self.conn.is_none() || self.captured {
            return;
        }
        self.captured = true;
        unsafe {
            gh_screen_ui_make_first_responder(ui, true);
            gh_screen_ui_set_capture_badge(ui, true, self.pointer_taken, cstr(&self.system_name).as_ptr());
        }
    }

    pub fn handle_release(&mut self, ui: GHScreenUIPtr, resigning: bool) {
        self.give_pointer_back(ui);
        if !self.captured {
            return;
        }
        self.captured = false;
        if let Some(conn) = self.conn.as_mut() {
            let ev = conn.input.release_all();
            conn.send(ev);
        }
        unsafe {
            if !resigning {
                gh_screen_ui_make_first_responder(ui, false);
            }
            gh_screen_ui_set_capture_badge(ui, false, false, cstr(&self.system_name).as_ptr());
        }
    }

    pub fn take_pointer(&mut self, ui: GHScreenUIPtr) -> Option<String> {
        if self.pointer_taken || !self.key_window {
            return None;
        }
        let conn = self.conn.as_mut()?;
        if !conn.take_pointer(true) {
            return Some(format!(
                "{} has no mouse for games. A machine started before the app could give it one gets it when it is next started.",
                self.machine_name
            ));
        }
        self.handle_capture(ui);
        self.pointer_taken = true;
        unsafe {
            gh_screen_ui_capture_pointer(ui, true);
            gh_screen_ui_set_capture_badge(ui, true, true, cstr(&self.system_name).as_ptr());
        }
        Some(format!("{} has the pointer · tap ⌃⌥ or ⌃⌘G gives it back", self.machine_name))
    }

    pub fn give_pointer_back(&mut self, ui: GHScreenUIPtr) {
        if !self.pointer_taken {
            return;
        }
        self.pointer_taken = false;
        if let Some(conn) = self.conn.as_mut() {
            let _ = conn.take_pointer(false);
        }
        unsafe {
            gh_screen_ui_capture_pointer(ui, false);
            gh_screen_ui_set_pointer_note(ui, std::ptr::null());
            gh_screen_ui_set_capture_badge(ui, self.captured, false, cstr(&self.system_name).as_ptr());
        }
    }

    pub fn on_button(&mut self, button_num: i32, down: bool) {
        if !self.captured {
            return;
        }
        if let (Some(conn), Some(btn)) =
            (self.conn.as_mut(), u32::try_from(button_num).ok().and_then(Button::from_number))
        {
            let ev = conn.input.button(btn, down);
            conn.send(ev);
        }
    }

    pub fn on_scroll(&mut self, dx: f64, dy: f64, precise: bool, gesture: u32) {
        if !self.captured {
            return;
        }
        let g = Gesture::from_code(gesture);
        if let Some(conn) = self.conn.as_mut() {
            let ev = conn.input.scroll(dx, dy, precise, g);
            conn.send(ev);
        }
    }

    pub fn on_key(&mut self, code: u16, down: bool, is_repeat: bool) {
        if down && code == 53 {
            self.transfers.cancel();
            if let Some(bridge) = self.clipboard.as_mut() {
                bridge.cancel();
            }
        }
        if !self.captured {
            return;
        }
        if down {
            self.release_chord.key_down();
            if is_repeat {
                return;
            }
        }
        if let Some(conn) = self.conn.as_mut() {
            let ev = conn.input.key(code, down);
            conn.send(ev);
        }
    }

    pub fn on_flags_changed(&mut self, ui: GHScreenUIPtr, code: u16, flags: u64) {
        if !self.captured {
            return;
        }
        if self.release_chord.modifiers_changed(flags) {
            self.handle_release(ui, false);
            return;
        }
        let flag = modifier_flag_for_key(code);
        if flag == MOD_COMMAND && !Self::shortcuts_on_focus() && !self.pointer_taken {
            return;
        }
        if let Some(conn) = self.conn.as_mut() {
            let ev = conn.input.modifier(code, (flags & flag) != 0);
            conn.send(ev);
        }
    }

    pub fn on_key_equivalent(&mut self, code: u16, flags: u64, key_lower: &str) -> bool {
        let watched = MOD_CONTROL | MOD_OPTION | MOD_COMMAND | crate::chord::MOD_SHIFT;
        let mods = flags & watched;
        if mods == (MOD_CONTROL | MOD_COMMAND) && (key_lower == "f" || key_lower == "g") {
            return false;
        }
        if !Self::shortcuts_on_focus() && !self.pointer_taken && (mods & MOD_COMMAND) != 0 {
            return false;
        }
        if let Some(conn) = self.conn.as_mut() {
            let mut ev = conn.input.key(code, true);
            ev.extend(conn.input.key(code, false));
            conn.send(ev);
        }
        true
    }

    pub fn on_send_keys_index(&mut self, idx: i32) {
        let items = send_keys_for_kind(&self.machine_kind);
        let Ok(uidx) = usize::try_from(idx) else {
            return;
        };
        let Some(item) = items.get(uidx) else {
            return;
        };
        let Some(conn) = self.conn.as_mut() else {
            return;
        };
        for &m in item.modifiers {
            let ev = conn.input.modifier(m, true);
            conn.send(ev);
        }
        let ev_down = conn.input.key(item.key, true);
        conn.send(ev_down);
        let ev_up = conn.input.key(item.key, false);
        conn.send(ev_up);
        for &m in item.modifiers.iter().rev() {
            let ev = conn.input.modifier(m, false);
            conn.send(ev);
        }
    }

    pub fn update_cursor(&self, ui: GHScreenUIPtr, showing: bool, picture_size: Option<(i32, i32)>) {
        let (mut vw, mut vh, mut _hz, mut _scale) = (0.0, 0.0, 60, 2.0);
        unsafe { gh_screen_ui_query_view_metrics(ui, &mut vw, &mut vh, &mut _hz, &mut _scale) };
        let app = appearance(
            self.cursor_glyph.is_some(),
            self.cursor_shown,
            self.machine_kind == "windows",
            showing,
            self.key_window,
            self.live_resizing,
            self.pointer_inside,
            false,
            self.last_pointer_xy.0,
            self.last_pointer_xy.1,
            vw,
            vh,
            picture_size,
        );
        if app == CursorAppearance::GuestHardware
            && let Some(glyph) = &self.cursor_glyph
            && let Some((pw, _)) = picture_size
        {
            let rect = crate::cursor::picture_rect(vw, vh, pw, picture_size.unwrap().1);
            let pt_scale = if pw > 0 && rect.width > 0.0 { rect.width / f64::from(pw) } else { 1.0 };
            unsafe {
                gh_screen_ui_set_cursor(
                    ui,
                    app as libc::c_int,
                    glyph.width as u32,
                    glyph.height as u32,
                    glyph.hot_x as u32,
                    glyph.hot_y as u32,
                    pt_scale,
                    glyph.bgra.as_ptr(),
                    glyph.bgra.len(),
                );
            }
        } else {
            unsafe { gh_screen_ui_set_cursor(ui, app as libc::c_int, 0, 0, 0, 0, 1.0, std::ptr::null(), 0) };
        }
    }

    pub fn sync_clipboard(&mut self, ui: GHScreenUIPtr, machine_folder: &str, clipboard_sock: Option<&str>) {
        self.transfers.tick(ui);
        let focused = self.key_window;
        let idle = self.transfers.can_start(focused);
        if let Some(bridge) = self.shared_clipboard(machine_folder, clipboard_sock) {
            bridge.sync(ui, focused);
            if idle {
                match bridge.requested(ui) {
                    Ok(Some(job)) => self.transfers.start(ui, job),
                    Ok(None) => {
                        if let Some(msg) = bridge.take_notice() {
                            self.transfers.note(ui, msg);
                        }
                    }
                    Err(msg) => self.transfers.note(ui, &msg),
                }
            }
        }
    }

    pub fn shared_clipboard(
        &mut self,
        machine_folder: &str,
        clipboard_sock: Option<&str>,
    ) -> Option<&mut Bridge> {
        let sock = clipboard_sock?;
        let settings = PathBuf::from(machine_folder).join(guesthouse_core::store::MACHINE_FILE);
        if !guesthouse_core::store::clipboard_enabled(&settings) {
            self.transfers.cancel();
            self.clipboard = None;
            return None;
        }
        let bridge = self.clipboard.get_or_insert_with(|| Bridge::open(sock, settings));
        bridge.set_focus(self.key_window);
        Some(bridge)
    }

    pub fn sync_toolbar(&self, ui: GHScreenUIPtr, running: bool, sound: bool) {
        let suite = ScreenPrefs::shared_suite().map(cstr);
        let sp = suite.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
        let stats_on =
            unsafe { gh_screen_prefs_bool(sp, cstr(ScreenPrefs::SHOW_STATISTICS_KEY).as_ptr(), false) };
        unsafe {
            gh_screen_ui_set_toolbar_state(
                ui,
                self.conn.is_some(),
                self.pointer_taken,
                running,
                stats_on,
                sound,
            )
        };
    }
}
