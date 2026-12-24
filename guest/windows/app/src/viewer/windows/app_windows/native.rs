//! What the helper asks of Windows: its constants and small calls that take and give plain values, as
//! app-windows-native.cs declared them. A window is its handle as a number here, so the cells can be
//! kept by it and handed between threads.

use std::ffi::c_void;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DwmSetWindowAttribute};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, QueryFullProcessImageNameW};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

/// A window, by its handle.
pub type Hwnd = isize;

pub fn hwnd(h: Hwnd) -> HWND {
    h as HWND
}

/// A rectangle as Windows gives it: left, top, right, bottom.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Rect {
    pub fn win32(self) -> RECT {
        RECT { left: self.l, top: self.t, right: self.r, bottom: self.b }
    }

    pub fn from_win32(rect: RECT) -> Rect {
        Rect { l: rect.left, t: rect.top, r: rect.right, b: rect.bottom }
    }
}

pub const DWMWA_CAPTION_BUTTON_BOUNDS: u32 = 5;
pub const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
pub const DWMWA_CLOAKED: u32 = 14;
// Windows 11
pub const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
pub const DWMWCP_DEFAULT: i32 = 0;
pub const DWMWCP_DONOTROUND: i32 = 1;
pub const DWMWCP_ROUNDSMALL: i32 = 3;
pub const DWM_TNP_RECTDESTINATION: u32 = 1;
pub const DWM_TNP_RECTSOURCE: u32 = 2;
pub const DWM_TNP_OPACITY: u32 = 4;
pub const DWM_TNP_VISIBLE: u32 = 8;
pub const DWM_TNP_SOURCECLIENTAREAONLY: u32 = 0x10;
pub const GWL_STYLE: i32 = -16;
pub const GWL_EXSTYLE: i32 = -20;
pub const GW_OWNER: u32 = 4;
pub const GW_ENABLEDPOPUP: u32 = 6;
pub const GA_PARENT: u32 = 1;
pub const WS_DISABLED: i64 = 0x0800_0000;
pub const LWA_ALPHA: u32 = 2;
pub const SWP_NOSIZE: u32 = 1;
pub const SWP_NOMOVE: u32 = 2;
pub const SWP_NOZORDER: u32 = 4;
pub const SWP_NOACTIVATE: u32 = 0x10;
pub const SWP_SHOWWINDOW: u32 = 0x40;
pub const SWP_ASYNCWINDOWPOS: u32 = 0x4000;
pub const SM_CXSCREEN: i32 = 0;
pub const SM_CYSCREEN: i32 = 1;
pub const SM_XVIRTUALSCREEN: i32 = 76;
pub const SM_YVIRTUALSCREEN: i32 = 77;
pub const SM_CXVIRTUALSCREEN: i32 = 78;
pub const SM_CYVIRTUALSCREEN: i32 = 79;
pub const SPI_GETWORKAREA: u32 = 0x30;
pub const WM_DISPLAYCHANGE: u32 = 0x7E;
pub const WM_SETTINGCHANGE: u32 = 0x1A;
pub const WM_WTSSESSION_CHANGE: u32 = 0x2B1;
pub const WM_DPICHANGED: u32 = 0x02E0;
pub const WM_CLOSE: u32 = 0x10;
pub const SW_MINIMIZE: i32 = 6;
pub const SW_RESTORE: i32 = 9;
pub const SW_SHOWNOACTIVATE: i32 = 4;
pub const SW_MAXIMIZE: i32 = 3;
pub const GUI_INMOVESIZE: u32 = 2;
pub const STATE_SYSTEM_INVISIBLE: u32 = 0x8000;
pub const STATE_SYSTEM_OFFSCREEN: u32 = 0x10000;
pub const WTS_SESSION_LOCK: usize = 7;
pub const WTS_SESSION_UNLOCK: usize = 8;
pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
// what DWM has of the window, which a WinUI or Chromium window draws nowhere else
pub const PW_RENDERFULLCONTENT: u32 = 2;

