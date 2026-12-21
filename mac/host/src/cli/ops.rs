// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Lifecycle, snapshot, cloning, guest-channel, and USB operations for `guesthouse-vm`.

use crate::agent::{Agent, Config, InstallConfig};
use crate::cli::Problem;
use crate::cli::args::UsbAction;
use crate::protocol::{MachineState, Response};
use crate::server::Connection;
use crate::snapshots::refuse_unless_stopped;
use crate::store::{self, Machine};
use crate::{
    auto_snapshot, carry, control, duplicate, idle, lean, process, scan_exclusions, snapshots, throwaway, usb,
};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const WAIT_POLL: Duration = Duration::from_millis(200);
const START_WAIT: Duration = Duration::from_secs(40);
const STOP_WAIT: Duration = Duration::from_secs(60);

fn fail(msg: impl Into<String>) -> Problem {
    Problem::Failed(msg.into())
}

fn agent_socket(machines: &Path) -> Option<PathBuf> {
    store::support_folder().map(|s| s.join("agent.sock")).filter(|p| {
        let _ = machines;
        p.exists()
    })
}

fn sibling_tool(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let sibling = exe.parent()?.join(name);
    sibling.is_file().then_some(sibling)
}

fn cli_agent_config(machines: &Path) -> Config {
    if let Some(mut cfg) = Config::from_env(false) {
        cfg.machines = machines.to_path_buf();
        if cfg.qemu.is_none() {
            cfg.qemu = sibling_tool("qemu-system-aarch64");
        }
        if cfg.pvg_host.is_none() {
            cfg.pvg_host = sibling_tool("guesthouse-pvg-host");
        }
        if cfg.share.is_none() {
            cfg.share = sibling_tool(guesthouse_share_core::SHARE_PROGRAM);
        }
        if cfg.vdec.is_none() {
            cfg.vdec = sibling_tool(crate::tools::Tool::Vdec.file_name());
        }
        if cfg.rmhost.is_none() {
            cfg.rmhost = sibling_tool("rmhost");
        }
        return cfg;
    }
    Config {
        machines: machines.to_path_buf(),
        qemu: sibling_tool("qemu-system-aarch64"),
        rmhost: sibling_tool("rmhost"),
        pvg_host: sibling_tool("guesthouse-pvg-host"),
        share: sibling_tool(guesthouse_share_core::SHARE_PROGRAM),
        vdec: sibling_tool(crate::tools::Tool::Vdec.file_name()),
        install: InstallConfig::default(),
        signed: false,
        shutdown_timeout: Duration::from_secs(60),
        second_press_after: Duration::from_secs(5),
        start_timeout: Duration::from_secs(30),
    }
}

fn send_via_connection(conn: &Connection, req: &Value, id: u64) -> Result<(), Problem> {
    conn.send(&req.to_string()).map_err(|e| fail(format!("Failed sending to agent: {e}")))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let line = conn.receive(WAIT_POLL).map_err(|e| fail(format!("Agent connection closed: {e}")))?;
        let Some(line) = line else { continue };
        if let Ok(resp) = serde_json::from_str::<Response>(&line)
            && resp.id == id
        {
            return if resp.ok {
                Ok(())
            } else {
                Err(fail(resp.error.unwrap_or_else(|| "Agent refused request.".to_owned())))
            };
        }
    }
    Err(fail("Timed out waiting for agent response."))
}

fn wait_for_connection_state(
    conn: &Connection,
    machine_id: &str,
    targets: &[&str],
    limit: Duration,
) -> Result<String, Problem> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        let Some(line) =
            conn.receive(WAIT_POLL).map_err(|e| fail(format!("Lost connection to agent: {e}")))?
        else {
            continue;
        };
        if let Ok(val) = serde_json::from_str::<Value>(&line)
            && val["event"] == "state"
            && val["machine"] == machine_id
        {
            let state = val["state"].as_str().unwrap_or("");
            if state == "failed" {
                let reason = val["reason"].as_str().unwrap_or("unknown reason");
                return Err(fail(format!("Machine failed: {reason}")));
            }
            if targets.contains(&state) {
                return Ok(state.to_owned());
            }
        }
    }
    Err(fail("Timed out waiting for machine state transition."))
}

