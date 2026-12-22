//! The viewer's helpers on Windows: each in a module of its own, with what they share here.

use super::{Link, hex, key_from};
use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::time::Duration;
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop,
};

mod app_windows;
mod clipboard;
mod files;
mod idle_input;
pub(crate) mod window_size;

#[link(name = "advapi32")]
unsafe extern "system" {
    #[link_name = "SystemFunction036"]
    fn rtl_gen_random(buffer: *mut u8, length: u32) -> u8;
}

const DESKTOP_READOBJECTS: u32 = 1;
const UOI_NAME: i32 = 2;

/// Runs the helper by that name, as the session's helper started it; its exit code.
pub fn run(name: &str) -> i32 {
    match name {
        "clipboard" => clipboard::run(),
        "window-size" => window_size::run(),
        "files" => files::run(),
        "app-windows-serial" => app_windows::serial::run(),
        "app-windows" => app_windows::run(),
        "idle-input" => idle_input::run(),
        _ => 64,
    }
}

/// A new nonce: 16 random bytes in lowercase hex, or None when Windows gave none.
pub fn nonce() -> Option<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: the buffer holds as many bytes as asked for.
    (unsafe { rtl_gen_random(bytes.as_mut_ptr(), bytes.len() as u32) } != 0).then(|| hex(&bytes))
}

/// Whether the input is on the user's own desktop, and not on the secure one of a question by Windows
/// or of the lock screen.
fn has_users_desktop() -> bool {
    let mut name = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: the desktop is closed here; the name is read into a buffer of the size given.
    let is_read = unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return false;
        }
        let read = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut needed,
        );
        CloseDesktop(desktop);
        read != 0
    };
    let end = name.iter().position(|&unit| unit == 0).unwrap_or(name.len());
    !is_read || String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default")
}

/// The key the start wrote on the input, which a helper reads before anything else.
pub fn read_key() -> Option<String> {
    let mut input = Vec::new();
    let _ = std::io::stdin().take(4096).read_to_end(&mut input);
    key_from(&String::from_utf8_lossy(&input))
}

/// Listens on the address and serves each caller that shows it has the key, one at a time, with
/// `serve` given the link once both ends have shown it; within `within` for the whole connection.
/// Ends with 1 when the port is taken or the listener goes, as there is nothing to wait for then.
pub fn serve(address: SocketAddr, key: &str, within: Duration, mut serve: impl FnMut(&mut Link)) -> i32 {
    let Ok(listener) = TcpListener::bind(address) else { return 1 };
    loop {
        let Ok((stream, _)) = listener.accept() else { return 1 };
        let Some(nonce) = nonce() else { continue };
        let mut link = Link::new(stream, within);
        if link.confirm_caller(key, &nonce) {
            serve(&mut link);
        }
    }
}
