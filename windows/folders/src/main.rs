// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Serves the folders that a user shares with one machine on Guesthouse's own VMM, as that user. The service starts
//! it, with the folders open and the pipes to the VMM (`guesthouse_folders::windows::start`). It ends when the VMM
//! does.

use std::fmt::Display;
use std::io::Write;
use std::process::ExitCode;

/// Tells the user something. Nobody may be there to read it, and `eprintln!` would panic then.
fn say(what: impl Display) {
    let _ = writeln!(std::io::stderr(), "guesthouse-folders: {what}");
}

fn main() -> ExitCode {
    #[cfg(windows)]
    let ended = {
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        // SAFETY: whoever starts this gives it these handles for this, and they're taken once.
        unsafe { guesthouse_folders::windows::start::run(&arguments) }
    };
    #[cfg(not(windows))]
    let ended: Result<(), &str> = Err("this is for a Windows host");
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            say(error);
            ExitCode::FAILURE
        }
    }
}
