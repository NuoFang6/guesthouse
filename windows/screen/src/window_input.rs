//! The person's keyboard and mouse in the viewer's window, as the shared input lines
//! (`guesthouse_frames_core::input`). The window's procedure turns each message into a [`Raw`]
//! event; the viewer's loop turns those into lines with what it knows of the picture ([`Place`]).

use guesthouse_frames_core::input::{
    AXIS_HORIZONTAL, AXIS_VERTICAL, BUTTON_EXTRA, BUTTON_LEFT, BUTTON_MIDDLE, BUTTON_RIGHT, BUTTON_SIDE,
    Input, key_from_scan_code, scan_code_from_key,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MAPVK_VK_TO_VSC_EX, MAPVK_VSC_TO_VK_EX, MapVirtualKeyW, ReleaseCapture, SetCapture,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageTime, MSG, PM_NOREMOVE, PeekMessageW, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

/// One thing the person did, as the window saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Raw {
    /// The pointer is at this place in the window's client area.
    At(i32, i32),
    Button {
        code: u32,
        down: bool,
    },
    Key {
        code: u32,
        down: bool,
    },
    /// Wheel movement in Windows' units (120 a notch), positive up or right.
    Wheel {
        axis: u32,
        delta: i32,
    },
    FocusLost,
}

/// Where the picture is in the window: the rectangle it's drawn in, and its own size in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    pub picture: (u32, u32),
}

impl Place {
    /// A point in the window as a point in the picture, kept inside it.
    pub fn picture_point(&self, x: i32, y: i32) -> (f64, f64) {
        let (picture_width, picture_height) = (f64::from(self.picture.0), f64::from(self.picture.1));
        let scale_x = picture_width / f64::from(self.width.max(1.0));
        let scale_y = picture_height / f64::from(self.height.max(1.0));
        let px = ((f64::from(x) - f64::from(self.left)) * scale_x).clamp(0.0, (picture_width - 1.0).max(0.0));
        let py = ((f64::from(y) - f64::from(self.top)) * scale_y).clamp(0.0, (picture_height - 1.0).max(0.0));
        (px, py)
    }
}

/// What a message means, or `None` for one that isn't input. Keys come with their evdev number
/// already; a key Windows repeats while held comes once. Takes and lets go of the mouse capture so
/// a drag that leaves the window still ends in the guest.
pub fn raw_from_message(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<Raw> {
    let low = (lparam.0 & 0xffff) as u16 as i16 as i32;
    let high = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
    let button = |code: u32, down: bool| {
        // SAFETY: the window is this thread's.
        unsafe {
            if down {
                SetCapture(window);
            } else if wparam.0 & 0x73 == 0 {
                // No button left down (MK_LBUTTON, MK_RBUTTON, MK_MBUTTON, MK_XBUTTON1, MK_XBUTTON2).
                let _ = ReleaseCapture();
            }
        }
        Some(Raw::Button { code, down })
    };
    match message {
        WM_MOUSEMOVE => Some(Raw::At(low, high)),
        WM_LBUTTONDOWN => button(BUTTON_LEFT, true),
        WM_LBUTTONUP => button(BUTTON_LEFT, false),
        WM_RBUTTONDOWN => button(BUTTON_RIGHT, true),
        WM_RBUTTONUP => button(BUTTON_RIGHT, false),
        WM_MBUTTONDOWN => button(BUTTON_MIDDLE, true),
        WM_MBUTTONUP => button(BUTTON_MIDDLE, false),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let code = if (wparam.0 >> 16) & 0xffff == 2 { BUTTON_EXTRA } else { BUTTON_SIDE };
            button(code, message == WM_XBUTTONDOWN)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
            let axis = if message == WM_MOUSEHWHEEL { AXIS_HORIZONTAL } else { AXIS_VERTICAL };
            Some(Raw::Wheel { axis, delta })
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => key(message, wparam, lparam),
        WM_KILLFOCUS => Some(Raw::FocusLost),
        _ => None,
    }
}

fn key(message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<Raw> {
    let down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
    let was_down = lparam.0 & (1 << 30) != 0;
    if down && was_down {
        return None;
    }
    let mut scan = ((lparam.0 >> 16) & 0xff) as u32;
    let mut extended = lparam.0 & (1 << 24) != 0;
    if scan == 0 {
        // Keys some programs inject come without a scan code: ask the layout.
        // SAFETY: a plain lookup.
        let mapped = unsafe { MapVirtualKeyW(wparam.0 as u32, MAPVK_VK_TO_VSC_EX) };
        scan = mapped & 0xff;
        extended = mapped & 0xff00 == 0xe000;
    }
    if scan == 0x1d && !extended && altgr_follows(message) {
        return None;
    }
    key_from_scan_code(scan, extended).map(|code| Raw::Key { code, down })
}

/// The letter that a key has on it in this PC's layout, by the guest's number of the key.
pub(crate) fn letter(code: u32) -> Option<char> {
    // No letter is among the keys that were added later.
    let (scan, false) = scan_code_from_key(code)? else { return None };
    // SAFETY: a plain lookup. A letter's key has the letter's own number.
    let key = unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) };
    char::from_u32(key).filter(char::is_ascii_uppercase)
}

