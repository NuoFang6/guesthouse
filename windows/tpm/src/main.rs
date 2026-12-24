// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The TPM of one machine on a Windows host: TCG's reference TPM in a process of its own.
//!
//! A guest writes the commands that this reads, and what reads them is a lot of C. So the process is started in
//! a container that may open nothing and start nothing (`guesthouse_tpm::windows::start`). It gets four handles:
//! the requests come from its standard input, the answers go to its standard output, what the user should know
//! goes to its standard error, and the file with the TPM's state is open already. It ends when the requests do.
//!
//! The C code isn't in this repository. `README.md` says where it's from and how it gets in here.

#[cfg(all(windows, tpm_built))]
mod engine;
#[cfg(all(windows, tpm_built))]
mod run;
#[cfg(any(test, all(windows, tpm_built)))]
mod serve;

// They are for the TPM alone, and Cargo would say that nobody uses them.
#[cfg(all(windows, not(tpm_built)))]
use {guesthouse_jail as _, guesthouse_tpm as _};

use std::fmt::Display;
use std::io::Write;
use std::process::ExitCode;

/// Tells the user something. Nobody may be there to read it, as when the VMM was killed, and `eprintln!` would
/// panic then.
fn say(what: impl Display) {
    let _ = writeln!(std::io::stderr(), "guesthouse-tpm: {what}");
}

fn main() -> ExitCode {
    #[cfg(all(windows, tpm_built))]
    let ended = run::run();
    #[cfg(not(all(windows, tpm_built)))]
    let ended: Result<ExitCode, &str> =
        Err("this was built without the TPM itself. windows/tpm/README.md says how to build it");
    match ended {
        Ok(code) => code,
        Err(error) => {
            say(error);
            ExitCode::FAILURE
        }
    }
}
