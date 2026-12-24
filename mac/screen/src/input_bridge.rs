// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Keyboard, mouse, scroll, pointer capture, hardware cursor, and clipboard helpers.

use crate::chord::{
    MOD_COMMAND, MOD_CONTROL, MOD_OPTION, ReleaseChord, modifier_flag_for_key, send_keys_for_kind,
};
use crate::cursor::{CursorAppearance, GuestCursorGlyph, appearance, apps_appearance};
use crate::ffi::{
    GHScreenUIPtr, cstr, gh_screen_prefs_bool, gh_screen_ui_capture_pointer,
    gh_screen_ui_make_first_responder, gh_screen_ui_query_view_metrics, gh_screen_ui_set_capture_badge,
    gh_screen_ui_set_cursor, gh_screen_ui_set_pointer_note, gh_screen_ui_set_toolbar_state,
};
use crate::pasteboard::Bridge;
use crate::sizing::ScreenPrefs;
use guesthouse_core::input::{Button, Fit, Input, ModifierChange, Pointer};
use guesthouse_core::link::Link;
use guesthouse_core::scroll::{Gesture, Notches};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const MOST_MOTION: f64 = 10_000.0;
const FAST_ABS_DEDUP_NS: u64 = 50_000_000; // 50 ms window to skip redundant AppKit move after CGEventTap

unsafe extern "C" {
    fn gh_apps_keyboard_capture(captured: bool);
    fn GHAppsOwnKeyboard() -> bool;
}

fn uptime_ns() -> u64 {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
    }
    // SAFETY: `clock_gettime_nsec_np` is a thread-safe macOS libSystem call taking a clock ID.
    unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) }
}

/// Lock-light off-main-thread pointer dispatch path shared with `GHFastInput`'s `.userInteractive`
/// `GCMouse` queue and listen-only `CGEventTap` thread. Avoids acquiring `ScreenSession`'s main
/// `input`, `frames`, or `status` mutexes on high-rate (1000-8000 Hz) mouse traffic.
pub struct FastInputPath {
    link: Option<Arc<Link>>,
    paused: AtomicBool,
    pointer_taken: AtomicBool,
    picture_dims: AtomicU64,
    last_abs: AtomicU64,
    last_fast_abs_ns: AtomicU64,
    rel_acc: Mutex<(f64, f64)>,
}

