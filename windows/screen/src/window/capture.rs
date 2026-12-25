//! The captured pointer, for a guest that turns with the mouse, as games do: it stays in the middle of the
//! window, unseen, and the guest gets how far the mouse moves. Ctrl+Alt+M starts and ends it, and it ends
//! whenever the window loses the keyboard. Only Guesthouse's own VMM has a mouse for it.

use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, MOUSE_VIRTUAL_DESKTOP, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RAWMOUSE, RID_INPUT, RIDEV_REMOVE, RIM_TYPEMOUSE,
    RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, GetForegroundWindow, GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN,
};

use super::{TOLD, client_size, set_window_cursor};
use crate::window_input::Raw;

/// How long the bar says how to let go of it.
const TOLD_FOR: Duration = Duration::from_secs(4);
/// The range of a mouse that says where it is.
const ABSOLUTE_RANGE: i64 = 65536;

thread_local! {
    /// Where a mouse that says so was last, in pixels. A remote session's is one.
    static LAST: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
}

/// Starts it, for a window that has the keyboard. False if Windows doesn't let it.
pub(crate) fn begin(window: HWND) -> bool {
    if !TOLD.with(|told| told.focused.get()) || !listen(window, true) {
        return false;
    }
    if !confine(window) {
        listen(window, false);
        return false;
    }
    LAST.with(|last| last.set(None));
    TOLD.with(|told| {
        told.captured.set(true);
        told.no_mouse.set(false);
        told.on_bar.set(false);
        told.hover.set(None);
        told.bar.borrow_mut().summon();
        told.bar_told_until.set(Some(Instant::now() + TOLD_FOR));
        told.bar_changed.set(true);
    });
    set_window_cursor();
    true
}

/// Ends it, if it has begun.
pub(crate) fn end(window: HWND) {
    if !TOLD.with(|told| told.captured.replace(false)) {
        return;
    }
    // SAFETY: lets the pointer go anywhere again.
    let _ = unsafe { ClipCursor(None) };
    listen(window, false);
    TOLD.with(|told| {
        if told.bar_told_until.take().is_some() {
            told.bar.borrow_mut().dismiss();
        }
        told.bar_changed.set(true);
    });
    set_window_cursor();
}

/// The window is somewhere else, or another size, and the pointer has to be in it.
pub(crate) fn follow(window: HWND) {
    if TOLD.with(|told| told.captured.get()) && !confine(window) {
        end(window);
    }
}

/// Ends it if another window is in front. The window hears that it lost the keyboard, but this doesn't count on
/// that for each screen of Windows' own.
pub(crate) fn check(window: HWND) {
    // SAFETY: a plain query.
    if TOLD.with(|told| told.captured.get()) && unsafe { GetForegroundWindow() } != window {
        end(window);
    }
}

/// Keeps the pointer on the pixel in the middle of the window, where it is on no button and no edge.
fn confine(window: HWND) -> bool {
    let (width, height) = client_size(window);
    let mut at = POINT { x: width as i32 / 2, y: height as i32 / 2 };
    // SAFETY: the window is this thread's, and the rectangle lives for the call.
    unsafe {
        ClientToScreen(window, &mut at).as_bool()
            && ClipCursor(Some(&RECT { left: at.x, top: at.y, right: at.x + 1, bottom: at.y + 1 })).is_ok()
    }
}

/// Has Windows send this window what the mice themselves say, or no more of it.
fn listen(window: HWND, on: bool) -> bool {
    let (flags, target) =
        if on { (RAWINPUTDEVICE_FLAGS(0), window) } else { (RIDEV_REMOVE, HWND::default()) };
    // The mouse, in the USB HID Usage Tables: the generic desktop page.
    let mouse = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: flags, hwndTarget: target };
    // SAFETY: one description, which lives for the call.
    unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok()
}

/// A `WM_INPUT`: how far the mouse moved is the guest's while the pointer is captured.
pub(super) fn moved(lparam: LPARAM) {
    if !TOLD.with(|told| told.captured.get()) {
        return;
    }
    let mut input = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: a place as large as is said, for the message being handled.
    let written = unsafe {
        let place = (&raw mut input).cast();
        GetRawInputData(
            HRAWINPUT(lparam.0 as _),
            RID_INPUT,
            Some(place),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if written == u32::MAX || input.header.dwType != RIM_TYPEMOUSE.0 {
        return;
    }
    // SAFETY: that is what it is by its header.
    let mouse = unsafe { input.data.mouse };
    let (x, y) = LAST.with(|last| {
        let (step, now) = step_of(&mouse, last.get(), screen(&mouse));
        last.set(now);
        step
    });
    if (x, y) == (0, 0) {
        return;
    }
    TOLD.with(|told| {
        let mut input = told.input.borrow_mut();
        // A fast mouse says it thousands of times a second.
        if let Some(Raw::Moved(last_x, last_y)) = input.last_mut() {
            (*last_x, *last_y) = (last_x.saturating_add(x), last_y.saturating_add(y));
        } else {
            input.push(Raw::Moved(x, y));
        }
    });
}

/// The size of what a place is said on.
fn screen(mouse: &RAWMOUSE) -> (i32, i32) {
    let all = mouse.usFlags.0 & MOUSE_VIRTUAL_DESKTOP.0 != 0;
    let (width, height) =
        if all { (SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN) } else { (SM_CXSCREEN, SM_CYSCREEN) };
    // SAFETY: plain queries.
    unsafe { (GetSystemMetrics(width), GetSystemMetrics(height)) }
}

/// How far a mouse moved, and where it is now if it says that.
fn step_of(
    mouse: &RAWMOUSE,
    last: Option<(i32, i32)>,
    (width, height): (i32, i32),
) -> ((i32, i32), Option<(i32, i32)>) {
    if mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 == 0 {
        return ((mouse.lLastX, mouse.lLastY), last);
    }
    let pixel = |at: i32, side: i32| (i64::from(at) * i64::from(side) / ABSOLUTE_RANGE) as i32;
    let now = (pixel(mouse.lLastX, width), pixel(mouse.lLastY, height));
    let step = last.map_or((0, 0), |last| (now.0.saturating_sub(last.0), now.1.saturating_sub(last.1)));
    (step, Some(now))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(flags: u16, x: i32, y: i32) -> RAWMOUSE {
        let mut mouse = RAWMOUSE { lLastX: x, lLastY: y, ..Default::default() };
        mouse.usFlags.0 = flags;
        mouse
    }

    #[test]
    fn a_mouse_says_its_steps_and_a_remote_one_its_places() {
        let screen = (1920, 1080);
        assert_eq!(step_of(&mouse(0, 5, -3), None, screen), ((5, -3), None));
        let absolute = MOUSE_MOVE_ABSOLUTE.0;
        let (step, first) = step_of(&mouse(absolute, 32768, 32768), None, screen);
        assert_eq!((step, first), ((0, 0), Some((960, 540))), "from nowhere it has not moved");
        let (step, second) = step_of(&mouse(absolute, 0, 65535), first, screen);
        assert_eq!((step, second), ((-960, 539), Some((0, 1079))));
    }
}
