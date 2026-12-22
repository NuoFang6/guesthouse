//! Wayland app windows viewer (`--app-windows NAME`) and launcher (`--app NAME PROGRAM`),
//! built on pure `calloop` + `wayland-client` + `OwnSurface` with zero GTK.

pub mod activation;
mod dispatch;
mod frames;
pub mod hub;
pub mod identity;
mod input;
pub mod launch;
pub mod opening;
pub mod opening_page;
pub mod plan;
pub mod published;
pub mod resting;
mod screen_sync;
pub mod super_tap;
pub mod view;

use guesthouse_app_core::context::Context;
use guesthouse_app_core::log::{log_panics, write_log};
use guesthouse_app_core::machine::load as find_machine;
use std::process::ExitCode;
use std::sync::Arc;

pub const ARGUMENT: &str = "--app-windows";

/// Parses `--app-windows NAME` from CLI arguments (without argv[0]).
pub fn request(arguments: &[String]) -> Option<Result<String, String>> {
    let (first, rest) = arguments.split_first()?;
    if first != ARGUMENT {
        return None;
    }
    match rest {
        [name] if !name.starts_with("--") => Some(Ok(name.clone())),
        _ => Some(Err("Usage: guesthouse-screen --app-windows NAME".to_owned())),
    }
}

pub fn run(machine_name: &str) -> ExitCode {
    let context = match Context::from_process() {
        Ok(ctx) => Arc::new(ctx),
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    log_panics(&context);
    let machine = match find_machine(&context, machine_name) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("{err}");
            let _ = write_log(&context, &format!("app windows: {err}"));
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = hub::AppWindowsHub::run(context.clone(), machine) {
        eprintln!("{err}");
        let _ = write_log(&context, &format!("app windows: {err}"));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
