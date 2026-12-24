//! The viewer's window: its shared state with the frame loop ([`TOLD`]), its making, its procedure
//! (input to the guest, the cursor, the size settling) and its message pump. The frame loop that
//! draws into it is [`crate::viewer`]. It draws no frame of its own ([`frame`]): the guest's picture
//! is the whole window, and the bar over its top edge ([`bar_input`], [`crate::bar`]) has the
//! window's buttons.

mod bar_input;
pub(crate) mod capture;
mod frame;
mod keys;

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    MonitorFromRect, ScreenToClient, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::ImmDisableIME;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect,
    GetWindowRect, IDC_ARROW, IsIconic, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage,
    RegisterClassExW, SIZE_MAXIMIZED, SIZE_MINIMIZED, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, ShowWindow,
    WINDOW_EX_STYLE, WM_DESTROY, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_INPUT, WM_MOVE, WM_PAINT, WM_QUIT,
    WM_SIZE, WNDCLASSEXW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HCURSOR, HTCLIENT, SetCursor, SetForegroundWindow, WM_KILLFOCUS, WM_SETCURSOR, WM_SETFOCUS,
    WM_XBUTTONDOWN, WM_XBUTTONUP, WindowFromPoint,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::bar::{Bar, Hit, Layout, Situation};
use crate::window_input::{Raw, raw_from_message};
use crate::window_state::{RectPx, SavedWindow};

pub(crate) use frame::{is_fullscreen, is_maximized, scale, toggle_fullscreen};

/// What the window's procedure tells the loop.
#[derive(Default)]
pub(crate) struct Told {
    /// The client area changed size.
    pub(crate) resized: Cell<bool>,
    /// The person let go of the window's edge, or maximised or restored it.
    pub(crate) settled: Cell<bool>,
    /// The window wants drawing again.
    pub(crate) repaint: Cell<bool>,
    /// Inside a drag of the window's edge.
    pub(crate) sizing: Cell<bool>,
    /// The person's input since the loop last looked.
    pub(crate) input: RefCell<Vec<Raw>>,
    /// The guest's cursor from its cursor plane, and whether the plane is empty now; see `over` for
    /// what the window shows.
    pub(crate) cursor: Cell<Option<HCURSOR>>,
    pub(crate) cursor_hidden: Cell<bool>,
    /// The bar: when it shows, and where its parts are (the loop lays it out for the window).
    pub(crate) bar: RefCell<Bar>,
    pub(crate) layout: RefCell<Layout>,
    /// The machine's setting: the bar is kept shown.
    pub(crate) kept: Cell<bool>,
    pub(crate) has_picture: Cell<bool>,
    /// The window's DPI over 96, which the bar's sizes are reckoned in.
    pub(crate) scale: Cell<f32>,
    pub(crate) menu_open: Cell<bool>,
    /// The bar's part under the pointer.
    pub(crate) hover: Cell<Option<Hit>>,
    /// The window has the keyboard.
    pub(crate) focused: Cell<bool>,
    /// The guest is on Guesthouse's own VMM, which takes Ctrl+Alt+Del and may have a mouse to capture.
    pub(crate) own_vmm: Cell<bool>,
    /// The pointer is captured ([`capture`]).
    pub(crate) captured: Cell<bool>,
    /// The person chose that in the menu, for the loop to do.
    pub(crate) capture_asked: Cell<bool>,
    /// It was asked for, and this guest has no mouse for it.
    pub(crate) no_mouse: Cell<bool>,
    /// The bar was called to say how to let go of the pointer, and goes then.
    pub(crate) bar_told_until: Cell<Option<std::time::Instant>>,
    /// The bar looks different now: shown, hidden, hovered, or its setting changed.
    pub(crate) bar_changed: Cell<bool>,
    /// The person changed the setting, for the loop to save.
    pub(crate) kept_changed: Cell<bool>,
    /// The machine's setting: text copied on either side is shared. Nothing if there is no way to the guest's
    /// clipboard.
    pub(crate) clipboard: Cell<Option<bool>>,
    /// The person changed it, for the loop to save and to go by.
    pub(crate) clipboard_changed: Cell<bool>,
    /// The pointer is on the shown bar, so it's the arrow and the guest doesn't get it.
    on_bar: Cell<bool>,
    /// The bar's button pressed and not yet let go of.
    pressed: Cell<Option<Hit>>,
    /// Which leaves Windows was asked to tell: bit 1 the client area's, bit 2 the edges'.
    tracking: Cell<u8>,
    /// When the bar's empty part was last pressed, for a double press to maximize.
    last_drag_press: Cell<Option<std::time::Instant>>,
    /// The window's style and place before fullscreen, while it's fullscreen.
    fullscreen: Cell<Option<frame::Restore>>,
}