/// Starts `machine` via the running agent socket or an in-process detached launcher.
pub fn start(machines: &Path, machine: &Machine, wait: bool, out: &mut dyn Write) -> Result<(), Problem> {
    let id = &machine.id;
    let is_default_store = store::default_folder().as_deref() == Some(machines);
    let req = json!({
        "v": 1,
        "id": 1,
        "op": "start",
        "machine": id,
        "qemu": sibling_tool("qemu-system-aarch64").and_then(|p| p.to_str().map(str::to_owned)),
        "pvg_host": sibling_tool("guesthouse-pvg-host").and_then(|p| p.to_str().map(str::to_owned)),
        "share_program": sibling_tool(guesthouse_share_core::SHARE_PROGRAM).and_then(|p| p.to_str().map(str::to_owned)),
    });

    if is_default_store
        && let Some(sock) = agent_socket(machines)
        && let Ok(conn) = Connection::open(&sock)
    {
        send_via_connection(&conn, &req, 1)?;
        if wait {
            wait_for_connection_state(&conn, id, &["running"], START_WAIT)?;
            writeln!(out, "{} is running.", machine.name)?;
        } else {
            writeln!(out, "Starting {}.", machine.name)?;
        }
        return Ok(());
    }

    let agent = Agent::new(cli_agent_config(machines));
    let (tx, rx) = mpsc::channel();
    let _sub = agent.subscribe(tx);
    let reply_line = agent.handle(&req.to_string());
    let resp: Response =
        serde_json::from_str(&reply_line).map_err(|e| fail(format!("Invalid agent reply: {e}")))?;
    if !resp.ok {
        return Err(fail(resp.error.unwrap_or_else(|| "Start failed.".to_owned())));
    }
    let deadline = Instant::now() + if wait { START_WAIT } else { Duration::from_secs(5) };
    let pid_file = store::run_folder(machines, id).join(crate::agent::PID_FILE);
    while Instant::now() < deadline {
        if !wait && process::read_file(&pid_file).is_some_and(|p| process::is_running(&p)) {
            writeln!(out, "Starting {} in background.", machine.name)?;
            return Ok(());
        }
        if let Ok(line) = rx.recv_timeout(WAIT_POLL)
            && let Ok(val) = serde_json::from_str::<Value>(&line)
            && val["event"] == "state"
            && val["machine"] == id.as_str()
        {
            let state = val["state"].as_str().unwrap_or("");
            if state == "failed" {
                let reason = val["reason"].as_str().unwrap_or("unknown reason");
                return Err(fail(format!("Could not start {}: {reason}", machine.name)));
            }
            if state == "running" {
                writeln!(out, "{} is running.", machine.name)?;
                return Ok(());
            }
        }
    }
    if wait {
        Err(fail(format!("Timed out waiting for {} to start.", machine.name)))
    } else {
        writeln!(out, "Starting {} in background.", machine.name)?;
        Ok(())
    }
}

