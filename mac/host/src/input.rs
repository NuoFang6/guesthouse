// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The window's mouse and keyboard as QMP `input-send-event` events. The guest has a USB tablet
//! and a USB keyboard; this keeps track of what is held so it can all be let go at once, and
//! turns the window's points into the tablet's range.
//!
//! A machine has a USB mouse as well (`launch::RELATIVE_MOUSE`), for a game that holds the
//! pointer and reads how far it moved. While the window has taken the pointer its motion goes out
//! as relative events, which QEMU gives the mouse, and where the Mac's pointer is says nothing;
//! the rest of the time positions go to the tablet as before. Buttons and the wheel go to the
//! device QEMU has first, which `link` sets to the one the motion goes to (`Pointer`).
//!
//! Nothing here touches a socket: each call returns the events for one command, or none, and
//! `link` sends them.

use crate::keys;
use crate::scroll::{Gesture, Notches, ScrollAccumulator};
use serde_json::{Value, json};

/// The tablet's range on each axis, 0 to this (`INPUT_EVENT_ABS_MAX` in QEMU).
pub const ABS_MAX: f64 = 32767.0;

/// How far the pointer may move in one event, in the mouse's counts. A hand does not move it a
/// tenth of this between two events; it only keeps a wild number out of the guest.
const MOST_MOTION: f64 = 10_000.0;

/// The machine's two pointers, by the names QEMU lists them under (`query-mice`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pointer {
    /// The tablet, which is told where the pointer is. What every machine has.
    #[default]
    Tablet,
    /// The mouse, which is told how far the pointer moved.
    Mouse,
}

impl Pointer {
    pub fn name(self) -> &'static str {
        match self {
            Pointer::Tablet => "QEMU HID Tablet",
            Pointer::Mouse => "QEMU HID Mouse",
        }
    }

    /// Names QEMU lists this pointer under in `query-mice`, preferring VirtIO over USB HID.
    pub fn names(self) -> &'static [&'static str] {
        match self {
            Pointer::Tablet => &["QEMU Virtio Tablet", "QEMU HID Tablet"],
            Pointer::Mouse => &["QEMU Virtio Mouse", "QEMU HID Mouse"],
        }
    }
}

/// Result of a modifier state change (`flagsChanged`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModifierChange {
    None,
    Key { qcode: &'static str, linux: u16, down: bool },
    Tap { qcode: &'static str, linux: u16 },
}

/// A mouse button, as the window numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Side,
    Extra,
}

impl Button {
    /// The window's button number (`NSEvent.buttonNumber`): 0 left, 1 right, 2 middle, 3 side,
    /// 4 extra.
    pub fn from_number(number: u32) -> Option<Button> {
        match number {
            0 => Some(Button::Left),
            1 => Some(Button::Right),
            2 => Some(Button::Middle),
            3 => Some(Button::Side),
            4 => Some(Button::Extra),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
            Button::Side => "side",
            Button::Extra => "extra",
        }
    }

    /// Button code for `guesthouse-input-ring` (`KosmInputButton` / QEMU `InputButton`).
    pub const fn ring_code(self) -> u32 {
        match self {
            Button::Left => crate::input_ring::BTN_LEFT,
            Button::Middle => crate::input_ring::BTN_MIDDLE,
            Button::Right => crate::input_ring::BTN_RIGHT,
            Button::Side => crate::input_ring::BTN_SIDE,
            Button::Extra => crate::input_ring::BTN_EXTRA,
        }
    }
}

/// The size of the view and of the picture in it. The picture is fitted inside the view
/// keeping its shape, with bars on two sides.
#[derive(Clone, Copy, Debug)]
pub struct Fit {
    pub view_width: f64,
    pub view_height: f64,
    pub picture_width: f64,
    pub picture_height: f64,
}

