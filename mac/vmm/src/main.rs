// SPDX-License-Identifier: GPL-2.0-or-later
//! `guesthouse-vmm` native Apple Silicon ARM64 VMM executable entry point.

use std::process::ExitCode;

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    use guesthouse_vmm::{CLI_USAGE, CliParseOutcome, ExitReason, MachineConfig};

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
                match guesthouse_vmm::Machine::run(*cfg) {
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
            #[cfg(not(target_arch = "aarch64"))]
            {
                let _ = (cfg, ExitReason::Quit);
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