impl Told {
    pub(crate) fn situation(&self) -> Situation {
        Situation {
            kept: self.kept.get(),
            fullscreen: self.fullscreen.get().is_some(),
            has_picture: self.has_picture.get(),
            menu_open: self.menu_open.get(),
        }
    }

    pub(crate) fn bar_shown(&self) -> bool {
        self.bar.borrow().shown(self.situation())
    }
}

thread_local! {
    pub(crate) static TOLD: Told = Told::default();
}

/// Puts the cursor the window should have now on screen, if the pointer is over the window.
pub(crate) fn show_cursor(window: HWND) {
    let mut at = POINT::default();
    // SAFETY: reads the pointer's place and the window under it.
    unsafe {
        if GetCursorPos(&mut at).is_err() || WindowFromPoint(at) != window {
            return;
        }
        let _ = ScreenToClient(window, &mut at);
    }
    let (width, height) = client_size(window);
    if at.x >= 0 && at.y >= 0 && (at.x as u32) < width && (at.y as u32) < height {
        set_window_cursor();
    }
}

/// The pointer the window shows where the person's pointer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over<C> {
    Arrow,
    Nothing,
    Guest(C),
}

/// Over the bar, or before the guest's picture comes, the arrow. Over the picture, the guest's cursor
/// only while its cursor plane holds one, and nothing otherwise: a compositor that doesn't use the
/// plane (KWin, Sway, Hyprland) draws the pointer into its frames, and the arrow on top of that was a
/// second pointer (seen: the owner's Arch under KWin).
fn over<C>(cursor: Option<C>, hidden: bool, on_bar: bool, has_picture: bool) -> Over<C> {
    match cursor {
        _ if on_bar || !has_picture => Over::Arrow,
        Some(cursor) if !hidden => Over::Guest(cursor),
        _ => Over::Nothing,
    }
}

pub(crate) fn set_window_cursor() {
    let (cursor, hidden, on_bar, has_picture) = TOLD.with(|told| {
        (told.cursor.get(), told.cursor_hidden.get(), told.on_bar.get(), told.has_picture.get())
    });
    if TOLD.with(|told| told.captured.get()) {
        // SAFETY: shows none.
        unsafe { SetCursor(None) };
        return;
    }
    // SAFETY: a cursor this thread made, or the system's arrow.
    unsafe {
        match over(cursor, hidden, on_bar, has_picture) {
            Over::Arrow => SetCursor(LoadCursorW(None, IDC_ARROW).ok()),
            Over::Nothing => SetCursor(None),
            Over::Guest(cursor) => SetCursor(Some(cursor)),
        };
    }
}

/// Handles the thread's waiting messages. False once the window has gone. No key is made into a character: the
/// guest's own layout does that, with its dead keys, and a character with Alt would open the window's menu.
pub(crate) fn pump() -> bool {
    let mut message = MSG::default();
    // SAFETY: the thread's own message queue.
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if message.message == WM_QUIT {
                return false;
            }
            DispatchMessageW(&message);
        }
    }
    true
}

