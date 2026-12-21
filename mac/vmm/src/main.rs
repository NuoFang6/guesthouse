// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! `guesthouse-vmm` native Apple Silicon ARM64 VMM executable entry point.

use std::process::ExitCode;

#[cfg(target_os = "macos")]
fn install_abort_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        eprintln!("guesthouse-vmm: fatal panic on thread '{name}': {info}");
        std::process::abort();
    }));
}

#[cfg(target_os = "macos")]
fn exit_code_for_outcome(res: Result<guesthouse_vmm::ExitReason, String>) -> ExitCode {
    use guesthouse_vmm::ExitReason;
    match res {
        Ok(ExitReason::PowerOff | ExitReason::Reset | ExitReason::Quit) => ExitCode::SUCCESS,
        Ok(ExitReason::Fatal(msg)) => {
            eprintln!("guesthouse-vmm: fatal VM exit: {msg}");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("guesthouse-vmm: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    use guesthouse_vmm::{CLI_USAGE, CliParseOutcome, MachineConfig};

    install_abort_panic_hook();
    // SAFETY: `umask` is safe at single-threaded startup and restricts newly created
    // sockets, PID files, and logs to owner-only permissions (`0600`/`0700`).
    unsafe {
        libc::umask(0o077);
    }

    let outcome = match MachineConfig::parse_args(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("guesthouse-vmm: {err}");
            return ExitCode::FAILURE;
        }
    };

    match outcome {
        CliParseOutcome::Version => {
            println!("guesthouse-vmm {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliParseOutcome::Help => {
            println!("guesthouse-vmm {}\n\n{CLI_USAGE}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliParseOutcome::Run(cfg) => {
            #[cfg(target_arch = "aarch64")]
            {
                exit_code_for_outcome(guesthouse_vmm::Machine::run(*cfg))
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                let _ = (cfg, exit_code_for_outcome(Ok(guesthouse_vmm::ExitReason::Quit)));
                eprintln!("guesthouse-vmm: only supported on Apple Silicon macOS (aarch64)");
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    eprintln!("guesthouse-vmm: only supported on Apple Silicon macOS (aarch64)");
    ExitCode::FAILURE
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;

    use super::*;

    const PANIC_CHILD_ENV: &str = "GUESTHOUSE_VMM_TEST_PANIC_ABORT";

    #[test]
    fn t_panic_1_fatal_exit_reason_returns_nonzero_exit_code() {
        assert_eq!(exit_code_for_outcome(Ok(guesthouse_vmm::ExitReason::Quit)), ExitCode::SUCCESS);
        assert_eq!(exit_code_for_outcome(Ok(guesthouse_vmm::ExitReason::PowerOff)), ExitCode::SUCCESS);
        assert_eq!(exit_code_for_outcome(Ok(guesthouse_vmm::ExitReason::Reset)), ExitCode::SUCCESS);
        assert_eq!(
            exit_code_for_outcome(Ok(guesthouse_vmm::ExitReason::Fatal("vcpu panicked".into()))),
            ExitCode::FAILURE
        );
        assert_eq!(exit_code_for_outcome(Err("startup error".into())), ExitCode::FAILURE);
    }

    #[test]
    fn panic_hook_child_triggers_abort() {
        if std::env::var_os(PANIC_CHILD_ENV).is_none() {
            return;
        }
        install_abort_panic_hook();
        panic!("t-panic-1 intentional abort verification");
    }

    #[test]
    fn t_panic_1_panic_hook_aborts_process_with_sigabrt() {
        let exe = std::env::current_exe().expect("locate current test executable");
        let output = Command::new(exe)
            .args(["--exact", "tests::panic_hook_child_triggers_abort", "--nocapture"])
            .env(PANIC_CHILD_ENV, "1")
            .output()
            .expect("spawn panic hook child process");

        assert!(!output.status.success(), "child must terminate abnormally on panic");
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGABRT),
            "panic hook must abort process with SIGABRT, got status {:?}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("t-panic-1 intentional abort verification"),
            "expected panic message in stderr, got: {stderr}"
        );
    }
}
