//! The pointer and the bar ([`crate::bar`]): where the pointer is calls the bar or sends it away,
//! the pointer on the shown bar is the bar's (the arrow, and the guest doesn't get it), and the
//! bar's buttons do what they say. Pressing the bar's empty part moves the window as a title bar
//! would (snapping included), and pressing it twice maximizes or restores it.
//!
//! The pointer at the window's very edge is over the non-client area (the edge resizes), so moves
//! and leaves come from both areas, and a leave counts only once the pointer is off the window.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, ReleaseCapture, SetCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
    TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, HTCAPTION, MF_CHECKED, MF_STRING, MF_UNCHECKED,
    PostMessageW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SendMessageW, ShowWindow, TPM_LEFTALIGN,
    TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenu, WM_CAPTURECHANGED, WM_CLOSE, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_NCLBUTTONDOWN, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_RBUTTONDOWN,
    WM_XBUTTONDOWN, WindowFromPoint,
};
use windows::core::w;

use super::{TOLD, frame, set_window_cursor};
use crate::bar::Hit;
use crate::window_input::{Raw, ctrl_alt_del};

const CLIENT: u8 = 1;
const EDGES: u8 = 2;

/// A pointer message, for the bar. `Some` when the bar took it and the guest doesn't get it.
pub(super) fn handle(window: HWND, message: u32, lparam: LPARAM) -> Option<LRESULT> {
    if TOLD.with(|told| told.captured.get()) {
        return None;
    }
    let client = || ((lparam.0 & 0xffff) as i16 as i32, ((lparam.0 >> 16) & 0xffff) as i16 as i32);
    match message {
        WM_MOUSEMOVE => {
            track(window, CLIENT);
            let (x, y) = client();
            moved(window, x, y, true).then_some(LRESULT(0))
        }
        WM_NCMOUSEMOVE => {
            // At the window's edge: only the bar's resting at the top edge cares.
            track(window, EDGES);
            let (x, y) = client();
            let mut at = POINT { x, y };
            // SAFETY: the window is this thread's.
            let _ = unsafe { ScreenToClient(window, &mut at) };
            moved(window, at.x, at.y, false);
            None
        }
        WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
            let area = if message == WM_MOUSELEAVE { CLIENT } else { EDGES };
            TOLD.with(|told| told.tracking.set(told.tracking.get() & !area));
            if !pointer_over(window) {
                left();
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            let (x, y) = client();
            pressed(window, message, x, y)
        }
        WM_CAPTURECHANGED => {
            // Capture taken away with a button pressed (no release will come): let go of it.
            TOLD.with(|told| told.pressed.set(None));
            None
        }
        WM_LBUTTONUP => {
            // Ups always go on to the guest too: one whose down it didn't get goes nowhere.
            let (x, y) = client();
            released(window, x, y);
            None
        }
        _ => None,
    }
}

/// Has Windows say when the pointer leaves `area`, if it isn't already.
fn track(window: HWND, area: u8) {
    if TOLD.with(|told| told.tracking.get() & area != 0) {
        return;
    }
    let flags = if area == EDGES { TME_LEAVE | TME_NONCLIENT } else { TME_LEAVE };
    let mut asked = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: flags,
        hwndTrack: window,
        dwHoverTime: 0,
    };
    // SAFETY: a description that lives for the call.
    if unsafe { TrackMouseEvent(&mut asked) }.is_ok() {
        TOLD.with(|told| told.tracking.set(told.tracking.get() | area));
    }
}

fn pointer_over(window: HWND) -> bool {
    let mut at = POINT::default();
    // SAFETY: reads the pointer's place and the window under it.
    unsafe { GetCursorPos(&mut at).is_ok() && WindowFromPoint(at) == window }
}

