//! Windows' own shortcuts while the viewer has the keyboard. The Windows key and what is pressed
//! with it never reach a window: this PC's shell takes them first, so Win+Shift+Left moved the
//! viewer and not a window in the guest. A low-level keyboard hook sees every key before the
//! shell does, and while the viewer's window has the keyboard it gives those to the guest and
//! keeps them from this PC. In fullscreen the same goes for Alt+Tab, Alt+Esc and Ctrl+Esc, as the
//! guest is the whole screen then; in a window they stay this PC's, so the keyboard can leave.
//!
//! Windows keeps Ctrl+Alt+Del and Win+L from every hook.

use std::cell::{Cell, RefCell};

use guesthouse_frames_core::input::key_from_scan_code;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_RWIN, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_EXTENDED, SetWindowsHookExW,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

use super::TOLD;
use crate::window_input::Raw;

thread_local! {
    static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
    /// The keys kept from this PC and not yet let go of, by scan code and whether it's extended:
    /// a key's release goes where its press went.
    static KEPT: RefCell<Vec<(u32, bool)>> = const { RefCell::new(Vec::new()) };
}

/// What the hook knows of a key and of the moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressed {
    pub virtual_key: u16,
    pub down: bool,
    pub alt: bool,
    pub control: bool,
    /// A Windows key kept from this PC is down.
    pub windows_held: bool,
    /// This key's press was kept from this PC.
    pub kept: bool,
    pub focused: bool,
    pub fullscreen: bool,
}

/// Whether the key is the guest's and not this PC's.
pub(crate) fn is_the_guests(key: Pressed) -> bool {
    if !key.down {
        return key.kept;
    }
    if !key.focused {
        return false;
    }
    let windows = key.virtual_key == VK_LWIN.0 || key.virtual_key == VK_RWIN.0;
    let switches = (key.alt && (key.virtual_key == VK_TAB.0 || key.virtual_key == VK_ESCAPE.0))
        || (key.control && key.virtual_key == VK_ESCAPE.0);
    windows || key.windows_held || (key.fullscreen && switches)
}

/// Starts keeping those keys for the guest, on the window's own thread, which must pump messages.
/// It ends with the process.
pub(crate) fn keep_for_the_guest() {
    if HOOK.with(Cell::get).is_some() {
        return;
    }
    // SAFETY: a hook of this thread's own, with a procedure that lives as long as the program.
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(procedure), None, 0) }.ok();
    HOOK.with(|kept| kept.set(hook));
}

/// The window has the keyboard again. What was held when it lost it may have been let go where no hook sees it,
/// as on the screen of Ctrl+Alt+Del or Win+L, and a Windows key that counts as held takes every other key along.
pub(super) fn forget() {
    KEPT.with(|kept| kept.borrow_mut().clear());
}

unsafe extern "system" fn procedure(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: with HC_ACTION Windows gives a KBDLLHOOKSTRUCT that lives for the call.
        let info = unsafe { *(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
        let key = (info.scanCode & 0xff, info.flags.contains(LLKHF_EXTENDED));
        let windows_keys = [(0x5b, true), (0x5c, true)];
        let (kept, windows_held) = KEPT.with(|kept| {
            let kept = kept.borrow();
            (kept.contains(&key), windows_keys.iter().any(|windows| kept.contains(windows)))
        });
        let pressed = Pressed {
            virtual_key: info.vkCode as u16,
            down,
            alt: info.flags.contains(LLKHF_ALTDOWN),
            // SAFETY: a plain query of the key's state.
            control: unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) } < 0,
            windows_held,
            kept,
            focused: TOLD.with(|told| told.focused.get() && !told.menu_open.get()),
            fullscreen: super::is_fullscreen(),
        };
        if is_the_guests(pressed) {
            KEPT.with(|kept| {
                let mut kept = kept.borrow_mut();
                kept.retain(|other| *other != key);
                if down {
                    kept.push(key);
                }
            });
            if let Some(code) = key_from_scan_code(key.0, key.1) {
                TOLD.with(|told| told.input.borrow_mut().push(Raw::Key { code, down }));
            }
            return LRESULT(1);
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(virtual_key: u16) -> Pressed {
        Pressed {
            virtual_key,
            down: true,
            alt: false,
            control: false,
            windows_held: false,
            kept: false,
            focused: true,
            fullscreen: false,
        }
    }

    #[test]
    fn the_windows_key_and_what_is_pressed_with_it_are_the_guests_while_the_viewer_has_the_keyboard() {
        assert!(is_the_guests(key(VK_LWIN.0)));
        assert!(is_the_guests(key(VK_RWIN.0)));
        assert!(is_the_guests(Pressed { windows_held: true, ..key(0x25) }), "Win+Left");
        assert!(!is_the_guests(key(0x25)), "Left alone comes through the window");
        assert!(!is_the_guests(Pressed { focused: false, ..key(VK_LWIN.0) }));
    }

    #[test]
    fn switching_windows_is_the_guests_only_in_fullscreen() {
        let alt_tab = Pressed { alt: true, ..key(VK_TAB.0) };
        assert!(!is_the_guests(alt_tab));
        assert!(is_the_guests(Pressed { fullscreen: true, ..alt_tab }));
        assert!(is_the_guests(Pressed { fullscreen: true, control: true, ..key(VK_ESCAPE.0) }));
        assert!(!is_the_guests(Pressed { fullscreen: true, ..key(VK_TAB.0) }), "Tab alone");
    }

    #[test]
    fn a_release_goes_where_its_press_went() {
        let up = Pressed { down: false, ..key(VK_LWIN.0) };
        assert!(!is_the_guests(up), "pressed before the viewer had the keyboard");
        assert!(is_the_guests(Pressed { kept: true, focused: false, ..up }), "kept, then the keyboard left");
    }
}