impl Fit {
    /// Where the point (`x`, `y`) of the view, from its top left, falls on the tablet. A point
    /// in the bars is taken to the picture's nearest edge. `None` while anything is empty.
    pub fn tablet(self, x: f64, y: f64) -> Option<(u32, u32)> {
        let sizes = [self.view_width, self.view_height, self.picture_width, self.picture_height];
        if sizes.iter().any(|size| !size.is_finite() || *size <= 0.0) {
            return None;
        }
        let scale = (self.view_width / self.picture_width).min(self.view_height / self.picture_height);
        let width = self.picture_width * scale;
        let height = self.picture_height * scale;
        let left = (self.view_width - width) / 2.0;
        let top = (self.view_height - height) / 2.0;
        let to_tablet = |fraction: f64| (fraction.clamp(0.0, 1.0) * ABS_MAX).round() as u32;
        Some((to_tablet((x - left) / width), to_tablet((y - top) / height)))
    }
}

/// What the guest has been told is held, and the scroll not yet sent.
#[derive(Default)]
pub struct Input {
    /// Keys down, by QEMU name, in the order they went down.
    keys: Vec<&'static str>,
    buttons: Vec<Button>,
    /// The tablet position last sent, so a move that lands on the same spot sends nothing.
    position: Option<(u32, u32)>,
    scroll: ScrollAccumulator,
    /// Whether the window has taken the pointer, so that motion goes to the mouse.
    taken: bool,
    /// Motion not yet sent: the part of a count left over.
    motion_x: f64,
    motion_y: f64,
}

impl Input {
    /// Computes the next tablet position without allocating JSON, deduplicating unchanged spots.
    pub fn pointer_pos(&mut self, fit: Fit, x: f64, y: f64) -> Option<(u32, u32)> {
        if self.taken {
            return None;
        }
        let position = fit.tablet(x, y)?;
        if self.position == Some(position) {
            return None;
        }
        self.position = Some(position);
        Some(position)
    }

    /// Where the pointer is. Nothing while the window has taken it: the Mac's pointer stands
    /// still then, and a position would throw the guest's pointer back to it.
    pub fn pointer(&mut self, fit: Fit, x: f64, y: f64) -> Vec<Value> {
        match self.pointer_pos(fit, x, y) {
            Some((px, py)) => vec![abs_event("x", px), abs_event("y", py)],
            None => Vec::new(),
        }
    }

    /// Takes or gives back the pointer, returning held buttons to release on the previous device.
    pub fn take_pointer_buttons(&mut self, taken: bool) -> Vec<Button> {
        if taken == self.taken {
            return Vec::new();
        }
        self.taken = taken;
        self.motion_x = 0.0;
        self.motion_y = 0.0;
        // The guest's pointer moves while it is taken, so the next position counts.
        self.position = None;
        self.buttons.drain(..).rev().collect()
    }

    /// The window took the pointer, or gave it back. The buttons held went down on the device
    /// that had the pointer until now, so they are let go there first: send these events before
    /// the buttons are pointed at the other device.
    pub fn take_pointer(&mut self, taken: bool) -> Vec<Value> {
        self.take_pointer_buttons(taken).into_iter().map(|b| button_event(b.name(), false)).collect()
    }

    pub fn taken(&self) -> bool {
        self.taken
    }

    /// Accumulates relative motion (`dx`, `dy`) and returns whole integer counts when at least
    /// one count has accumulated.
    pub fn motion_delta(&mut self, dx: f64, dy: f64) -> Option<(i64, i64)> {
        if !self.taken || !dx.is_finite() || !dy.is_finite() {
            return None;
        }
        self.motion_x = (self.motion_x + dx).clamp(-MOST_MOTION, MOST_MOTION);
        self.motion_y = (self.motion_y + dy).clamp(-MOST_MOTION, MOST_MOTION);
        let (x, y) = (self.motion_x.trunc(), self.motion_y.trunc());
        if x == 0.0 && y == 0.0 {
            return None;
        }
        self.motion_x -= x;
        self.motion_y -= y;
        Some((x as i64, y as i64))
    }