/// Whether this left Ctrl is the one Windows makes up before right Alt on a layout with AltGr: the
/// right Alt's message is next in the queue, with the same time.
fn altgr_follows(message: u32) -> bool {
    let mut next = MSG::default();
    // SAFETY: reads the time of the message being handled.
    let time = unsafe { GetMessageTime() };
    // SAFETY: looks at this thread's queue without taking anything.
    unsafe {
        let range = if message == WM_KEYUP || message == WM_SYSKEYUP {
            (WM_KEYUP, WM_SYSKEYUP)
        } else {
            (WM_KEYDOWN, WM_SYSKEYDOWN)
        };
        if !PeekMessageW(&mut next, None, range.0, range.1, PM_NOREMOVE).as_bool() {
            return false;
        }
    }
    let next_scan = (next.lParam.0 >> 16) & 0xff;
    let next_extended = next.lParam.0 & (1 << 24) != 0;
    next_scan == 0x38 && next_extended && next.time as i32 == time
}

/// The loop's side: lines from raw events, the wheel gathered into whole steps, and what's held let
/// go of when the window loses the keyboard.
#[derive(Debug, Default)]
pub struct Translate {
    held_keys: Vec<u32>,
    held_buttons: Vec<u32>,
    wheel: [i32; 2],
}

/// A wheel's notch in Windows' units.
const NOTCH: i32 = 120;

/// The keys of the viewer's own shortcut, Ctrl+Alt+Enter (fullscreen), as the guest's key codes.
const CTRLS: [u32; 2] = [29, 97];
const ALTS: [u32; 2] = [56, 100];
const ENTERS: [u32; 2] = [28, 96];

impl Translate {
    /// Whether `raw` is Enter pressed with a Ctrl and an Alt held: the viewer's fullscreen key,
    /// which the guest never gets (its release then goes nowhere, as its press was never held).
    /// The held keys are the ones the guest got, so the Ctrl Windows makes up for AltGr isn't one.
    pub fn is_fullscreen_key(&self, raw: Raw) -> bool {
        let held = |codes: [u32; 2]| codes.iter().any(|code| self.held_keys.contains(code));
        matches!(raw, Raw::Key { code, down: true } if ENTERS.contains(&code)) && held(CTRLS) && held(ALTS)
    }

    /// The keys that the guest has down.
    pub(crate) fn held_keys(&self) -> &[u32] {
        &self.held_keys
    }

