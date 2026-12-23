//! Whether a program serves a named pipe yet, asked without opening it: that would take the place of the
//! client it waits for.

use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

/// Whether the pipe with this full name is there and has a place for a client.
pub fn has_place(name: &str) -> bool {
    /// Zero would be the time that the pipe's server chose.
    const A_MOMENT: u32 = 1;
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: the name ends in a zero, and lives through the call.
    unsafe { WaitNamedPipeW(name.as_ptr(), A_MOMENT) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serial::tests::{pipe_name, serve};
    use crate::serial::{SerialPort, Server};
    use std::sync::mpsc::channel;

    #[test]
    fn a_pipe_has_a_place_until_a_client_takes_it_and_asking_does_not() {
        let name = pipe_name();
        assert!(!has_place(&name));
        let (done, wait) = channel::<()>();
        let server = serve(&name, move |_| wait.recv());
        assert!(has_place(&name) && has_place(&name));
        let client = SerialPort::open(&name, &[Server::Process(std::process::id())]);
        assert!(client.is_ok() && !has_place(&name));
        drop(done);
        let _ = server.join().unwrap();
    }
}
