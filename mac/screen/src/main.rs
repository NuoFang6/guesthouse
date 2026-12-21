// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Standalone guest screen viewer binary entrypoint (`guesthouse-screen`).

#[cfg(target_os = "macos")]
mod chord;
#[cfg(target_os = "macos")]
mod cli;
#[cfg(target_os = "macos")]
mod cursor;
#[cfg(target_os = "macos")]
mod media;
#[cfg(target_os = "macos")]
mod pipeline;
#[cfg(target_os = "macos")]
mod resources;
#[cfg(target_os = "macos")]
mod sizing;
#[cfg(target_os = "macos")]
mod status;

#[cfg(target_os = "macos")]
mod agent_link;
#[cfg(target_os = "macos")]
mod ffi;
#[cfg(target_os = "macos")]
mod input_bridge;
#[cfg(target_os = "macos")]
mod pasteboard;
#[cfg(target_os = "macos")]
mod session;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("guesthouse-screen is only supported on macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    let args = match cli::parse_args(std::env::args()) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };

    let Some(machines_dir) = guesthouse_core::store::default_folder() else {
        eprintln!("guesthouse-screen: cannot locate Guesthouse Machines folder");
        std::process::exit(1);
    };
    let Ok(listing) = guesthouse_core::store::list(&machines_dir) else {
        eprintln!("guesthouse-screen: cannot list machines");
        std::process::exit(1);
    };
    let Some(machine) = listing.machines.into_iter().find(|m| m.id == args.machine || m.name == args.machine)
    else {
        eprintln!("guesthouse-screen: machine '{}' not found", args.machine);
        std::process::exit(1);
    };

    let pid_file = if args.print_stats || args.present_jsonl || args.quit_after_secs.is_some() {
        None
    } else {
        agent_link::claim_single_instance(&machine.id)
    };
    struct LaunchCtx {
        machine: guesthouse_core::store::Machine,
        pid_file: Option<std::path::PathBuf>,
        print_stats: bool,
        present_jsonl: bool,
    }
    let ctx = Box::into_raw(Box::new(LaunchCtx {
        machine,
        pid_file,
        print_stats: args.print_stats,
        present_jsonl: args.present_jsonl,
    }));

    unsafe extern "C" fn on_ready(raw: *mut libc::c_void) {
        let launch = unsafe { Box::from_raw(raw as *mut LaunchCtx) };
        let sess = session::ScreenSession::start(
            launch.machine,
            launch.pid_file,
            launch.print_stats,
            launch.present_jsonl,
        );
        std::mem::forget(sess);
    }

    let quit = args.quit_after_secs.unwrap_or(0.0);
    unsafe { ffi::gh_screen_app_run(quit, Some(on_ready), ctx.cast()) };
}