/// The pointer is at (`x`, `y`) in the client area's pixels. True when it's on the shown bar or a
/// press on the bar is held, so the guest doesn't get it.
fn moved(window: HWND, x: i32, y: i32, in_client: bool) -> bool {
    let now = Instant::now();
    let (on_bar, cursor_changed, held) = TOLD.with(|told| {
        let situation = told.situation();
        // The bar's rules are in pixels at 96 DPI.
        let scale = told.scale.get().max(1.0);
        let bottom = (told.layout.borrow().bottom() / scale).ceil() as i32;
        let at = (y as f32 / scale).floor() as i32;
        let changed = told.bar.borrow_mut().pointer_at(at, bottom, situation, now);
        let hit =
            if in_client && told.bar_shown() { told.layout.borrow().hit(x as f32, y as f32) } else { None };
        if changed || told.hover.replace(hit) != hit {
            told.bar_changed.set(true);
        }
        let on_bar = hit.is_some();
        (on_bar, told.on_bar.replace(on_bar) != on_bar, told.pressed.get().is_some())
    });
    if cursor_changed && in_client {
        set_window_cursor();
    }
    let _ = window;
    on_bar || held
}

/// The pointer has gone off the window.
fn left() {
    TOLD.with(|told| {
        told.bar.borrow_mut().pointer_left(Instant::now());
        told.on_bar.set(false);
        if told.hover.take().is_some() {
            told.bar_changed.set(true);
        }
    });
}

/// After something that had the pointer to itself (the menu, a move): the pointer as it is now.
fn look_again(window: HWND) {
    let mut at = POINT::default();
    // SAFETY: reads the pointer's place; the window is this thread's.
    let found = unsafe { GetCursorPos(&mut at).is_ok() && ScreenToClient(window, &mut at).as_bool() };
    if found && pointer_over(window) {
        moved(window, at.x, at.y, true);
    } else {
        left();
    }
}

fn pressed(window: HWND, message: u32, x: i32, y: i32) -> Option<LRESULT> {
    let hit =
        TOLD.with(|told| if told.bar_shown() { told.layout.borrow().hit(x as f32, y as f32) } else { None });
    let Some(hit) = hit else {
        // A press on the picture sends a called bar away; a kept one stays.
        TOLD.with(|told| {
            let before = told.bar_shown();
            told.bar.borrow_mut().dismiss();
            if told.bar_shown() != before {
                told.bar_changed.set(true);
            }
        });
        return None;
    };
    if message == WM_LBUTTONDOWN {
        if hit == Hit::Drag {
            drag(window);
        } else {
            TOLD.with(|told| told.pressed.set(Some(hit)));
            // SAFETY: the window is this thread's; it gets the release even off the button.
            unsafe { SetCapture(window) };
        }
    }
    Some(LRESULT(0))
}

fn released(window: HWND, x: i32, y: i32) {
    let Some(pressed) = TOLD.with(|told| told.pressed.take()) else { return };
    // SAFETY: lets go of the capture taken at the press.
    let _ = unsafe { ReleaseCapture() };
    let now = TOLD.with(|told| told.layout.borrow().hit(x as f32, y as f32));
    if now == Some(pressed) {
        act(window, pressed);
    }
}

/// The bar's empty part pressed: the window moves with the pointer, as by a title bar.
fn drag(window: HWND) {
    if frame::is_fullscreen() {
        return;
    }
    let now = Instant::now();
    // SAFETY: a plain query.
    let double = Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
    let again =
        TOLD.with(|told| told.last_drag_press.replace(Some(now))).is_some_and(|then| now - then <= double);
    if again {
        TOLD.with(|told| told.last_drag_press.set(None));
        act(window, Hit::Maximize);
        return;
    }
    let mut at = POINT::default();
    // SAFETY: hands the press to Windows' own moving, which returns once the button is up.
    unsafe {
        let _ = GetCursorPos(&mut at);
        let _ = ReleaseCapture();
        let packed = (at.x as u16 as isize) | ((at.y as u16 as isize) << 16);
        SendMessageW(window, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(packed)));
    }
    look_again(window);
}