    /// The pointer moved by (`dx`, `dy`) while the window has it, in the window's points, down
    /// and right being positive. One point is one count of the mouse; the part of a count left
    /// over is kept for the next move, so a slow hand still moves it.
    pub fn motion(&mut self, dx: f64, dy: f64) -> Vec<Value> {
        match self.motion_delta(dx, dy) {
            Some((x, y)) => vec![rel_event("x", x), rel_event("y", y)],
            None => Vec::new(),
        }
    }

    /// Updates button state without allocating JSON; returns `true` when state changed.
    pub fn button_change(&mut self, button: Button, down: bool) -> bool {
        let held = self.buttons.contains(&button);
        if down == held {
            return false;
        }
        if down {
            self.buttons.push(button);
        } else {
            self.buttons.retain(|b| *b != button);
        }
        true
    }

    pub fn button(&mut self, button: Button, down: bool) -> Vec<Value> {
        if self.button_change(button, down) { vec![button_event(button.name(), down)] } else { Vec::new() }
    }

    /// Accumulates scroll notches without allocating JSON.
    pub fn scroll_notches(&mut self, dx: f64, dy: f64, precise: bool, gesture: Gesture) -> Notches {
        self.scroll.add(dx, dy, precise, gesture)
    }

    /// A scroll of (`dx`, `dy`), in points when `precise` (a trackpad) and in lines when not (a
    /// mouse wheel); see `ScrollAccumulator`. Each whole notch is one press and release of a
    /// wheel button, as the tablet counts them.
    pub fn scroll(&mut self, dx: f64, dy: f64, precise: bool, gesture: Gesture) -> Vec<Value> {
        wheel_events(self.scroll_notches(dx, dy, precise, gesture))
    }

    /// Returns `true` when the key for macOS `code` is currently held in the guest.
    pub fn is_key_held(&self, code: u16) -> bool {
        keys::qcode(code).is_some_and(|name| self.keys.contains(&name))
    }

    /// Updates non-modifier key state without allocating JSON; returns `(qcode, linux_keycode)`
    /// when state changed.
    pub fn key_change(&mut self, code: u16, down: bool) -> Option<(&'static str, u16)> {
        let name = keys::qcode(code)?;
        let linux = keys::linux_keycode(code)?;
        let held = self.keys.contains(&name);
        if down == held {
            return None;
        }
        if down {
            self.keys.push(name);
        } else {
            self.keys.retain(|k| *k != name);
        }
        Some((name, linux))
    }

    /// A key that is not a modifier went down or up. A repeat while held sends nothing more.
    pub fn key(&mut self, code: u16, down: bool) -> Vec<Value> {
        match self.key_change(code, down) {
            Some((name, _)) => vec![key_event(name, down)],
            None => Vec::new(),
        }
    }

    /// Updates modifier state without allocating JSON.
    pub fn modifier_change(&mut self, code: u16, flag_on: bool) -> ModifierChange {
        let (Some(name), Some(linux)) = (keys::qcode(code), keys::linux_keycode(code)) else {
            return ModifierChange::None;
        };
        if code == keys::CAPS_LOCK {
            return ModifierChange::Tap { qcode: name, linux };
        }
        if self.keys.contains(&name) {
            self.key_change(code, false).map_or(ModifierChange::None, |(qcode, linux)| ModifierChange::Key {
                qcode,
                linux,
                down: false,
            })
        } else if flag_on {
            self.key_change(code, true).map_or(ModifierChange::None, |(qcode, linux)| ModifierChange::Key {
                qcode,
                linux,
                down: true,
            })
        } else {
            ModifierChange::None
        }
    }

    /// A modifier key changed (`flagsChanged`). macOS says only which key changed and whether
    /// its kind of modifier is now on; with both Shift keys down, letting one go leaves Shift
    /// on. So a held key goes up, a key not held goes down while its modifier is on, and a
    /// release of a key the guest never saw down is dropped.
    pub fn modifier(&mut self, code: u16, flag_on: bool) -> Vec<Value> {
        match self.modifier_change(code, flag_on) {
            ModifierChange::None => Vec::new(),
            ModifierChange::Key { qcode, down, .. } => vec![key_event(qcode, down)],
            ModifierChange::Tap { qcode, .. } => vec![key_event(qcode, true), key_event(qcode, false)],
        }
    }

