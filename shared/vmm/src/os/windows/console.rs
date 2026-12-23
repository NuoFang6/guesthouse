// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the user does to the console this program runs in, which is Windows' way to say what `SIGINT`,
//! `SIGHUP` and `SIGTERM` say.

use std::io;
use std::sync::OnceLock;
use std::thread;

use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_SHUTDOWN_EVENT, SetConsoleCtrlHandler,
};
use windows_sys::core::BOOL;

type Ask = Box<dyn Fn() + Send + Sync>;

static ASK_TO_END: OnceLock<Ask> = OnceLock::new();

/// Windows calls this on a thread of its own.
unsafe extern "system" fn handle(event: u32) -> BOOL {
    let Some(ask) = ASK_TO_END.get() else { return 0 };
    match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => {
            ask();
            1
        }
        CTRL_CLOSE_EVENT | CTRL_SHUTDOWN_EVENT => {
            ask();
            // Windows ends the process as soon as this returns, and in any case after its own time, which is
            // five seconds unless the user has set another. Until then `main` has to be through.
            loop {
                thread::park();
            }
        }
        // Somebody signs out, which Windows says to services only, and those go on.
        _ => 0,
    }
}

/// Call `ask` whenever the user presses Ctrl-C or Ctrl-Break or closes the console, or Windows shuts down. The
/// last it says to services only: a user's program without a window is ended without a word then.
/// `ask` has to see to it that the process ends, and must not wait for that. From here on nothing but the end
/// of the process undoes this, so a second Ctrl-C can't cut off what the first one began.
///
/// For one caller in a process.
pub fn on_console_end(ask: impl Fn() + Send + Sync + 'static) -> io::Result<()> {
    if ASK_TO_END.set(Box::new(ask)).is_err() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the console is watched already"));
    }
    // SAFETY: the function is there for as long as the process.
    if unsafe { SetConsoleCtrlHandler(Some(handle), 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