fn act(window: HWND, hit: Hit) {
    // SAFETY: this thread's window shown, maximized, restored or closed.
    unsafe {
        match hit {
            Hit::Fullscreen => frame::toggle_fullscreen(window),
            Hit::More => more(window),
            Hit::Minimize => {
                let _ = ShowWindow(window, SW_MINIMIZE);
            }
            Hit::Maximize if frame::is_fullscreen() => frame::toggle_fullscreen(window),
            Hit::Maximize => {
                let _ =
                    ShowWindow(window, if frame::is_maximized(window) { SW_RESTORE } else { SW_MAXIMIZE });
            }
            Hit::Close => {
                let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            // Capture is the Linux screen's button; this bar has it in its menu.
            Hit::Guest | Hit::Drag | Hit::Capture | Hit::Edge(_) => {}
        }
    }
}

/// The More menu, under its button. The frame loop waits while it's open, as Windows runs the menu
/// on this thread.
fn more(window: HWND) {
    const KEEP: usize = 1;
    const FULLSCREEN: usize = 2;
    const CAPTURE: usize = 3;
    const CTRL_ALT_DEL: usize = 4;
    const CLIPBOARD: usize = 5;
    let (kept, clipboard, button) = TOLD.with(|told| {
        let layout = told.layout.borrow();
        let button = layout.buttons.iter().find(|(hit, _)| *hit == Hit::More).map(|(_, rect)| *rect);
        (told.kept.get(), told.clipboard.get(), button)
    });
    let Some(button) = button else { return };
    // The menu gets the keys from here on, also the end of those that are held.
    TOLD.with(|told| told.input.borrow_mut().push(Raw::FocusLost));
    // SAFETY: a menu this makes, shows and destroys, on this thread's window.
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let check = if kept { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | check, KEEP, w!("Keep the Bar Shown"));
        if let Some(shares) = clipboard {
            let check = if shares { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, MF_STRING | check, CLIPBOARD, w!("Share the Clipboard"));
        }
        let fullscreen = if frame::is_fullscreen() {
            w!("Leave Fullscreen\tCtrl+Alt+Enter")
        } else {
            w!("Fullscreen\tCtrl+Alt+Enter")
        };
        let _ = AppendMenuW(menu, MF_STRING, FULLSCREEN, fullscreen);
        if TOLD.with(|told| told.own_vmm.get()) {
            let _ = AppendMenuW(menu, MF_STRING, CAPTURE, w!("Capture the Mouse\tCtrl+Alt+M"));
            let _ = AppendMenuW(menu, MF_STRING, CTRL_ALT_DEL, w!("Send Ctrl+Alt+Del"));
        }
        let mut at = POINT { x: button.left as i32, y: button.bottom as i32 + 4 };
        let _ = ClientToScreen(window, &mut at);
        TOLD.with(|told| told.menu_open.set(true));
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
            at.x,
            at.y,
            None,
            window,
            None,
        );
        TOLD.with(|told| told.menu_open.set(false));
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    };
    match chosen {
        KEEP => TOLD.with(|told| {
            told.kept.set(!kept);
            // Turned off under the pointer, it stays until the pointer moves below it.
            if kept {
                told.bar.borrow_mut().summon();
            }
            told.kept_changed.set(true);
            told.bar_changed.set(true);
        }),
        FULLSCREEN => frame::toggle_fullscreen(window),
        CAPTURE => TOLD.with(|told| told.capture_asked.set(true)),
        // Windows keeps the keys themselves for this PC.
        CTRL_ALT_DEL => TOLD.with(|told| told.input.borrow_mut().extend(ctrl_alt_del())),
        CLIPBOARD => TOLD.with(|told| {
            told.clipboard.set(clipboard.map(|shares| !shares));
            told.clipboard_changed.set(true);
        }),
        _ => {}
    }
    look_again(window);
}
