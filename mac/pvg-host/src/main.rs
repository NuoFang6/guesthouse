// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! `guesthouse-pvg-host`, one process per VM on a macOS host that serves the guest's graphics
//! device: the library's notes say what it does. This is its command line, and nothing else:
//! `--keep` is the keeper a serving process starts for itself (the library's `keep`); otherwise
//! the guest is served, and a mistake or a failure is one `pvg-host: ` line and exit status 1.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    if !guesthouse_helper_mac::environment::support_allowed() {
        return guesthouse_daemon_shell::fail("pvg-host: ", "required support folder unavailable".to_owned());
    }
    if std::env::args().nth(1).as_deref() == Some("--keep") {
        let outcome = match std::env::args_os().nth(2) {
            Some(path) => guesthouse_pvg_host::keep(std::path::Path::new(&path)),
            None => Err("--keep wants the keeper's socket".to_owned()),
        };
        return match outcome {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(why) => guesthouse_daemon_shell::fail("pvg-host: keeper: ", why),
        };
    }
    let outcome = guesthouse_pvg_host::options(std::env::args().skip(1)).and_then(guesthouse_pvg_host::serve);
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => guesthouse_daemon_shell::fail("pvg-host: ", why),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("pvg-host: this is the graphics process of a macOS host, and runs on a Mac only");
    std::process::ExitCode::FAILURE
}