    /// Reconciles held Shift, Control and Option keys with macOS `modifierFlags` (including
    /// device-dependent left/right masks when present), returning `(qcode, linux, down)` changes.
    pub fn sync_modifiers_raw(&mut self, flags: u64) -> Vec<(&'static str, u16, bool)> {
        const FAMILIES: [(u64, u64, u64, u16, u16); 3] = [
            (1 << 17, 0x0002, 0x0004, 0x38, 0x3C), // Shift
            (1 << 18, 0x0001, 0x2000, 0x3B, 0x3E), // Control
            (1 << 19, 0x0020, 0x0040, 0x3A, 0x3D), // Option / Alt
        ];
        let mut out = Vec::new();
        for (family, left_mask, right_mask, left, right) in FAMILIES {
            let want = (flags & family) != 0;
            let has_left = self.is_key_held(left);
            let has_right = self.is_key_held(right);
            if !want {
                if has_left && let Some((q, l)) = self.key_change(left, false) {
                    out.push((q, l, false));
                }
                if has_right && let Some((q, l)) = self.key_change(right, false) {
                    out.push((q, l, false));
                }
                continue;
            }
            let want_left = (flags & left_mask) != 0;
            let want_right = (flags & right_mask) != 0;
            if want_left || want_right {
                if want_left
                    && !has_left
                    && let Some((q, l)) = self.key_change(left, true)
                {
                    out.push((q, l, true));
                } else if !want_left
                    && has_left
                    && let Some((q, l)) = self.key_change(left, false)
                {
                    out.push((q, l, false));
                }
                if want_right
                    && !has_right
                    && let Some((q, l)) = self.key_change(right, true)
                {
                    out.push((q, l, true));
                } else if !want_right
                    && has_right
                    && let Some((q, l)) = self.key_change(right, false)
                {
                    out.push((q, l, false));
                }
            } else if !has_left
                && !has_right
                && let Some((q, l)) = self.key_change(left, true)
            {
                out.push((q, l, true));
            }
        }
        out
    }

