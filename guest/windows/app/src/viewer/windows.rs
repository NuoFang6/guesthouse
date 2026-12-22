//! The viewer's helpers on Windows: each in a module of its own, with what they share here.

use super::{Link, hex, key_from};
use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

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
