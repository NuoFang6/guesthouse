// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! macOS main entrypoint for `guesthouse-vm`.

use guesthouse_core::{cli, store};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

pub fn main() -> ExitCode {
    let machines = guesthouse_core::environment::development("GUESTHOUSE_MACHINES")
        .filter(|s| !s.is_empty() && !guesthouse_core::environment::isolated())
        .map(PathBuf::from)
        .or_else(store::default_folder);
    let Some(machines) = machines else {
        let _ = writeln!(io::stderr(), "No machines folder found (HOME is unset).");
        return ExitCode::FAILURE;
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdout = io::stdout().lock();
    match cli::run(&machines, &args, &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            let _ = writeln!(io::stderr(), "{problem}");
            ExitCode::FAILURE
        }
    }
}