// Window styles are read as 64-bit and masked to 32 bits before testing bits.
pub const MASK32: i64 = 0xFFFF_FFFF;
pub const WS_SYSMENU: i64 = 0x0008_0000;
pub const WS_MINIMIZEBOX: i64 = 0x0002_0000;
pub const WS_MAXIMIZEBOX: i64 = 0x0001_0000;
pub const WS_POPUP: i64 = 0x8000_0000;
pub const WS_CAPTION: i64 = 0x00C0_0000;
pub const WS_THICKFRAME: i64 = 0x0004_0000;
pub const WS_EX_TOPMOST: i64 = 0x8;
pub const WS_EX_TRANSPARENT: i64 = 0x20;
pub const WS_EX_TOOLWINDOW: i64 = 0x80;
pub const WS_EX_LAYERED: i64 = 0x80000;
pub const WS_EX_NOACTIVATE: i64 = 0x0800_0000;

// WinEvents. OBJECT events carry idObject 0 (OBJID_WINDOW) when they are about the window itself.
pub const EV_FOREGROUND: u32 = 0x0003;
pub const EV_MOVESIZESTART: u32 = 0x000A;
pub const EV_MOVESIZEEND: u32 = 0x000B;
pub const EV_MINIMIZESTART: u32 = 0x0016;
pub const EV_MINIMIZEEND: u32 = 0x0017;
pub const EV_DESTROY: u32 = 0x8001;
pub const EV_HIDE: u32 = 0x8003;
pub const EV_LOCATION: u32 = 0x800B;
pub const EV_NAME: u32 = 0x800C;
pub const EV_CLOAKED: u32 = 0x8017;
pub const EV_UNCLOAKED: u32 = 0x8018;
pub const WINEVENT_OUTOFCONTEXT: u32 = 0;
pub const WINEVENT_SKIPOWNPROCESS: u32 = 2;

#[link(name = "user32")]
unsafe extern "system" {
    // Declared here, as windows-sys has it only with the XPS printing API.
    pub fn PrintWindow(hwnd: HWND, hdc: *mut c_void, flags: u32) -> i32;
}

/// Text as Windows takes it: UTF-16 with a 0 at the end.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 up to its first 0, as text.
pub fn from_wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

pub fn is_window(h: Hwnd) -> bool {
    // SAFETY: a plain query; any handle is taken.
    unsafe { wm::IsWindow(hwnd(h)) != 0 }
}

pub fn is_window_visible(h: Hwnd) -> bool {
    // SAFETY: as above.
    unsafe { wm::IsWindowVisible(hwnd(h)) != 0 }
}

pub fn is_iconic(h: Hwnd) -> bool {
    // SAFETY: as above.
    unsafe { wm::IsIconic(hwnd(h)) != 0 }
}

pub fn is_zoomed(h: Hwnd) -> bool {
    // SAFETY: as above.
    unsafe { wm::IsZoomed(hwnd(h)) != 0 }
}

pub fn is_hung(h: Hwnd) -> bool {
    // SAFETY: as above.
    unsafe { wm::IsHungAppWindow(hwnd(h)) != 0 }
}

pub fn get_window(h: Hwnd, command: u32) -> Hwnd {
    // SAFETY: as above.
    unsafe { wm::GetWindow(hwnd(h), command) as Hwnd }
}

pub fn get_ancestor(h: Hwnd, flags: u32) -> Hwnd {
    // SAFETY: as above.
    unsafe { wm::GetAncestor(hwnd(h), flags) as Hwnd }
}

pub fn desktop_window() -> Hwnd {
    // SAFETY: no arguments.
    unsafe { wm::GetDesktopWindow() as Hwnd }
}

/// The desktop with its icons, 0 while Explorer is not up.
pub fn shell_window() -> Hwnd {
    // SAFETY: no arguments.
    unsafe { wm::GetShellWindow() as Hwnd }
}

pub fn foreground_window() -> Hwnd {
    // SAFETY: no arguments.
    unsafe { wm::GetForegroundWindow() as Hwnd }
}