pub(crate) fn client_size(window: HWND) -> (u32, u32) {
    let mut client = RECT::default();
    // SAFETY: the window is this thread's.
    let _ = unsafe { GetClientRect(window, &mut client) };
    ((client.right - client.left).max(0) as u32, (client.bottom - client.top).max(0) as u32)
}

/// This PC's input method would take the keys and write beside the picture. The guest has its own.
fn without_input_method() {
    // SAFETY: a setting of this thread's, before its first window.
    let _ = unsafe { ImmDisableIME(0) };
}

pub(crate) fn make_window(title: &str, width: u32, height: u32) -> windows::core::Result<HWND> {
    without_input_method();
    let class = w!("GuesthouseGuestScreen");
    // SAFETY: registers the class (again is harmless) and makes a window on this thread.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let description = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            // Guesthouse's icon, which build.rs embeds as resource 1.
            hIcon: icon(instance.into(), 0),
            hIconSm: icon(instance.into(), 16),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&description);
        // The client is the whole window (no frame), so the window is the size asked.
        let title = HSTRING::from(title);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width as i32,
            height as i32,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        frame::prepare(window);
        keys::keep_for_the_guest();
        // Started by the service, it comes to the front only as the app allowed when asked.
        let _ = SetForegroundWindow(window);
        Ok(window)
    }
}

pub(crate) fn primary_work_area() -> RectPx {
    // SAFETY: queries primary monitor work area.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            RectPx {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            }
        } else {
            RectPx { left: 0, top: 0, right: 1920, bottom: 1032 }
        }
    }
}

pub(crate) fn active_work_area() -> RectPx {
    // SAFETY: queries monitor work area under the current cursor position.
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                return RectPx {
                    left: info.rcWork.left,
                    top: info.rcWork.top,
                    right: info.rcWork.right,
                    bottom: info.rcWork.bottom,
                };
            }
        }
    }
    primary_work_area()
}

pub(crate) fn work_area_for(saved: SavedWindow) -> RectPx {
    let rect = RECT {
        left: saved.x,
        top: saved.y,
        right: saved.x.saturating_add(saved.width as i32),
        bottom: saved.y.saturating_add(saved.height as i32),
    };
    // SAFETY: queries nearest monitor work area for `rect`.
    unsafe {
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            return RectPx {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            };
        }
    }
    primary_work_area()
}

pub(crate) fn make_window_placed(title: &str, placed: SavedWindow) -> windows::core::Result<HWND> {
    without_input_method();
    let class = w!("GuesthouseGuestScreen");
    // SAFETY: registers the class (again is harmless) and creates a placed window on this thread.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let description = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: icon(instance.into(), 0),
            hIconSm: icon(instance.into(), 16),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&description);
        let title_h = HSTRING::from(title);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(title_h.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            placed.x,
            placed.y,
            placed.width as i32,
            placed.height as i32,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        frame::prepare(window);
        keys::keep_for_the_guest();
        let _ = ShowWindow(window, if placed.maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL });
        let _ = SetForegroundWindow(window);
        Ok(window)
    }
}

pub(crate) fn window_rect(window: HWND) -> Option<(i32, i32, u32, u32)> {
    let mut rect = RECT::default();
    // SAFETY: reads this thread's window rectangle.
    unsafe { GetWindowRect(window, &mut rect).ok()? };
    let w = (rect.right - rect.left).max(0) as u32;
    let h = (rect.bottom - rect.top).max(0) as u32;
    (w > 0 && h > 0).then_some((rect.left, rect.top, w, h))
}

pub(crate) fn is_minimized(window: HWND) -> bool {
    // SAFETY: plain query.
    unsafe { IsIconic(window).as_bool() }
}

/// The embedded icon at `size` pixels (0 for the system's large size), or none.
fn icon(
    instance: windows::Win32::Foundation::HINSTANCE,
    size: i32,
) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use windows::Win32::UI::WindowsAndMessaging::{HICON, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, LoadImageW};
    let flags = if size == 0 { LR_DEFAULTSIZE | LR_SHARED } else { LR_SHARED };
    // SAFETY: loads an icon resource of this module by its number.
    unsafe {
        LoadImageW(Some(instance), PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, size, size, flags)
    }
    .map_or(HICON::default(), |image| HICON(image.0))
}

