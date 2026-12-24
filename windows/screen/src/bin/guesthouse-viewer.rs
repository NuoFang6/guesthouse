//! A guest's screen in a window of its own, as the Guesthouse service starts it for one machine:
//! in the user's session, as the user with the VM group added and cut down to medium integrity
//! (lab, `layer4.md`, "The viewer's rights in the product"). It can't connect to the VM itself, so
//! the service connects the guest's sockets and hands them over on standard input
//! (`guesthouse_hcs::hvsock::handoff`), those not up yet as they answer. For a Linux guest it
//! registers as the VM's display process, which its token allows, so the guest's buffers arrive in
//! it. For a machine on Guesthouse's own VMM it's handed the VMM's pipes and the memory with its pictures,
//! or the pipes' names, and opens those itself. It logs to
//! `%LOCALAPPDATA%\Guesthouse\viewer-NAME.log`.

// No console: the guest's window is the only one.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use guesthouse_hcs::hvsock::handoff::{Handoff, OwnVmm};
    use guesthouse_screen_windows::handed::{self, Later};
    use guesthouse_screen_windows::{link::Link, mcp_pipe, preview, to_helper::ToHelper, vail, viewer};
    use std::io::Write;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    // The first hand-over comes before the viewer runs; more may follow as the guest's sockets
    // answer, until the service closes the input.
    let mut input = std::io::stdin();
    let mut handoff = match Handoff::read_record(&mut input) {
        Ok(Some(handoff)) => handoff,
        _ => return std::process::ExitCode::FAILURE,
    };
    let folder =
        std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let folder = folder.join("Guesthouse");
    let _ = std::fs::create_dir_all(&folder);
    let safe: String =
        handoff.name.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
    let snapshot_only = has_arg("--snapshot");
    // The own VMM takes everything itself, as a Linux guest does.
    let linux = has_arg("--linux") || handoff.own_vmm.is_some();
    let mcp_pipe = arg_value("--mcp-pipe");
    let card = arg_value("--card");
    let log_name = if mcp_pipe.is_some() {
        format!("viewer-{safe}-mcp.log")
    } else if snapshot_only {
        format!("viewer-{safe}-preview.log")
    } else {
        format!("viewer-{safe}.log")
    };
    let log_path = folder.join(log_name);
    let mut log = std::fs::File::create(&log_path).ok();
    let panic_path = log_path.clone();
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&panic_path) {
            let _ = writeln!(f, "panic: {info}");
        }
    }));
    let mut report = |line: &str| {
        if let Some(log) = &mut log {
            let _ = writeln!(log, "{line}");
        }
    };
    // SAFETY: sets this process's own DPI handling before any window is made.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // On the own VMM each has a place of its own, and a window that is minimized saves no preview.
    if snapshot_only && handoff.own_vmm.is_none() && preview::live_viewer_window_open(&handoff.name) {
        report("preview snapshot skipped: live viewer window is already open");
        return std::process::ExitCode::SUCCESS;
    }
    let to_helper = match &mut handoff.own_vmm {
        Some(OwnVmm::Open { helper, .. }) => helper.take(),
        _ => None,
    };
    // SAFETY: the service put these two into this process for nothing but this, and says so once.
    let to_helper = to_helper.and_then(|handles| unsafe { ToHelper::from_handles(handles) }.ok());
    let screen = if let Some(vmm) = handoff.own_vmm.take() {
        Link::open_vmm(vmm, snapshot_only).map(Some)
    } else {
        // A Linux guest's buffers arrive in the registered process; a Windows guest needs none.
        report(&format!(
            "register: {:?}",
            vail::register(handoff.vm).map_err(|status| format!("{status:#010x}"))
        ));
        handoff.screen.as_deref().map(handed::link).transpose()
    };
    let screen = match screen {
        Ok(screen) => screen,
        Err(error) => {
            report(&format!("ended: the screen: {error}"));
            return std::process::ExitCode::FAILURE;
        }
    };
    let helper = handoff.helper.as_deref().and_then(|shared| handed::link(shared).ok());
    let later = match Later::read(input) {
        Ok(later) => Some(later),
        Err(error) => {
            report(&format!("the service's later hand-overs: {error}"));
            None
        }
    };
    let connection = viewer::Connection { screen, helper, later, card };
    let ran = if let Some(pipe) = mcp_pipe {
        mcp_pipe::run(handoff.vm, connection, to_helper, &pipe, linux, &mut report)
    } else if snapshot_only {
        mcp_pipe::snapshot_once(handoff.vm, connection, &handoff.name, &folder, &mut report)
    } else {
        viewer::run(handoff.vm, connection, &handoff.name, 0, 0, false, &mut report)
    };
    match ran {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            report(&format!("ended: {error}"));
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn has_arg(flag: &str) -> bool {
    std::env::args().skip(1).any(|arg| arg == flag)
}

#[cfg(windows)]
fn arg_value(flag: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == flag {
            return args.next();
        }
    }
    None
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the viewer runs on a Windows host");
}
