//! Entry point for `guesthouse-screen`:
//! - `--probe-hdr` -> JSON HDR capability line
//! - `--probe-monitors` -> JSON monitor list line
//! - `--app NAME PROGRAM [--start-menu]` -> launch Windows app via Wayland opening dialog
//! - `--app-windows NAME` -> pure Wayland app-windows hub
//! - `<machine-id> [--fullscreen [--output NAME]]` -> main screen viewer (Wayland `OwnSurface` direct
//!   scanout or X11 `ash` Vulkan), filling a monitor when asked, or the open one asked to

use calloop::signals::{Signal, Signals};
use guesthouse_app_core::context::Context;
use guesthouse_app_core::log::{log_panics, write_log};
use guesthouse_app_core::machine::load as find_machine;
use guesthouse_app_core::screen::monitors::PROBE_MONITORS;
use guesthouse_app_core::screen::open_mark;
use guesthouse_app_core::screen::{PROBE_HDR, Showing, bus_name};
use guesthouse_app_core::settings::read_prefs;
use guesthouse_screen::{app_windows, bus, probe, screen_id, session, size, wayland, x11};
use std::env;
use std::process::ExitCode;
use std::sync::Arc;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();

    if args.first().map(String::as_str) == Some(PROBE_HDR) {
        probe::print_hdr();
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) == Some(PROBE_MONITORS) {
        probe::print_monitors();
        return ExitCode::SUCCESS;
    }
    if let Some(req) = app_windows::launch::request(&args) {
        return match req {
            Ok(req) => app_windows::launch::run(req),
            Err(usage) => {
                eprintln!("{usage}");
                ExitCode::FAILURE
            }
        };
    }
    if let Some(req) = app_windows::request(&args) {
        return match req {
            Ok(name) => app_windows::run(&name),
            Err(usage) => {
                eprintln!("{usage}");
                ExitCode::FAILURE
            }
        };
    }

    const USAGE: &str = "Usage: guesthouse-screen <machine-id> [--fullscreen [--output NAME]]";
    let Some(machine_id) = args.first().filter(|a| !a.starts_with("--")).cloned() else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let showing = match Showing::from_arguments(&args[1..]) {
        Ok(showing) => showing,
        Err(why) => {
            eprintln!("{why}\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };

    run_main_screen(&machine_id, showing)
}

fn run_main_screen(machine_id: &str, showing: Showing) -> ExitCode {
    // Mask termination signals BEFORE spawning any background worker threads (D-Bus, clipboard, files)
    // so every thread inherits the mask and calloop's signalfd catches SIGTERM/SIGINT cleanly.
    let signals = Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP]).ok();
    let context = match Context::from_process() {
        Ok(ctx) => Arc::new(ctx),
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    log_panics(&context);
    screen_id::write_entry(&context);

    let machine = match find_machine(&context, machine_id) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("{err}");
            let _ = write_log(&context, &format!("screen: {err}"));
            return ExitCode::FAILURE;
        }
    };

    // Single-instance D-Bus claim: if already open, hand over activation token and exit.
    let name = bus_name(&machine.id);
    let (activate_tx, activate_rx) = calloop::channel::channel::<bus::Activation>();
    let _bus_guard = match bus::claim(&name) {
        bus::Claim::Theirs(conn) => {
            let _ = bus::present_there(&conn, &name, &showing);
            return ExitCode::SUCCESS;
        }
        bus::Claim::Ours(conn) => bus::serve_activate(conn, activate_tx),
        bus::Claim::NoBus => None,
    };

    let open_mark = open_mark::take(&context, &machine.id).ok().flatten();
    let prefs = read_prefs(&context);
    let monitors = probe::probe_monitors_now();
    let (opened, size_note) = size::opening(&context, &machine.id, &prefs, &monitors);
    let _ = write_log(&context, &size_note);
    let button_layout = bus::portal_button_layout();
    let (clip_tx, clip_rx) = calloop::channel::channel::<String>();
    let (files_tx, files_rx) = calloop::channel::channel::<session::files_worker::FileEvent>();

    let machine_for_close = machine.clone();
    let mut sess = session::ScreenSession::new(
        context.clone(),
        machine,
        opened,
        open_mark,
        button_layout,
        clip_tx,
        files_tx,
    );
    sess.showing = showing;

    let prefer_x11 = env::var("GUESTHOUSE_BACKEND").ok().as_deref() == Some("x11")
        || env::var("GDK_BACKEND").ok().as_deref() == Some("x11")
        || env::var_os("WAYLAND_DISPLAY").is_none();

    let result = if !prefer_x11 {
        match wayland::WaylandScreen::run(sess, signals, activate_rx, clip_rx, files_rx) {
            Ok(()) => Ok(()),
            Err(err) => Err(err),
        }
    } else {
        x11::X11Screen::run(sess, signals, activate_rx, clip_rx, files_rx)
    };

    if let Err(err) = result {
        eprintln!("{err}");
        let _ = write_log(&context, &format!("screen: {err}"));
        return ExitCode::FAILURE;
    }
    guesthouse_app_core::pause::apply_on_close(&context, &machine_for_close);
    ExitCode::SUCCESS
}