impl FastInputPath {
    pub fn new(link: Option<Arc<Link>>) -> Self {
        Self {
            link,
            paused: AtomicBool::new(false),
            pointer_taken: AtomicBool::new(false),
            picture_dims: AtomicU64::new(0),
            last_abs: AtomicU64::new(0),
            last_fast_abs_ns: AtomicU64::new(0),
            rel_acc: Mutex::new((0.0, 0.0)),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn set_pointer_taken(&self, taken: bool) {
        self.pointer_taken.store(taken, Ordering::Release);
        self.last_abs.store(0, Ordering::Release);
        self.last_fast_abs_ns.store(0, Ordering::Release);
        if let Ok(mut acc) = self.rel_acc.lock() {
            *acc = (0.0, 0.0);
        }
    }

    pub fn set_picture_size(&self, size: Option<(i32, i32)>) {
        let packed = match size {
            Some((w, h)) if w > 0 && h > 0 => ((w as u64) << 32) | (h as u64),
            _ => 0,
        };
        self.picture_dims.store(packed, Ordering::Release);
    }

    /// Dispatches relative motion directly from `GCMouse`'s `.userInteractive` queue into
    /// `input.ring` (or QMP fallback) without touching AppKit or `InputState`.
    pub fn send_motion(&self, dx: f64, dy: f64) {
        if self.paused.load(Ordering::Acquire)
            || !self.pointer_taken.load(Ordering::Acquire)
            || !dx.is_finite()
            || !dy.is_finite()
        {
            return;
        }
        let Some(link) = &self.link else {
            return;
        };
        let delta = {
            let mut acc = self.rel_acc.lock().unwrap_or_else(|e| e.into_inner());
            acc.0 = (acc.0 + dx).clamp(-MOST_MOTION, MOST_MOTION);
            acc.1 = (acc.1 + dy).clamp(-MOST_MOTION, MOST_MOTION);
            let (ix, iy) = (acc.0.trunc(), acc.1.trunc());
            if ix == 0.0 && iy == 0.0 {
                return;
            }
            acc.0 -= ix;
            acc.1 -= iy;
            (ix as i64, iy as i64)
        };
        link.send_motion(delta.0, delta.1);
    }

    /// Dispatches absolute desktop pointer coordinates directly from `CGEventTap`'s
    /// `.userInteractive` thread into `input.ring` without touching AppKit UI state.
    pub fn send_abs_fast(&self, x: f64, y: f64, vw: f64, vh: f64) {
        if self.paused.load(Ordering::Acquire) || self.pointer_taken.load(Ordering::Acquire) {
            return;
        }
        let Some(link) = &self.link else {
            return;
        };
        let dims = self.picture_dims.load(Ordering::Acquire);
        let (pw, ph) = ((dims >> 32) as u32, (dims & 0xFFFF_FFFF) as u32);
        if pw == 0 || ph == 0 {
            return;
        }
        let fit = Fit {
            view_width: vw,
            view_height: vh,
            picture_width: f64::from(pw),
            picture_height: f64::from(ph),
        };
        let Some((px, py)) = fit.tablet(x, y) else {
            return;
        };
        self.last_fast_abs_ns.store(uptime_ns(), Ordering::Release);
        let packed = (1u64 << 63) | (u64::from(px) << 32) | u64::from(py);
        if self.last_abs.swap(packed, Ordering::AcqRel) == packed {
            return;
        }
        link.send_abs(px, py);
    }

    /// Returns `true` when the off-main-thread tap recently delivered an absolute pointer move,
    /// so AppKit's main-thread `mouseMoved:` should only refresh local cursor/pill UI.
    pub fn tap_recently_handled_abs(&self) -> bool {
        let last = self.last_fast_abs_ns.load(Ordering::Acquire);
        if last == 0 {
            return false;
        }
        uptime_ns().saturating_sub(last) < FAST_ABS_DEDUP_NS
    }

    pub fn record_appkit_abs(&self, px: u32, py: u32) {
        let packed = (1u64 << 63) | (u64::from(px) << 32) | u64::from(py);
        self.last_abs.store(packed, Ordering::Release);
    }
}

const SYNC_MODIFIERS_CODE: u16 = 0xFFFF;

fn paired_modifier(code: u16) -> Option<u16> {
    match code {
        0x38 => Some(0x3C),
        0x3C => Some(0x38),
        0x3B => Some(0x3E),
        0x3E => Some(0x3B),
        0x3A => Some(0x3D),
        0x3D => Some(0x3A),
        _ => None,
    }
}

pub struct InputConn {
    pub input: Input,
    pub link: Arc<Link>,
}

impl InputConn {
    pub fn open(qmp_path: PathBuf) -> Self {
        Self { input: Input::default(), link: Arc::new(Link::open(qmp_path)) }
    }

    pub fn pointer(&mut self, x: f64, y: f64, vw: f64, vh: f64, pw: i32, ph: i32) -> Option<(u32, u32)> {
        let fit = Fit {
            view_width: vw,
            view_height: vh,
            picture_width: f64::from(pw),
            picture_height: f64::from(ph),
        };
        let (px, py) = self.input.pointer_pos(fit, x, y)?;
        self.link.send_abs(px, py);
        Some((px, py))
    }

    pub fn button(&mut self, btn: Button, down: bool) {
        if self.input.button_change(btn, down) {
            self.link.send_button(btn, down);
        }
    }

    pub fn scroll(&mut self, dx: f64, dy: f64, precise: bool, gesture: Gesture) {
        let notches = self.input.scroll_notches(dx, dy, precise, gesture);
        self.link.send_wheel(notches);
    }

    pub fn pinch(&mut self, steps: i32) {
        if steps == 0 {
            return;
        }
        let had_ctrl = self.input.is_key_held(0x3B) || self.input.is_key_held(0x3E);
        if !had_ctrl {
            self.key(0x3B, true);
        }
        self.link.send_wheel(Notches { up: steps, left: 0 });
        if !had_ctrl {
            self.key(0x3B, false);
        }
    }

    pub fn key(&mut self, code: u16, down: bool) {
        if let Some((qcode, linux)) = self.input.key_change(code, down) {
            self.link.send_key(qcode, linux, down);
        }
    }

    pub fn modifier(&mut self, code: u16, flag_on: bool) {
        match self.input.modifier_change(code, flag_on) {
            ModifierChange::None => {}
            ModifierChange::Key { qcode, linux, down } => self.link.send_key(qcode, linux, down),
            ModifierChange::Tap { qcode, linux } => self.link.send_key_tap(qcode, linux),
        }
        // When the whole modifier family is up, release the paired key too in case sync_modifiers
        // pressed the opposite side from generic modifierFlags without device masks.
        if !flag_on && let Some(peer) = paired_modifier(code) {
            self.key(peer, false);
        }
    }

    pub fn sync_modifiers(&mut self, flags: u64) {
        for (qcode, linux, down) in self.input.sync_modifiers_raw(flags) {
            self.link.send_key(qcode, linux, down);
        }
    }

    pub fn release_all(&mut self) {
        let (keys, buttons) = self.input.release_all_raw();
        self.link.send_release_all(&keys, &buttons);
    }

    pub fn take_pointer(&mut self, taken: bool) -> bool {
        if taken && !self.link.has_mouse() {
            return false;
        }
        let buttons = self.input.take_pointer_buttons(taken);
        self.link.send_release_all(&[], &buttons);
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
    pub apps_active: bool,
    pub apps_cursor_inside: bool,
    pub apps_cursor_scale: f64,
    pub live_resizing: bool,
    pub key_window: bool,
    pub fullscreen: bool,
    pub metal_cursor_active: bool,
    pub cursor_glyph: Option<GuestCursorGlyph>,
    pub cursor_shown: bool,
    pub release_chord: ReleaseChord,
    pub last_pointer_xy: (f64, f64),
    pub fine_wheel: crate::session::FineWheel,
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
        if self.conn.is_none() {
            return;
        }
        if self.captured {
            if self.apps_active == unsafe { GHAppsOwnKeyboard() } {
                return;
            }
            // The new window became key before the old one resigned.
            self.handle_release(ui, false);
        }
        self.captured = true;
        unsafe {
            if self.apps_active {
                gh_apps_keyboard_capture(true);
            } else {
                gh_screen_ui_make_first_responder(ui, true);
                gh_screen_ui_set_capture_badge(
                    ui,
                    true,
                    self.pointer_taken,
                    cstr(&self.system_name).as_ptr(),
                );
            }
        }
    }

    pub fn handle_release(&mut self, ui: GHScreenUIPtr, resigning: bool) {
        self.give_pointer_back(ui);
        if !self.captured {
            return;
        }
        self.captured = false;
        if let Some(conn) = self.conn.as_mut() {
            conn.release_all();
        }
        unsafe {
            // A pause can release input even when no suspended layout reaches AppKit.
            gh_apps_keyboard_capture(false);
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
        if down {
            self.transfers.input_may_change_target();
        }
        if let (Some(conn), Some(btn)) =
            (self.conn.as_mut(), u32::try_from(button_num).ok().and_then(Button::from_number))
        {
            conn.button(btn, down);
        }
    }

    pub fn on_scroll(&mut self, dx: f64, dy: f64, precise: bool, gesture: u32) {
        if !self.captured && !self.apps_active {
            return;
        }
        if gesture == 3 {
            let steps = (dy.trunc() as i32).clamp(-10, 10);
            if let Some(conn) = self.conn.as_mut() {
                conn.pinch(steps);
            }
            return;
        }
        let g = Gesture::from_code(gesture);
        if self.apps_active && precise && crate::session::fine_wheel() {
            let (up, left) = self.fine_wheel.add(dx, dy, g);
            if (up, left) != (0, 0) && !crate::session::turn_wheel(up, left) {
                self.turn_notches(up, left);
            }
            return;
        }
        if let Some(conn) = self.conn.as_mut() {
            conn.scroll(dx, dy, precise, g);
        }
    }

    /// Parts of a notch the helper did not take, gathered into whole ones.
    pub fn turn_notches(&mut self, up: i32, left: i32) {
        let (dx, dy) = crate::session::FineWheel::points(up, left);
        if let Some(conn) = self.conn.as_mut() {
            conn.scroll(dx, dy, true, Gesture::During);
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
            if code != 53 {
                self.transfers.input_may_change_target();
            }
            if !self.apps_active {
                self.release_chord.key_down();
            }
            if is_repeat {
                return;
            }
        }
        if let Some(conn) = self.conn.as_mut() {
            conn.key(code, down);
        }
    }

    pub fn on_flags_changed(&mut self, ui: GHScreenUIPtr, code: u16, flags: u64) {
        if !self.captured {
            return;
        }
        if code == SYNC_MODIFIERS_CODE {
            if let Some(conn) = self.conn.as_mut() {
                conn.sync_modifiers(flags);
            }
            return;
        }
        if !self.apps_active && self.release_chord.modifiers_changed(flags) {
            self.handle_release(ui, false);
            return;
        }
        let flag = modifier_flag_for_key(code);
        if flag == MOD_COMMAND && !Self::shortcuts_on_focus() && !self.pointer_taken {
            return;
        }
        if let Some(conn) = self.conn.as_mut() {
            conn.modifier(code, (flags & flag) != 0);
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
        self.transfers.input_may_change_target();
        if let Some(conn) = self.conn.as_mut() {
            conn.key(code, true);
            conn.key(code, false);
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
        self.transfers.input_may_change_target();
        let Some(conn) = self.conn.as_mut() else {
            return;
        };
        for &m in item.modifiers {
            conn.modifier(m, true);
        }
        conn.key(item.key, true);
        conn.key(item.key, false);
        for &m in item.modifiers.iter().rev() {
            conn.modifier(m, false);
        }
    }

    pub fn update_cursor(&self, ui: GHScreenUIPtr, showing: bool, picture_size: Option<(i32, i32)>) {
        if self.apps_active {
            let app = apps_appearance(
                self.cursor_glyph.is_some(),
                self.cursor_shown,
                showing,
                self.key_window,
                self.live_resizing,
                self.apps_cursor_inside,
            );
            if app == CursorAppearance::GuestHardware
                && let Some(glyph) = &self.cursor_glyph
            {
                let pt_scale = if self.apps_cursor_scale.is_finite() && self.apps_cursor_scale > 0.0 {
                    self.apps_cursor_scale
                } else {
                    1.0
                };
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
                unsafe {
                    gh_screen_ui_set_cursor(ui, app as libc::c_int, 0, 0, 0, 0, 1.0, std::ptr::null(), 0)
                };
            }
            return;
        }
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
            self.fullscreen,
            self.last_pointer_xy.0,
            self.last_pointer_xy.1,
            vw,
            vh,
            picture_size,
        );
        // When rendering the guest cursor directly in the Metal pass (fullscreen or captured),
        // hide the AppKit cursor over the guest picture instead of rebuilding/updating NSCursor.
        if self.metal_cursor_active && app == CursorAppearance::GuestHardware {
            unsafe {
                gh_screen_ui_set_cursor(
                    ui,
                    CursorAppearance::Hidden as libc::c_int,
                    0,
                    0,
                    0,
                    0,
                    1.0,
                    std::ptr::null(),
                    0,
                );
            }
            return;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_input_native_coalescer_and_mapping_self_test() {
        assert_eq!(unsafe { crate::ffi::gh_screen_test_fast_input() }, 0);
    }

    #[test]
    fn fast_input_path_gates_motion_and_abs_cleanly() {
        let fast = FastInputPath::new(None);
        fast.set_picture_size(Some((1920, 1080)));
        // Safe no-ops with no link attached; state transitions stay clean.
        fast.send_abs_fast(500.0, 500.0, 1000.0, 1000.0);
        assert!(!fast.tap_recently_handled_abs());
        fast.set_pointer_taken(true);
        fast.send_motion(1.5, -2.5);
        fast.set_paused(true);
        fast.send_motion(1.5, -2.5);
        fast.set_pointer_taken(false);
    }

    #[test]
    fn osmose_allows_unfocused_scroll_and_pinch_preserves_ctrl_and_remainder() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = InputState {
            conn: Some(InputConn::open(tmp.path().join("input.sock"))),
            apps_active: true,
            captured: false,
            ..Default::default()
        };
        // Unfocused scroll accumulates trackpad remainder across finger lift (gesture 0)
        // and delivers notches once a full notch builds up.
        state.on_scroll(0.0, 20.0, true, 1);
        state.on_scroll(0.0, 0.0, true, 0);
        // Pinch zoom while unfocused sends Ctrl+wheel without wiping scroll remainder or leaking Ctrl.
        state.on_scroll(0.0, 2.0, false, 3);
        let conn = state.conn.as_mut().unwrap();
        assert!(!conn.input.is_key_held(0x3B));
        // The 20 pt remainder is still intact, so 10 more points finishes the notch.
        assert_eq!(conn.input.scroll_notches(0.0, 10.0, true, Gesture::During).up, 1);
        // If Ctrl was already held by the user, pinch leaves it held.
        conn.key(0x3B, true);
        state.on_scroll(0.0, -1.0, false, 3);
        assert!(state.conn.as_ref().unwrap().input.is_key_held(0x3B));
    }

    #[test]
    fn osmose_releases_capture_even_without_a_pause_notice() {
        let ui = std::ptr::null_mut();
        let tmp = tempfile::tempdir().unwrap();
        let mut state =
            InputState { conn: Some(InputConn::open(tmp.path().join("input.sock"))), ..Default::default() };
        // A cell can become key before the desktop's resign notification.
        state.handle_capture(ui);
        state.on_key(7, true, false);
        state.apps_active = true;
        state.handle_capture(ui);
        assert!(state.captured && unsafe { GHAppsOwnKeyboard() });
        assert!(!state.conn.as_ref().unwrap().input.is_key_held(7));
        state.on_flags_changed(ui, SYNC_MODIFIERS_CODE, crate::chord::MOD_SHIFT);
        state.on_key(123, true, false);
        state.on_button(0, true);
        state.handle_release(ui, false);
        assert!(!state.captured && !unsafe { GHAppsOwnKeyboard() });
        let (keys, buttons) = state.conn.as_mut().unwrap().input.release_all_raw();
        assert!(keys.is_empty() && buttons.is_empty());
    }

    #[test]
    fn osmose_ignores_ctrl_option_release_chord_and_syncs_modifiers() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = InputState {
            conn: Some(InputConn::open(tmp.path().join("input.sock"))),
            apps_active: true,
            captured: true,
            ..Default::default()
        };
        // Tapping Control+Option in Osmose must never silently drop keyboard capture.
        state.on_flags_changed(std::ptr::null_mut(), 0x3B, MOD_CONTROL);
        state.on_flags_changed(std::ptr::null_mut(), 0x3A, MOD_CONTROL | MOD_OPTION);
        state.on_flags_changed(std::ptr::null_mut(), 0x3B, MOD_OPTION);
        state.on_flags_changed(std::ptr::null_mut(), 0x3A, 0);
        assert!(state.captured);
        // Syncing Shift on click-to-focus presses Shift and releasing Right Shift clears Left Shift too.
        state.on_flags_changed(std::ptr::null_mut(), SYNC_MODIFIERS_CODE, crate::chord::MOD_SHIFT);
        assert!(state.conn.as_ref().unwrap().input.is_key_held(0x38));
        state.on_flags_changed(std::ptr::null_mut(), 0x3C, 0);
        assert!(!state.conn.as_ref().unwrap().input.is_key_held(0x38));
    }

    #[test]
    fn user_click_key_or_shortcut_trips_unsettled_drop_watch() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = InputState {
            conn: Some(InputConn::open(tmp.path().join("input.sock"))),
            apps_active: true,
            captured: true,
            machine_kind: "windows".into(),
            ..Default::default()
        };
        // Mouse button down trips the drop target watch; button up does not.
        state.transfers.arm_drop_watch_for_test();
        state.on_button(0, false);
        assert!(!state.transfers.target_changed_for_test());
        state.on_button(0, true);
        assert!(state.transfers.target_changed_for_test());
        // Escape cancels normally without tripping the target-changed watch; other key-downs trip it.
        state.transfers.arm_drop_watch_for_test();
        state.on_key(53, true, false);
        assert!(!state.transfers.target_changed_for_test());
        state.on_key(0x30, true, false);
        assert!(state.transfers.target_changed_for_test());
        // Key equivalents and Send Keys menu items also trip the watch.
        state.transfers.arm_drop_watch_for_test();
        state.pointer_taken = true;
        assert!(state.on_key_equivalent(0x0D, MOD_COMMAND, "w"));
        assert!(state.transfers.target_changed_for_test());
        state.transfers.arm_drop_watch_for_test();
        state.on_send_keys_index(0);
        assert!(state.transfers.target_changed_for_test());
    }
}