pub(crate) extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(result) = frame::handle(window, message, wparam, lparam) {
        return result;
    }
    // The pointer on the bar is the bar's, not the guest's.
    if let Some(result) = bar_input::handle(window, message, lparam) {
        return result;
    }
    if let Some(raw) = raw_from_message(window, message, wparam, lparam) {
        TOLD.with(|told| told.input.borrow_mut().push(raw));
    }
    match message {
        // Every key goes to the guest, Alt and F10 included, so none opens the window's menu.
        windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN
        | windows::Win32::UI::WindowsAndMessaging::WM_KEYUP
        | windows::Win32::UI::WindowsAndMessaging::WM_SYSKEYDOWN
        | windows::Win32::UI::WindowsAndMessaging::WM_SYSKEYUP => LRESULT(0),
        WM_XBUTTONDOWN | WM_XBUTTONUP => LRESULT(1),
        WM_SETCURSOR if (lparam.0 & 0xffff) as u32 == HTCLIENT => {
            set_window_cursor();
            LRESULT(1)
        }
        WM_INPUT => {
            capture::moved(lparam);
            // SAFETY: Windows frees what the message brought in there.
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        WM_KILLFOCUS | WM_SETFOCUS => {
            if message == WM_KILLFOCUS {
                // Here and not in the loop, which may be busy: the pointer is this PC's at once.
                capture::end(window);
            } else {
                keys::forget();
            }
            // The bar's hint says where the keys go.
            TOLD.with(|told| {
                told.focused.set(message == WM_SETFOCUS);
                told.no_mouse.set(false);
                told.bar_changed.set(true);
            });
            LRESULT(0)
        }
        // Without a change of size too, as when a monitor goes.
        WM_MOVE => {
            capture::follow(window);
            LRESULT(0)
        }
        WM_SIZE => {
            if wparam.0 as u32 != SIZE_MINIMIZED {
                TOLD.with(|told| {
                    told.resized.set(true);
                    if !told.sizing.get() || wparam.0 as u32 == SIZE_MAXIMIZED {
                        told.settled.set(true);
                    }
                });
            }
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            TOLD.with(|told| {
                told.sizing.set(false);
                told.settled.set(true);
            });
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_ENTERSIZEMOVE => {
            TOLD.with(|told| told.sizing.set(true));
            LRESULT(0)
        }
        WM_PAINT => {
            // SAFETY: the window is this thread's.
            let _ = unsafe { ValidateRect(Some(window), None) };
            TOLD.with(|told| told.repaint.set(true));
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // A monitor's mode changed: its refresh may have.
        windows::Win32::UI::WindowsAndMessaging::WM_DISPLAYCHANGE => {
            TOLD.with(|told| told.settled.set(true));
            LRESULT(0)
        }
        WM_DESTROY => {
            capture::end(window);
            // SAFETY: ends this thread's loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: the default for everything else.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::{Over, over};

    #[test]
    fn the_picture_has_the_guests_cursor_only_while_its_plane_holds_one() {
        // A compositor that never uses the plane (KWin, Sway): no shape ever comes, so no second pointer.
        assert_eq!(over::<u8>(None, false, false, true), Over::Nothing);
        assert_eq!(over::<u8>(None, true, false, true), Over::Nothing);
        // GNOME: its shape, and nothing while it hides the cursor.
        assert_eq!(over(Some(7), false, false, true), Over::Guest(7));
        assert_eq!(over(Some(7), true, false, true), Over::Nothing);
        // The bar, and the wait before the first picture, have the arrow.
        assert_eq!(over(Some(7), false, true, true), Over::Arrow);
        assert_eq!(over::<u8>(None, false, false, false), Over::Arrow);
    }
}
