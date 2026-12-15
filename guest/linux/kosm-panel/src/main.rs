//! Kosmodrom's Guesthouse graphics panel. Linux manages driver routes and FEX settings, and
//! reports the status as text when no window can open. Windows opens the guest's display panel.

#![cfg_attr(all(unix, not(target_os = "linux")), allow(dead_code))]
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(unix)]
mod conf;
#[cfg(unix)]
mod fex;
#[cfg(target_os = "linux")]
mod field;
#[cfg(unix)]
mod guest;
#[cfg(any(unix, windows))]
mod monitor;
#[cfg(target_os = "linux")]
mod pages;
#[cfg(unix)]
mod root;
#[cfg(unix)]
mod steam;
#[cfg(any(windows, target_os = "linux"))]
mod tabs;
#[cfg(target_os = "linux")]
mod view;
#[cfg(any(windows, target_os = "linux"))]
mod window;
#[cfg(windows)]
mod windows;

use std::process::ExitCode;

/// `--page monitor` opens the window on its Monitor page: the app menu's second entry, say.
#[cfg(any(windows, target_os = "linux"))]
fn monitor_asked() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    args.windows(2).any(|pair| pair[0] == "--page" && pair[1].eq_ignore_ascii_case("monitor"))
}

/// The Monitor page starts a windowless publisher with `--in-game [CORNER]`.
#[cfg(any(windows, target_os = "linux"))]
fn overlay_asked() -> Option<monitor::hud::Corner> {
    monitor::hud::asked(&std::env::args().skip(1).collect::<Vec<_>>())
}

/// The overlay, until it is asked to go. One that runs already is left to itself.
#[cfg(any(windows, target_os = "linux"))]
fn overlay(corner: monitor::hud::Corner) -> Result<(), String> {
    let dir = monitor::hud::dir().ok_or("this account has no folder for the overlay's lock")?;
    if std::env::args().any(|arg| arg == "--toggle-overlay") && monitor::hud::runs(&dir) {
        return monitor::hud::ask_to_go(&dir).map_err(|e| e.to_string());
    }
    match monitor::hud::claim(&dir) {
        Some(claim) => monitor::overlay::run(corner, claim),
        None => Ok(()),
    }
}

#[cfg(not(windows))]
const PROGRAM: &str = "guesthouse-kosm-panel";

#[cfg(unix)]
fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    if let Some(corner) = overlay_asked() {
        let went = overlay(corner);
        return match went {
            Ok(()) => ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("{PROGRAM}: the overlay can't open here: {why}");
                ExitCode::FAILURE
            }
        };
    }
    let seen = guest::look();
    let why = match open(&seen) {
        Ok(()) => return ExitCode::SUCCESS,
        Err(why) => why,
    };
    // No window here: the status page as text.
    for fact in seen.status(seen.conf().default.route) {
        println!("{}", fact.line());
    }
    eprintln!("{PROGRAM}: the window can't open here: {why}");
    ExitCode::FAILURE
}

/// The window, until it closes. `Err` says why there is none.
#[cfg(target_os = "linux")]
fn open(seen: &guest::Seen) -> Result<(), String> {
    // Before anything of GPUI's: it panics where no window can open.
    guesthouse_ui::check_window().map_err(|why| why.to_string())?;
    window::run(seen.clone(), monitor_asked())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn open(_seen: &guest::Seen) -> Result<(), String> {
    Err("it is a Linux guest's".to_owned())
}

#[cfg(windows)]
fn main() -> ExitCode {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

    // GPUI reports window errors as a Result, but initial D3D11 device creation can panic
    // before open_window runs. A GUI-subsystem executable has no terminal to show either error.
    let run = || match overlay_asked() {
        Some(corner) => overlay(corner),
        None => window::run(monitor_asked()),
    };
    let message = match std::panic::catch_unwind(run) {
        Ok(Ok(())) => return ExitCode::SUCCESS,
        Ok(Err(why)) => format!("Could not open the Kosmodrom window.\n{why}"),
        Err(panic) => {
            let why = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("Unknown application error");
            format!("Kosmodrom could not continue.\n{why}")
        }
    };
    let message: Vec<u16> = message.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = crate::window::TITLE.encode_utf16().chain([0]).collect();
    // SAFETY: Both strings are null-terminated and live until the dialog returns.
    unsafe { MessageBoxW(std::ptr::null_mut(), message.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
    ExitCode::FAILURE
}

#[cfg(not(any(unix, windows)))]
fn main() -> ExitCode {
    eprintln!("{PROGRAM} is for a Linux guest");
    ExitCode::FAILURE
}