    pub fn take(&mut self, raw: Raw, place: Option<Place>) -> Vec<Input> {
        match raw {
            Raw::At(x, y) => place
                .map(|place| {
                    let (x, y) = place.picture_point(x, y);
                    vec![Input::MoveTo { x, y }]
                })
                .unwrap_or_default(),
            Raw::Button { code, down } => {
                if !hold(&mut self.held_buttons, code, down) {
                    return Vec::new();
                }
                vec![Input::Button { code, down }]
            }
            Raw::Key { code, down } => {
                if !hold(&mut self.held_keys, code, down) {
                    return Vec::new();
                }
                vec![Input::Key { code, down }]
            }
            Raw::Wheel { axis, delta } => {
                let gathered = &mut self.wheel[axis as usize];
                *gathered += delta;
                let notches = *gathered / NOTCH;
                *gathered -= notches * NOTCH;
                if notches == 0 {
                    return Vec::new();
                }
                // The line's steps are positive down; Windows' wheel is positive up. Right is right.
                let steps = if axis == AXIS_VERTICAL { -notches } else { notches };
                vec![Input::Scroll { axis, steps }]
            }
            Raw::FocusLost => {
                let keys = self.held_keys.drain(..).map(|code| Input::Key { code, down: false });
                let buttons = self.held_buttons.drain(..).map(|code| Input::Button { code, down: false });
                self.wheel = [0, 0];
                keys.chain(buttons).collect()
            }
        }
    }
}

/// Notes a press or a let-go; false when it changes nothing (an up for something not down).
fn hold(held: &mut Vec<u32>, code: u32, down: bool) -> bool {
    let was = held.contains(&code);
    held.retain(|other| *other != code);
    if down {
        held.push(code);
        return !was;
    }
    was
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place() -> Place {
        Place { left: 100.0, top: 0.0, width: 640.0, height: 400.0, picture: (1280, 800) }
    }

    #[test]
    fn the_window_point_lands_on_the_picture_scaled_and_kept_inside() {
        assert_eq!(place().picture_point(100, 0), (0.0, 0.0));
        assert_eq!(place().picture_point(420, 200), (640.0, 400.0));
        assert_eq!(place().picture_point(0, -5), (0.0, 0.0));
        assert_eq!(place().picture_point(5000, 5000), (1279.0, 799.0));
    }

    #[test]
    fn no_picture_no_motion() {
        assert_eq!(Translate::default().take(Raw::At(1, 1), None), vec![]);
    }

    #[test]
    fn the_wheel_moves_in_whole_notches_with_the_lines_sign() {
        let mut translate = Translate::default();
        assert_eq!(translate.take(Raw::Wheel { axis: AXIS_VERTICAL, delta: 60 }, None), vec![]);
        assert_eq!(
            translate.take(Raw::Wheel { axis: AXIS_VERTICAL, delta: 60 }, None),
            vec![Input::Scroll { axis: AXIS_VERTICAL, steps: -1 }]
        );
        assert_eq!(
            translate.take(Raw::Wheel { axis: AXIS_HORIZONTAL, delta: 240 }, None),
            vec![Input::Scroll { axis: AXIS_HORIZONTAL, steps: 2 }]
        );
    }

    #[test]
    fn ctrl_alt_enter_is_the_viewers_and_its_release_goes_nowhere() {
        let mut translate = Translate::default();
        let enter = Raw::Key { code: 28, down: true };
        assert!(!translate.is_fullscreen_key(enter));
        translate.take(Raw::Key { code: 29, down: true }, None);
        assert!(!translate.is_fullscreen_key(enter), "Ctrl alone");
        translate.take(Raw::Key { code: 100, down: true }, None);
        assert!(translate.is_fullscreen_key(enter));
        assert!(!translate.is_fullscreen_key(Raw::Key { code: 28, down: false }));
        assert!(translate.take(Raw::Key { code: 28, down: false }, None).is_empty(), "never held");
    }

    #[test]
    fn losing_the_keyboard_lets_go_of_what_is_held() {
        let mut translate = Translate::default();
        translate.take(Raw::Key { code: 29, down: true }, None);
        translate.take(Raw::Key { code: 30, down: true }, None);
        translate.take(Raw::Key { code: 30, down: false }, None);
        translate.take(Raw::Button { code: BUTTON_LEFT, down: true }, None);
        assert_eq!(
            translate.take(Raw::FocusLost, None),
            vec![Input::Key { code: 29, down: false }, Input::Button { code: BUTTON_LEFT, down: false }]
        );
        assert_eq!(translate.take(Raw::Key { code: 29, down: false }, None), vec![], "already let go");
    }
}
