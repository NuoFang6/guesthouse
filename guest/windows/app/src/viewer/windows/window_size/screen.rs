//! The screen through Windows' own calls, as window-size.ps1 compiled them.

use super::{Mode, Screen};
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::Duration;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
    DISPLAY_DEVICEW, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
    EnumDisplayDevicesW, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow,
};
use windows_sys::Win32::UI::Shell::{QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, WS_CAPTION,
};

/// The display driver's monitor, from its EDID. Its adapter's name is no help: remoteman's is called
/// the same.
const OUR_MONITOR: &str = r"MONITOR\GHS0001\";
const PAUSE: Duration = Duration::from_millis(30);
/// How often the window in front is looked for, a [`PAUSE`] apart.
const LOOKS: u32 = 4;

pub struct Windows;

impl Screen for Windows {
    fn find(&mut self) -> Option<Vec<u16>> {
        for number in 0.. {
            let mut found = display_device();
            // SAFETY: the structure is the size it says.
            if unsafe { EnumDisplayDevicesW(null(), number, &mut found, 0) } == 0 {
                return None;
            }
            let name = with_end(&found.DeviceName);
            if found.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0 && has_our_monitor(&name) {
                // A display with no name is none, as PowerShell took it.
                return (name.len() > 1).then_some(name);
            }
        }
        None
    }

    fn lists(&mut self, display: &[u16], mode: Mode) -> bool {
        for number in 0.. {
            let mut listed = empty_mode();
            // SAFETY: the name ends in a NUL and the structure is the size it says.
            if unsafe { EnumDisplaySettingsW(display.as_ptr(), number, &mut listed) } == 0 {
                return false;
            }
            if is_mode(&listed, mode) {
                return true;
            }
        }
        false
    }

    fn is(&mut self, display: &[u16], mode: Mode) -> bool {
        let mut current = empty_mode();
        // SAFETY: as in lists.
        (unsafe { EnumDisplaySettingsW(display.as_ptr(), ENUM_CURRENT_SETTINGS, &mut current) } != 0)
            && is_mode(&current, mode)
    }

    /// QUNS_BUSY and QUNS_RUNNING_D3D_FULL_SCREEN are what Windows itself goes by to hold back
    /// notifications while an app is fullscreen, borderless or exclusive. Busy is also what Windows
    /// says while the app windows helper's overlay, a topmost window over the whole screen that never
    /// takes the foreground, is up. So busy counts only when the foreground window itself covers its
    /// monitor and has no title bar, as a game in borderless fullscreen does. One with a title bar is
    /// a window like any other that happens to be as large as the monitor, and a new size under it
    /// does it no harm. App windows sizes a window so when its host window is maximized on a monitor
    /// with no panel: held back for it, the screen never grew for a program started beside it, which
    /// then was never seen (measured). And with no window in front there is no such app: after a start
    /// there is none until the first program, which then came up with the screen changing under it and
    /// was black for a second (seen). There is also none while Windows asks something on its secure
    /// desktop, and then a game may well be behind it. One can also be missing for a moment while another takes its
    /// place, so it is looked for a few times.
    fn app_fullscreen(&mut self) -> bool {
        let mut state = 0;
        // SAFETY: the calls are given structures of the size they say, and a window that may be gone,
        // which they fail for.
        unsafe {
            if SHQueryUserNotificationState(&mut state) != 0 {
                return false;
            }
            if state == QUNS_RUNNING_D3D_FULL_SCREEN {
                return true;
            }
            if state != QUNS_BUSY {
                return false;
            }
            let Some(front) = front_window() else { return !super::super::has_users_desktop() };
            let mut window = RECT::default();
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetWindowRect(front, &mut window) == 0
                || GetMonitorInfoW(MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST), &mut info) == 0
            {
                return true;
            }
            let caption = i64::from(WS_CAPTION);
            if GetWindowLongPtrW(front, GWL_STYLE) as i64 & caption == caption {
                return false;
            }
            covers(&window, &info.rcMonitor)
        }
    }

    /// Saved as the display's mode. A fullscreen program that changed the mode puts back the saved one
    /// when it leaves, and an unsaved size left the guest at the machine's setting, not the window's.
    /// A start still ends at the machine's own setting, as apply-display.ps1 saves that in turn.
    fn set(&mut self, display: &[u16], mode: Mode) -> i32 {
        let mut wanted = empty_mode();
        // SAFETY: as in lists; the mode is the size it says.
        unsafe {
            EnumDisplaySettingsW(display.as_ptr(), ENUM_CURRENT_SETTINGS, &mut wanted);
            wanted.dmPelsWidth = mode.width as u32;
            wanted.dmPelsHeight = mode.height as u32;
            wanted.dmDisplayFrequency = mode.rate as u32;
            wanted.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
            ChangeDisplaySettingsExW(display.as_ptr(), &wanted, null_mut(), CDS_UPDATEREGISTRY, null())
        }
    }

    fn pause(&mut self) {
        sleep(PAUSE);
    }
}

pub fn empty_mode() -> DEVMODEW {
    DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() }
}

pub fn display_device() -> DISPLAY_DEVICEW {
    DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() }
}

fn is_mode(listed: &DEVMODEW, mode: Mode) -> bool {
    listed.dmPelsWidth as i32 == mode.width
        && listed.dmPelsHeight as i32 == mode.height
        && listed.dmDisplayFrequency as i32 == mode.rate
}

/// Whether the display with that name, which ends in a NUL, has the driver's monitor.
pub fn has_our_monitor(adapter: &[u16]) -> bool {
    for number in 0.. {
        let mut monitor = display_device();
        // SAFETY: the name ends in a NUL and the structure is the size it says.
        if unsafe { EnumDisplayDevicesW(adapter.as_ptr(), number, &mut monitor, 0) } == 0 {
            return false;
        }
        if starts_with_ignoring_case(&monitor.DeviceID, OUR_MONITOR) {
            return true;
        }
    }
    false
}

/// The text of a fixed field up to its NUL, with the NUL, to be given back to Windows.
pub fn with_end(field: &[u16]) -> Vec<u16> {
    let end = field.iter().position(|&unit| unit == 0).unwrap_or(field.len());
    field[..end].iter().copied().chain([0]).collect()
}

/// Whether a fixed field's text starts with the plain text, in either case.
pub fn starts_with_ignoring_case(field: &[u16], start: &str) -> bool {
    let text = &with_end(field)[..];
    text.len() > start.len()
        && text
            .iter()
            .zip(start.bytes())
            .all(|(&unit, byte)| u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(&byte)))
}

/// The window in front, if there is one within a few looks.
fn front_window() -> Option<HWND> {
    for look in 0..LOOKS {
        if look > 0 {
            sleep(PAUSE);
        }
        // SAFETY: no arguments, and the window is only passed on.
        let front = unsafe { GetForegroundWindow() };
        if !front.is_null() {
            return Some(front);
        }
    }
    None
}

/// Whether the window covers the monitor.
pub fn covers(window: &RECT, monitor: &RECT) -> bool {
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}
