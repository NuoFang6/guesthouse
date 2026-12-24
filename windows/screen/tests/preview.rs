//! The viewer's own program as the service starts it for the app's small picture of a machine, which has no
//! window.

#![cfg(windows)]

use guesthouse_hcs::hvsock::handoff::{Handoff, OwnVmm};
use guesthouse_screen_windows::preview::live_viewer_window_open;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, w};

unsafe extern "system" fn nothing(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Windows' own answer to what it handed this.
    unsafe { DefWindowProcW(window, message, w, l) }
}

/// Guesthouse's own VMM shows the picture to whoever opened its pipe last, so a preview must not even open it
/// while there is a window.
#[test]
fn a_preview_lets_a_window_that_is_open_alone() {
    let name = format!("guesthouse-test-preview-{}", std::process::id());
    let folder = std::env::temp_dir().join(&name);
    fs::create_dir_all(&folder).unwrap();
    // One as the viewer makes it, but never shown.
    let class = w!("GuesthouseGuestScreen");
    let description = WNDCLASSW { lpfnWndProc: Some(nothing), lpszClassName: class, ..Default::default() };
    let title = HSTRING::from(&name);
    // SAFETY: the class and the title live through the calls, and the window is this thread's.
    let window = unsafe {
        RegisterClassW(&description);
        let (ex, style) = (WINDOW_EX_STYLE(0), WS_OVERLAPPED);
        CreateWindowExW(ex, class, &title, style, 0, 0, 1, 1, None, None, None, None).unwrap()
    };
    assert!(live_viewer_window_open(&name));

    // Nobody serves these, so the viewer says so if it looks for them.
    let pipe = |what: &str| format!(r"\\.\pipe\{name}-{what}");
    let vmm = OwnVmm::Named { process: std::process::id(), frames: pipe("frames"), input: pipe("input") };
    let handoff = Handoff { vm: 0, name: name.clone(), screen: None, helper: None, own_vmm: Some(vmm) };
    let mut viewer = Command::new(env!("CARGO_BIN_EXE_guesthouse-viewer"))
        .arg("--snapshot")
        .env("LOCALAPPDATA", &folder)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    viewer.stdin.take().unwrap().write_all(&handoff.record()).unwrap();
    let started = Instant::now();
    let ended = loop {
        match viewer.try_wait().unwrap() {
            None if started.elapsed() < Duration::from_secs(60) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            ended => break ended,
        }
    };
    if ended.is_none() {
        viewer.kill().unwrap();
    }
    // SAFETY: this thread's own window.
    unsafe { DestroyWindow(window) }.unwrap();
    let said = fs::read_to_string(folder.join(format!(r"Guesthouse\viewer-{name}-preview.log")));
    let _ = fs::remove_dir_all(&folder);
    assert!(ended.is_some_and(|status| status.success()), "{ended:?}: {said:?}");
    assert!(said.as_ref().is_ok_and(|said| said.contains("already open")), "{said:?}");
}