/// Gracefully shuts down (`shutdown`) or cuts power (`force_off`) on `machine`.
pub fn stop(machines: &Path, machine: &Machine, force: bool, out: &mut dyn Write) -> Result<(), Problem> {
    let id = &machine.id;
    let is_default_store = store::default_folder().as_deref() == Some(machines);
    if is_default_store
        && let Some(sock) = agent_socket(machines)
        && let Ok(conn) = Connection::open(&sock)
    {
        let op = if force { "force_off" } else { "shutdown" };
        let req = json!({ "v": 1, "id": 1, "op": op, "machine": id });
        send_via_connection(&conn, &req, 1)?;
        wait_for_connection_state(&conn, id, &["off"], STOP_WAIT)?;
        writeln!(out, "{} stopped.", machine.name)?;
        return Ok(());
    }

    let run_dir = store::run_folder(machines, id);
    let pid_file = run_dir.join(crate::agent::PID_FILE);
    let Some(pid) = process::read_file(&pid_file).filter(process::is_running) else {
        return Err(fail(format!("{} is not running.", machine.name)));
    };
    let qmp = run_dir.join("qmp.sock");
    if force {
        let _ = control::talk(&qmp, Some("quit"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && process::is_running(&pid) {
            std::thread::sleep(WAIT_POLL);
        }
        if process::is_running(&pid) {
            process::terminate(&pid);
        }
    } else {
        control::talk(&qmp, Some("system_powerdown"))
            .map_err(|e| fail(format!("Cannot ask {} to shut down: {e}", machine.name)))?;
    }
    let deadline = Instant::now() + STOP_WAIT;
    while Instant::now() < deadline {
        if !process::is_running(&pid) {
            finish_stopped_cleanup(machines, id, &run_dir, &pid_file);
            writeln!(out, "{} stopped.", machine.name)?;
            return Ok(());
        }
        std::thread::sleep(WAIT_POLL);
    }
    Err(fail(format!("Timed out waiting for {} to stop.", machine.name)))
}

fn finish_stopped_cleanup(machines: &Path, id: &str, run_dir: &Path, pid_file: &Path) {
    let _ = fs::remove_file(pid_file);
    let host_pid_file = run_dir.join("host.pid");
    if process::read_file(&host_pid_file).is_none_or(|p| !process::is_running(&p)) {
        let _ = fs::remove_file(&host_pid_file);
    }
    throwaway::cleanup_after_stop(machines, id, run_dir, true);
}

/// Deletes a stopped machine folder (requires `--yes`).
pub fn remove(machines: &Path, machine: &Machine, yes: bool, out: &mut dyn Write) -> Result<(), Problem> {
    refuse_unless_stopped(machines, machine).map_err(fail)?;
    if !yes {
        return Err(Problem::Usage(format!(
            "Pass --yes to remove `{}` (id: {}) permanently.",
            machine.name, machine.id
        )));
    }
    let folder = Path::new(&machine.folder);
    fs::remove_dir_all(folder).map_err(|e| fail(format!("Cannot remove {}: {e}", folder.display())))?;
    let run = store::run_folder(machines, &machine.id);
    if run.exists() {
        let _ = fs::remove_dir_all(&run);
    }
    writeln!(out, "Removed {}.", machine.name)?;
    Ok(())
}

pub fn list_snapshots(machines: &Path, machine: &Machine, out: &mut dyn Write) -> Result<(), Problem> {
    let list = snapshots::list(machines, &machine.id).map_err(fail)?;
    if list.is_empty() {
        writeln!(out, "{} has no snapshots.", machine.name)?;
        return Ok(());
    }
    for snap in list {
        let size = snap
            .own_bytes
            .map(|b| format!("{:.1} GiB", b as f64 / (1024.0 * 1024.0 * 1024.0)))
            .unwrap_or_else(|| "unknown size".to_owned());
        let how = match snap.running {
            Some(running) if running.flushed => ", taken while running",
            Some(_) => ", taken while running, not flushed by the guest",
            None => "",
        };
        writeln!(out, "{:<6} {}  (taken {}, {size}{how})", snap.id, snap.name, snap.taken)?;
        for left in &snap.left_out {
            writeln!(out, "       not kept: {} ({})", left.path, left_out_words(left.why))?;
        }
    }
    Ok(())
}

fn left_out_words(why: snapshots::LeftOutWhy) -> &'static str {
    match why {
        snapshots::LeftOutWhy::OtherVolume => "on another volume",
        snapshots::LeftOutWhy::Shared => "another machine has it too",
    }
}

pub fn take_snapshot(
    machines: &Path,
    machine: &Machine,
    name: &str,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    let id = snapshots::take(machines, &machine.id, name, auto_snapshot::unix_now()).map_err(fail)?;
    writeln!(out, "Saved snapshot `{name}` (id: {id}) for {}.", machine.name)?;
    Ok(())
}

pub fn go_back(
    machines: &Path,
    machine: &Machine,
    snapshot: Option<&str>,
    yes: bool,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    if !yes {
        return Err(Problem::Usage("Pass --yes to confirm restoring this snapshot.".into()));
    }
    let all = snapshots::list(machines, &machine.id).map_err(fail)?;
    let target = match snapshot {
        Some(key) => resolve_snapshot(&all, key)?,
        None => auto_snapshot::latest(machines, &machine.id)
            .map_err(fail)?
            .ok_or_else(|| fail("No automatic snapshot found for this machine."))?,
    };
    snapshots::go_back(machines, &machine.id, target.id).map_err(fail)?;
    writeln!(out, "Restored {} to snapshot `{}` (id: {}).", machine.name, target.name, target.id)?;
    Ok(())
}

pub fn delete_snapshot(
    machines: &Path,
    machine: &Machine,
    key: &str,
    yes: bool,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    if !yes {
        return Err(Problem::Usage("Pass --yes to confirm deleting this snapshot.".into()));
    }
    let all = snapshots::list(machines, &machine.id).map_err(fail)?;
    let target = resolve_snapshot(&all, key)?;
    snapshots::delete(machines, &machine.id, target.id).map_err(fail)?;
    writeln!(out, "Deleted snapshot `{}` (id: {}) from {}.", target.name, target.id, machine.name)?;
    Ok(())
}

fn resolve_snapshot(all: &[snapshots::Shown], key: &str) -> Result<snapshots::Shown, Problem> {
    if let Ok(num) = key.parse::<u64>()
        && let Some(found) = all.iter().find(|s| s.id == num)
    {
        return Ok(found.clone());
    }
    all.iter()
        .find(|s| s.name.eq_ignore_ascii_case(key))
        .cloned()
        .ok_or_else(|| fail(format!("No snapshot matching `{key}`.")))
}

pub fn duplicate_machine(
    machines: &Path,
    machine: &Machine,
    name: Option<&str>,
    throwaway_copy: bool,
    delete_when_stopped: bool,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    let default_name = format!("{} Copy", machine.name);
    let copy_name = name.unwrap_or(&default_name);
    let new_id = duplicate::duplicate(machines, &machine.id, copy_name, throwaway_copy).map_err(fail)?;
    if delete_when_stopped {
        let marker = machines.join(&new_id).join(throwaway::DELETE_WHEN_STOPPED);
        fs::write(&marker, b"").map_err(|e| fail(format!("Cannot mark delete-when-stopped: {e}")))?;
    }
    writeln!(out, "Created copy `{copy_name}` (id: {new_id}).")?;
    Ok(())
}

pub fn export_machine(
    machines: &Path,
    machine: &Machine,
    file: &str,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    carry::export(machines, &machine.id, Path::new(file)).map_err(fail)?;
    writeln!(out, "Exported {} to {file}.", machine.name)?;
    Ok(())
}

pub fn import_machine(
    machines: &Path,
    file: &str,
    name: Option<&str>,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    let fw_dir = crate::environment::development("GUESTHOUSE_FIRMWARE_DIR").map(PathBuf::from);
    let id = carry::import(machines, Path::new(file), name, fw_dir.as_deref()).map_err(fail)?;
    writeln!(out, "Imported machine (id: {id}).")?;
    Ok(())
}

pub fn idle_check(
    machines: &Path,
    machine: &Machine,
    minutes: Option<u64>,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    let _ = minutes;
    let summary = idle::check_idle(machines, &machine.id, idle::DEFAULT_SAMPLE_WINDOW).map_err(fail)?;
    writeln!(out, "{}: {}", summary.state, summary.headline)?;
    for line in summary.lines {
        writeln!(out, "  {line}")?;
    }
    writeln!(out, "{}", summary.limits)?;
    Ok(())
}

pub fn lean_apply(machines: &Path, machine: &Machine, out: &mut dyn Write) -> Result<(), Problem> {
    let status = lean::apply_now(machines, &machine.id).map_err(fail)?;
    writeln!(
        out,
        "Lean Windows {}: {}",
        if status.lean { "enabled" } else { "off" },
        status.outcome_text.as_deref().unwrap_or(&status.what_it_does)
    )?;
    Ok(())
}

pub fn scan_all(machines: &Path, machine: &Machine, out: &mut dyn Write) -> Result<(), Problem> {
    let msg = scan_exclusions::set(machines, &machine.id, Vec::new()).map_err(fail)?;
    writeln!(out, "{msg}")?;
    Ok(())
}

pub fn usb_cmd(machines: &Path, action: &UsbAction, out: &mut dyn Write) -> Result<(), Problem> {
    match action {
        UsbAction::List { machine: None } => {
            let devs = usb::list_host_devices().map_err(fail)?;
            print_usb(&devs, out)?;
        }
        UsbAction::List { machine: Some(name) } => {
            let m = crate::cli::find_machine(machines, name)?;
            let devs = usb::list_for_machine(machines, &m.id).map_err(fail)?;
            print_usb(&devs, out)?;
        }
        UsbAction::Attach { machine, device_id } => {
            let m = crate::cli::find_machine(machines, machine)?;
            let devs = usb::list_for_machine(machines, &m.id).map_err(fail)?;
            let dev = devs
                .into_iter()
                .find(|d| d.id == *device_id)
                .ok_or_else(|| fail(format!("No host USB device with id `{device_id}`.")))?;
            usb::attach(machines, &m.id, dev.vendor_id, dev.product_id, &dev.id).map_err(fail)?;
            writeln!(out, "Attached {} ({}) to {}.", dev.name, dev.id, m.name)?;
        }
        UsbAction::Detach { machine, device_id } => {
            let m = crate::cli::find_machine(machines, machine)?;
            usb::detach(machines, &m.id, device_id).map_err(fail)?;
            writeln!(out, "Detached USB device {device_id} from {}.", m.name)?;
        }
    }
    Ok(())
}

fn print_usb(devs: &[usb::UsbDevice], out: &mut dyn Write) -> Result<(), Problem> {
    if devs.is_empty() {
        writeln!(out, "No host USB devices found.")?;
        return Ok(());
    }
    for d in devs {
        let attached = if d.attached { " [attached]" } else { "" };
        writeln!(out, "{:<26} {:04x}:{:04x}  {}{attached}", d.id, d.vendor_id, d.product_id, d.name)?;
    }
    Ok(())
}

pub(crate) fn status_state_label(machines: &Path, machine: &Machine) -> MachineState {
    let pid_file = store::run_folder(machines, &machine.id).join(crate::agent::PID_FILE);
    let running = process::read_file(&pid_file).is_some_and(|p| process::is_running(&p));
    let state = if running {
        let socket = store::run_folder(machines, &machine.id).join("qmp.sock");
        match control::call(&socket, "query-status", None).ok().and_then(|v| v["running"].as_bool()) {
            Some(true) => "running",
            Some(false) => "paused",
            None => "unresponsive",
        }
    } else {
        "off"
    };
    MachineState { machine: machine.id.clone(), state: state.to_owned(), ..MachineState::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_stopped_cleanup_removes_pids_and_delete_when_stopped_throwaway_machine() {
        let root = std::env::temp_dir().join(format!("gh-ops-stop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let machines = root.join("Machines");
        let machine_dir = machines.join("throwaway-vm");
        let run_dir = store::run_folder(&machines, "throwaway-vm");
        fs::create_dir_all(&machine_dir).unwrap();
        fs::create_dir_all(run_dir.join(throwaway::RUN_COPY_DIR)).unwrap();
        fs::write(machine_dir.join(throwaway::DELETE_WHEN_STOPPED), "").unwrap();
        let pid_file = run_dir.join(crate::agent::PID_FILE);
        let host_pid_file = run_dir.join("host.pid");
        fs::write(&pid_file, "999999\n").unwrap();
        fs::write(&host_pid_file, "999999\n").unwrap();

        finish_stopped_cleanup(&machines, "throwaway-vm", &run_dir, &pid_file);

        assert!(!machine_dir.exists(), "delete-when-stopped folder should be removed");
        assert!(!run_dir.exists(), "run folder for deleted throwaway copy should be removed");
        let _ = fs::remove_dir_all(&root);
    }
}