pub fn show_window_async(h: Hwnd, command: i32) -> bool {
    // SAFETY: a plain request; any handle is taken.
    unsafe { wm::ShowWindowAsync(hwnd(h), command) != 0 }
}

pub fn post_message(h: Hwnd, message: u32) -> bool {
    // SAFETY: as above, with no pointers in the message.
    unsafe { wm::PostMessageW(hwnd(h), message, 0, 0) != 0 }
}

/// The window's thread and process.
pub fn thread_process(h: Hwnd) -> (u32, u32) {
    let mut pid = 0u32;
    // SAFETY: the process id is written to a local.
    let thread = unsafe { wm::GetWindowThreadProcessId(hwnd(h), &mut pid) };
    (thread, pid)
}

pub fn class_of(h: Hwnd) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: the buffer holds as many units as said.
    let length = unsafe { wm::GetClassNameW(hwnd(h), buffer.as_mut_ptr(), 256) };
    String::from_utf16_lossy(&buffer[..length.clamp(0, 256) as usize])
}

pub fn text_of(h: Hwnd) -> String {
    let mut buffer = [0u16; 512];
    // SAFETY: as above.
    let length = unsafe { wm::GetWindowTextW(hwnd(h), buffer.as_mut_ptr(), 512) };
    String::from_utf16_lossy(&buffer[..length.clamp(0, 512) as usize])
}

pub fn window_rect(h: Hwnd) -> Option<Rect> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: the rectangle is a local.
    (unsafe { wm::GetWindowRect(hwnd(h), &mut rect) } != 0).then(|| Rect::from_win32(rect))
}

/// A DWM attribute that is a rectangle, or None when DWM does not say.
pub fn dwm_rect(h: Hwnd, attribute: u32) -> Option<Rect> {
    let mut rect = Rect::default();
    // SAFETY: the rectangle is a local of the size given.
    let result = unsafe { DwmGetWindowAttribute(hwnd(h), attribute, (&raw mut rect).cast(), 16) };
    (result == 0).then_some(rect)
}

/// A DWM attribute that is a number, or None when DWM does not say.
pub fn dwm_int(h: Hwnd, attribute: u32) -> Option<i32> {
    let mut value = 0i32;
    // SAFETY: as above.
    let result = unsafe { DwmGetWindowAttribute(hwnd(h), attribute, (&raw mut value).cast(), 4) };
    (result == 0).then_some(value)
}

/// Whether DWM took the number.
pub fn dwm_set_int(h: Hwnd, attribute: u32, value: i32) -> bool {
    // SAFETY: as above.
    unsafe { DwmSetWindowAttribute(hwnd(h), attribute, (&raw const value).cast(), 4) == 0 }
}

/// Whether the window is cloaked: 0 when DWM does not say.
pub fn cloaked(h: Hwnd) -> bool {
    dwm_int(h, DWMWA_CLOAKED).unwrap_or(0) != 0
}

/// The frame DWM draws, else the window rectangle.
pub fn frame_or_rect(h: Hwnd) -> Option<Rect> {
    dwm_rect(h, DWMWA_EXTENDED_FRAME_BOUNDS).or_else(|| window_rect(h))
}

pub fn window_long(h: Hwnd, index: i32) -> i64 {
    // SAFETY: a plain query.
    unsafe { wm::GetWindowLongPtrW(hwnd(h), index) as i64 }
}

pub fn set_window_long(h: Hwnd, index: i32, value: i64) {
    // SAFETY: a plain request.
    unsafe { wm::SetWindowLongPtrW(hwnd(h), index, value as isize) };
}

pub fn set_window_pos(h: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, height: i32, flags: u32) -> bool {
    // SAFETY: a plain request.
    unsafe { wm::SetWindowPos(hwnd(h), hwnd(after), x, y, w, height, flags) != 0 }
}