    /// Releases every held key and button (last pressed first) without allocating JSON.
    pub fn release_all_raw(&mut self) -> (Vec<(&'static str, u16)>, Vec<Button>) {
        let keys: Vec<(&'static str, u16)> = self
            .keys
            .drain(..)
            .rev()
            .filter_map(|name| keys_linux_for_qcode(name).map(|linux| (name, linux)))
            .collect();
        let buttons: Vec<Button> = self.buttons.drain(..).rev().collect();
        self.scroll.clear();
        (keys, buttons)
    }

    /// Lets go of every key and button still held, last pressed first.
    pub fn release_all(&mut self) -> Vec<Value> {
        let (keys, buttons) = self.release_all_raw();
        let mut events: Vec<Value> = keys.into_iter().map(|(k, _)| key_event(k, false)).collect();
        events.extend(buttons.into_iter().map(|b| button_event(b.name(), false)));
        events
    }
}

fn keys_linux_for_qcode(name: &str) -> Option<u16> {
    if name == "print" {
        return keys::linux_keycode(keys::PRINT_SCREEN);
    }
    for code in 0..=0x7Fu16 {
        if keys::qcode(code) == Some(name) {
            return keys::linux_keycode(code);
        }
    }
    None
}

fn wheel_events(notches: Notches) -> Vec<Value> {
    let mut events = Vec::new();
    for (count, positive, negative) in
        [(notches.up, "wheel-up", "wheel-down"), (notches.left, "wheel-left", "wheel-right")]
    {
        let name = if count > 0 { positive } else { negative };
        for _ in 0..count.unsigned_abs() {
            events.push(button_event(name, true));
            events.push(button_event(name, false));
        }
    }
    events
}

/// One QMP command line carrying `events`.
pub fn command(events: &[Value]) -> String {
    let command = json!({ "execute": "input-send-event", "arguments": { "events": events } });
    format!("{command}\r\n")
}

/// One QMP command line carrying an absolute tablet position (`x`, `y`).
pub fn abs_command(x: u32, y: u32) -> String {
    command(&[abs_event("x", x), abs_event("y", y)])
}

/// One QMP command line carrying a coalesced relative mouse motion (`dx`, `dy`).
pub fn rel_command(dx: i64, dy: i64) -> String {
    command(&[rel_event("x", dx), rel_event("y", dy)])
}

/// One QMP command line carrying a single button press/release.
pub fn button_command(button: Button, down: bool) -> String {
    command(&[button_event(button.name(), down)])
}

/// One QMP command line carrying a single key press/release.
pub fn key_command(qcode: &str, down: bool) -> String {
    command(&[key_event(qcode, down)])
}

/// One QMP command line carrying a key press + release tap (Caps Lock).
pub fn key_tap_command(qcode: &str) -> String {
    command(&[key_event(qcode, true), key_event(qcode, false)])
}

/// One QMP command line carrying scroll wheel notches, or `None` when zero.
pub fn wheel_command(notches: Notches) -> Option<String> {
    let events = wheel_events(notches);
    (!events.is_empty()).then(|| command(&events))
}

/// One QMP command line releasing held keys and buttons, or `None` when both are empty.
pub fn release_command(keys: &[(&str, u16)], buttons: &[Button]) -> Option<String> {
    if keys.is_empty() && buttons.is_empty() {
        return None;
    }
    let mut events: Vec<Value> = keys.iter().map(|(k, _)| key_event(k, false)).collect();
    events.extend(buttons.iter().map(|b| button_event(b.name(), false)));
    Some(command(&events))
}

fn abs_event(axis: &str, value: u32) -> Value {
    json!({ "type": "abs", "data": { "axis": axis, "value": value } })
}

fn rel_event(axis: &str, value: i64) -> Value {
    json!({ "type": "rel", "data": { "axis": axis, "value": value } })
}

fn button_event(name: &str, down: bool) -> Value {
    json!({ "type": "btn", "data": { "down": down, "button": name } })
}

fn key_event(name: &str, down: bool) -> Value {
    json!({ "type": "key", "data": { "down": down, "key": { "type": "qcode", "data": name } } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scroll::POINTS_PER_NOTCH;

    /// A 1080p picture in a square view: bars above and below.
    const SQUARE: Fit =
        Fit { view_width: 1000.0, view_height: 1000.0, picture_width: 1920.0, picture_height: 1080.0 };

    #[test]
    fn tablet_maps_the_picture_not_the_bars() {
        // The picture is 1000 x 562.5, from y 218.75 to 781.25.
        assert_eq!(SQUARE.tablet(500.0, 500.0), Some((16384, 16384)));
        assert_eq!(SQUARE.tablet(0.0, 218.75), Some((0, 0)));
        assert_eq!(SQUARE.tablet(1000.0, 781.25), Some((32767, 32767)));
        // In the bars: the nearest edge.
        assert_eq!(SQUARE.tablet(250.0, 10.0), Some((8192, 0)));
        assert_eq!(SQUARE.tablet(250.0, 990.0), Some((8192, 32767)));
    }

    #[test]
    fn tablet_with_bars_at_the_sides() {
        let wide =
            Fit { view_width: 2000.0, view_height: 500.0, picture_width: 800.0, picture_height: 500.0 };
        // The picture is 800 wide, from x 600 to 1400.
        assert_eq!(wide.tablet(600.0, 0.0), Some((0, 0)));
        assert_eq!(wide.tablet(1000.0, 250.0), Some((16384, 16384)));
        assert_eq!(wide.tablet(100.0, 250.0), Some((0, 16384)));
    }

    #[test]
    fn no_tablet_position_without_a_picture() {
        let empty = Fit { picture_width: 0.0, ..SQUARE };
        assert_eq!(empty.tablet(1.0, 1.0), None);
    }

    #[test]
    fn same_position_is_sent_once() {
        let mut input = Input::default();
        assert_eq!(input.pointer(SQUARE, 500.0, 500.0).len(), 2);
        assert!(input.pointer(SQUARE, 500.0, 500.0).is_empty());
    }

    #[test]
    fn motion_goes_out_only_while_the_pointer_is_taken_and_positions_only_while_it_is_not() {
        let mut input = Input::default();
        assert!(input.motion(5.0, 5.0).is_empty());
        assert!(input.take_pointer(true).is_empty());
        assert!(input.taken());
        assert_eq!(input.motion(3.0, -2.0), [rel_event("x", 3), rel_event("y", -2)]);
        assert!(input.pointer(SQUARE, 500.0, 500.0).is_empty());
        assert!(input.take_pointer(false).is_empty());
        assert!(input.motion(3.0, -2.0).is_empty());
        assert_eq!(input.pointer(SQUARE, 500.0, 500.0).len(), 2);
    }

    #[test]
    fn parts_of_a_count_gather_until_they_make_one() {
        let mut input = Input::default();
        input.take_pointer(true);
        assert!(input.motion(0.4, -0.4).is_empty());
        assert!(input.motion(0.4, -0.4).is_empty());
        assert_eq!(input.motion(0.4, -0.4), [rel_event("x", 1), rel_event("y", -1)]);
        assert_eq!(input.motion(2.5, 0.0), [rel_event("x", 2), rel_event("y", 0)]);
        // What was left over is dropped with the pointer, and a number that is none sends nothing.
        input.take_pointer(false);
        input.take_pointer(true);
        assert!(input.motion(0.4, 0.0).is_empty());
        assert!(input.motion(f64::NAN, 1.0).is_empty());
        assert_eq!(input.motion(1e12, 0.0), [rel_event("x", 10_000), rel_event("y", 0)]);
    }

    #[test]
    fn taking_the_pointer_lets_go_of_the_buttons_and_makes_the_next_position_count() {
        let mut input = Input::default();
        input.pointer(SQUARE, 500.0, 500.0);
        input.button(Button::Left, true);
        input.key(0x00, true);
        // The button went down on the tablet; the key stays held.
        assert_eq!(input.take_pointer(true), [button_event("left", false)]);
        assert!(input.take_pointer(true).is_empty());
        input.button(Button::Right, true);
        assert_eq!(input.take_pointer(false), [button_event("right", false)]);
        // The same spot as before the pointer was taken, and the guest's pointer is elsewhere.
        assert_eq!(input.pointer(SQUARE, 500.0, 500.0).len(), 2);
        assert_eq!(input.release_all(), [key_event("a", false)]);
    }

    #[test]
    fn repeats_and_unheld_releases_send_nothing() {
        let mut input = Input::default();
        assert_eq!(input.key(0x00, true), [key_event("a", true)]);
        assert!(input.key(0x00, true).is_empty());
        assert_eq!(input.key(0x00, false), [key_event("a", false)]);
        assert!(input.key(0x00, false).is_empty());
        assert!(input.button(Button::Left, false).is_empty());
    }

    #[test]
    fn both_shift_keys() {
        let mut input = Input::default();
        assert_eq!(input.modifier(0x38, true), [key_event("shift", true)]);
        assert_eq!(input.modifier(0x3C, true), [key_event("shift_r", true)]);
        // Left Shift up, but Shift stays on for the right one.
        assert_eq!(input.modifier(0x38, true), [key_event("shift", false)]);
        assert_eq!(input.modifier(0x3C, false), [key_event("shift_r", false)]);
        // A Shift that was down before the window had the keyboard.
        assert!(input.modifier(0x38, false).is_empty());
    }

    #[test]
    fn caps_lock_is_a_tap_each_time() {
        let mut input = Input::default();
        let tap = [key_event("caps_lock", true), key_event("caps_lock", false)];
        assert_eq!(input.modifier(keys::CAPS_LOCK, true), tap);
        assert_eq!(input.modifier(keys::CAPS_LOCK, false), tap);
        assert!(input.release_all().is_empty());
    }

    #[test]
    fn wheel_steps_gather() {
        let mut input = Input::default();
        assert_eq!(
            input.scroll(0.0, 1.0, false, Gesture::During),
            [button_event("wheel-up", true), button_event("wheel-up", false)]
        );
        assert!(input.scroll(0.0, -POINTS_PER_NOTCH / 2.0, true, Gesture::During).is_empty());
        assert_eq!(
            input.scroll(0.0, -POINTS_PER_NOTCH / 2.0, true, Gesture::During),
            [button_event("wheel-down", true), button_event("wheel-down", false)]
        );
        assert_eq!(input.scroll(-2.0, 0.0, false, Gesture::During).len(), 4);
    }

    #[test]
    fn release_all_lets_go_last_first() {
        let mut input = Input::default();
        input.modifier(0x3B, true);
        input.key(0x08, true);
        input.button(Button::Right, true);
        assert_eq!(
            input.release_all(),
            [key_event("c", false), key_event("ctrl", false), button_event("right", false)]
        );
        assert!(input.release_all().is_empty());
    }

    #[test]
    fn sync_modifiers_presses_and_releases_without_toggling_held_keys() {
        let mut input = Input::default();
        const SHIFT: u64 = 1 << 17;
        const CTRL: u64 = 1 << 18;
        const RSHIFT: u64 = 0x0004;
        // Shift held on click-to-focus presses left shift once; repeating is a no-op.
        let pressed = input.sync_modifiers_raw(SHIFT);
        assert_eq!(pressed.len(), 1);
        assert_eq!((pressed[0].0, pressed[0].2), ("shift", true));
        assert!(input.sync_modifiers_raw(SHIFT).is_empty());
        // Device mask switches to right shift cleanly, and clearing releases both.
        let switched = input.sync_modifiers_raw(SHIFT | RSHIFT | CTRL);
        assert!(switched.iter().any(|&(q, _, d)| q == "shift" && !d));
        assert!(switched.iter().any(|&(q, _, d)| q == "shift_r" && d));
        assert!(switched.iter().any(|&(q, _, d)| q == "ctrl" && d));
        let cleared = input.sync_modifiers_raw(0);
        assert_eq!(cleared.len(), 2);
        assert!(cleared.iter().all(|&(_, _, d)| !d));
        assert!(input.release_all().is_empty());
    }

    #[test]
    fn side_and_extra_buttons_map_and_forward() {
        assert_eq!(Button::from_number(3), Some(Button::Side));
        assert_eq!(Button::from_number(4), Some(Button::Extra));
        assert_eq!(Button::from_number(5), None);

        assert_eq!(Button::Side.name(), "side");
        assert_eq!(Button::Extra.name(), "extra");
        assert_eq!(Button::Side.ring_code(), crate::input_ring::BTN_SIDE);
        assert_eq!(Button::Extra.ring_code(), crate::input_ring::BTN_EXTRA);

        let mut input = Input::default();
        assert_eq!(input.button(Button::Side, true), [button_event("side", true)]);
        assert!(input.button(Button::Side, true).is_empty());
        assert_eq!(input.button(Button::Extra, true), [button_event("extra", true)]);
        assert_eq!(input.button(Button::Side, false), [button_event("side", false)]);
        assert!(input.button(Button::Side, false).is_empty());
        assert_eq!(input.release_all(), [button_event("extra", false)]);
        assert!(input.release_all().is_empty());
    }

    #[test]
    fn command_is_one_line() {
        let line = command(&[key_event("a", true)]);
        assert!(line.ends_with("\r\n"));
        assert_eq!(line.matches('\n').count(), 1);
        let value: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(value["execute"], "input-send-event");
        assert_eq!(value["arguments"]["events"][0]["data"]["key"]["data"], "a");
    }
}