pub fn set_layered_alpha(h: Hwnd, alpha: u8) {
    // SAFETY: a plain request.
    unsafe { wm::SetLayeredWindowAttributes(hwnd(h), 0, alpha, LWA_ALPHA) };
}

pub fn metric(index: i32) -> i32 {
    // SAFETY: a plain query.
    unsafe { wm::GetSystemMetrics(index) }
}

/// The work area of the main monitor, or None when Windows does not say.
pub fn work_area() -> Option<Rect> {
    let mut rect = Rect::default();
    // SAFETY: the rectangle is a local, as the action writes.
    (unsafe { wm::SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut rect).cast(), 0) } != 0).then_some(rect)
}

/// Whether Windows shows a window opening, minimizing and maximizing as a movement, or None when it does not say.
pub fn windows_move() -> Option<bool> {
    let mut info = wm::ANIMATIONINFO { cbSize: size_of::<wm::ANIMATIONINFO>() as u32, iMinAnimate: 0 };
    // SAFETY: the structure is a local of the size it says, as the action writes.
    let read =
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETANIMATION, info.cbSize, (&raw mut info).cast(), 0) };
    (read != 0).then_some(info.iMinAnimate != 0)
}

/// Whether the user's own settings have it so, as they are read at sign-in. Windows does unless it was turned off.
pub fn user_wants_windows_to_move() -> bool {
    let key: Vec<u16> = "Control Panel\\Desktop\\WindowMetrics\0".encode_utf16().collect();
    let value: Vec<u16> = "MinAnimate\0".encode_utf16().collect();
    let mut text = [0u16; 16];
    let mut bytes = size_of_val(&text) as u32;
    // SAFETY: the names end in a zero, and the buffer is a local of the size given.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    read != 0 || text[0] != u16::from(b'0')
}

/// Sets that until the user signs out. It is not written to the user's settings.
pub fn set_windows_move(on: bool) {
    let mut info =
        wm::ANIMATIONINFO { cbSize: size_of::<wm::ANIMATIONINFO>() as u32, iMinAnimate: i32::from(on) };
    // SAFETY: the structure is a local of the size it says, which the action only reads.
    unsafe { wm::SystemParametersInfoW(wm::SPI_SETANIMATION, info.cbSize, (&raw mut info).cast(), 0) };
}

/// The full path of a process's program, "" when it cannot be read.
pub fn full_path_of(pid: u32) -> String {
    // SAFETY: the handle is closed below; the buffer holds as many units as said.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return String::new();
        }
        let mut path = vec![0u16; 1024];
        let mut size = 1024u32;
        let read = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut size) != 0;
        CloseHandle(process);
        if read { String::from_utf16_lossy(&path[..(size as usize).min(1024)]) } else { String::new() }
    }
}

/// Whether a process runs as administrator or does not say. Input from this one does not reach it.
pub fn process_out_of_reach(pid: u32) -> bool {
    // SAFETY: the handles are closed below, and the answer goes into a local of the size said.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return true;
        }
        let mut token = std::ptr::null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0;
        CloseHandle(process);
        if !opened {
            return true;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        let mut got = 0;
        let read =
            GetTokenInformation(token, TokenElevation, (&raw mut elevation).cast(), size, &mut got) != 0;
        CloseHandle(token);
        !read || elevation.TokenIsElevated != 0
    }
}

/// The last part of a path, as Path.GetFileName takes it.
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// The file name without its last extension, as Path.GetFileNameWithoutExtension takes it.
pub fn file_stem(path: &str) -> &str {
    let name = file_name(path);
    match name.rfind('.') {
        Some(dot) => &name[..dot],
        None => name,
    }
}

/// The folder of a path, as Path.GetDirectoryName takes it for the paths here: "" for none.
pub fn directory_of(path: &str) -> String {
    match path.rfind(['\\', '/']) {
        Some(0) | None => String::new(),
        Some(at) if at == 2 && path.as_bytes()[1] == b':' => path[..3].to_owned(),
        Some(at) => path[..at].to_owned(),
    }
}
