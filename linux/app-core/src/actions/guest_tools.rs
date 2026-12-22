//! Uploads and tracks Guesthouse's Windows guest tools via `guest-tools.ps1`.
//!
//! Each VM start pushes `guesthouse-guest.exe` and its companion scripts, plus
//! `guesthouse-guest-app.exe` when its SHA-256 differs from the guest's copy.
//! When the guest reports a handover or agent restart, we wait until the new
//! process responds before proceeding.

use super::Task;
use super::desktop::in_data;
use super::guest_upload::{put_big_file, quoted};
use crate::agent::guest_script;
use crate::failure::Result;
use crate::log::write_log;
use crate::text::base64_encode;
use crate::updates::VERSION;
use sha2::{Digest, Sha256};
use std::fs;
use std::time::Duration;

const INSTALL_SCRIPT: &str = "guest-tools.ps1";
const WINDOW_APP_BIN: &str = "guesthouse-guest-app.exe";
const WINDOW_APP_STAGED: &str = "guesthouse-guest-app.exe.sent";
const SETMODE_SCRIPT: &str = "setmode.ps1";
const TAKE_OVER_SCRIPT: &str = "take-over-display.ps1";
const HANDOVER_TASK_NAME: &str = "guesthouse-handover";

const INSTALL_TIMEOUT_SECS: u64 = 120;
const PROBE_TIMEOUT_SECS: u64 = 5;
const AGENT_RESTART_TIMEOUT: Duration = Duration::from_secs(150);
const HANDOVER_TIMEOUT: Duration = Duration::from_secs(243);
const POLL_STEP: Duration = Duration::from_secs(1);
const MAX_HANDOVERS: usize = 2;
const MAX_LOG_CHARS: usize = 400;

const REPLY_HANDING_OVER: &str = "handing over";
const REPLY_HANDOVER_RUNNING: &str = "handover running";
const REPLY_AGENT_UPDATED: &str = "agent updated";
const REPLY_NEWER_PREFIX: &str = "tools newer ";
const REPLY_UP_TO_DATE: [&str; 3] = ["tools installed", "tools current", REPLY_AGENT_UPDATED];
const LOG_BEGUN_SUFFIX: &str = " handing over";
const LOG_DONE_SUFFIX: &str = " handed over";
const PID_MARKER: &str = "(agent ";

/// Guesthouse's own program in the guest: the agent, its service and the helper in each session.
pub(super) const PROGRAM: &str = "guesthouse-guest.exe";

/// Files uploaded into `C:\Program Files\Guesthouse` on every sync.
pub(super) const FILES: [&str; 6] =
    [PROGRAM, "session.ps1", "helper-link.ps1", "console.ps1", "handover.ps1", "uninstall.ps1"];

/// Bundled Guesthouse Tools installer copied to the Windows install disc.
pub(super) const TOOLS_SETUP: &str = "guesthouse-tools-setup.exe";

/// Warning shown when a VM's guest tools could not be refreshed.
pub(super) const NOT_UPDATED: &str = "Guesthouse's tools in Windows could not be brought up to date, so sharing the clipboard and files, app windows, the window's size and setting up the display may not work. The log says why, and the next start tries again.";

/// Message shown when the guest carries a newer Guesthouse Tools version than this host.
pub fn newer_tools_note(has: &str) -> String {
    format!(
        "Windows has Guesthouse Tools {has}, which is newer than this Guesthouse ({VERSION}), so they were left as they are. Update Guesthouse on this computer to {has} or later."
    )
}

fn log_line(task: &Task, msg: &str) {
    let compact: String =
        msg.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_LOG_CHARS).collect();
    let _ = write_log(task.context, &format!("{}: guest tools: {compact}", task.machine.id));
}

fn extract_newer_version(reply: &str) -> Option<String> {
    let tail = reply.strip_prefix(REPLY_NEWER_PREFIX)?;
    Some(tail.split(PID_MARKER).next().unwrap_or_default().trim().to_owned())
}

fn extract_agent_pid(reply: &str) -> Option<u32> {
    let idx = reply.rfind(PID_MARKER)?;
    let tail = &reply[idx + PID_MARKER.len()..];
    tail.split(')').next()?.trim().parse().ok()
}

/// Synchronizes guest tools inside a running Windows VM. Returns `true` if tools match this host.
pub(super) fn keep_guest_tools(task: &mut Task) -> bool {
    let Some(mut reply) = dispatch(task) else {
        return false;
    };
    let mut attempts = 0usize;
    while reply.starts_with(REPLY_HANDING_OVER) || reply.starts_with(REPLY_HANDOVER_RUNNING) {
        attempts += 1;
        if !await_handover(task) || attempts > MAX_HANDOVERS {
            task.tools_behind = true;
            return false;
        }
        let Some(next) = dispatch(task) else {
            task.tools_behind = true;
            return false;
        };
        reply = next;
    }
    if let Some(version) = extract_newer_version(&reply) {
        log_line(task, &format!("guest has newer tools ({version} > {VERSION}); leaving untouched"));
        task.tools_newer = Some(version);
        return false;
    }
    let ok = finish_update(task, &reply);
    task.tools_behind = !ok;
    ok
}

fn dispatch(task: &Task) -> Option<String> {
    match upload_and_run(task) {
        Ok(out) => {
            log_line(task, &out);
            Some(out.trim().to_owned())
        }
        Err(err) => {
            log_line(task, &err.0);
            None
        }
    }
}

fn finish_update(task: &Task, reply: &str) -> bool {
    if reply.starts_with(REPLY_AGENT_UPDATED)
        && let Some(prev_pid) = extract_agent_pid(reply)
        && !await_new_agent_pid(task, prev_pid)
    {
        log_line(task, &format!("new agent did not respond within {} s", AGENT_RESTART_TIMEOUT.as_secs()));
        return false;
    }
    REPLY_UP_TO_DATE.iter().any(|prefix| reply.starts_with(prefix))
}

fn await_handover(task: &Task) -> bool {
    let deadline = task.now() + HANDOVER_TIMEOUT;
    let probe = format!(
        "if (Get-ScheduledTask -TaskName {HANDOVER_TASK_NAME} -ea 0) {{ '{REPLY_HANDOVER_RUNNING}' }} else {{ Get-Content -LiteralPath '{}' -Tail 1 -ea 0 }}",
        in_data("handover.log")
    );
    while task.now() < deadline {
        let line = task.ask_guest(&probe, PROBE_TIMEOUT_SECS);
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed != REPLY_HANDOVER_RUNNING {
            if trimmed.ends_with(LOG_BEGUN_SUFFIX) {
                log_line(task, "handover exited before reporting completion");
                return false;
            }
            log_line(task, &format!("handover: {trimmed}"));
            return trimmed.ends_with(LOG_DONE_SUFFIX);
        }
        task.sleep(POLL_STEP);
    }
    log_line(task, &format!("handover timed out after {} s", HANDOVER_TIMEOUT.as_secs()));
    false
}

fn await_new_agent_pid(task: &Task, prev_pid: u32) -> bool {
    let deadline = task.now() + AGENT_RESTART_TIMEOUT;
    while task.now() < deadline {
        if task.ask_guest("$PID", PROBE_TIMEOUT_SECS).trim().parse::<u32>().is_ok_and(|p| p != prev_pid) {
            return true;
        }
        task.sleep(POLL_STEP);
    }
    false
}

fn remote_matches_sha256(task: &Task, name: &str, bytes: &[u8]) -> bool {
    let digest = Sha256::digest(bytes);
    let expected: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let script = format!(
        "(Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $env:ProgramFiles 'Guesthouse\\{name}') -ea 0).Hash"
    );
    task.ask_guest(&script, PROBE_TIMEOUT_SECS).trim().eq_ignore_ascii_case(&expected)
}

fn upload_and_run(task: &Task) -> Result<String> {
    let src_dir = task.context.paths.guest_files();
    let mut script = String::from("$files = @{\n");
    for name in FILES {
        let payload = base64_encode(&fs::read(src_dir.join(name))?);
        script.push_str(&format!("    '{name}' = [Convert]::FromBase64String('{payload}')\n"));
    }

    let app_path = src_dir.join(WINDOW_APP_BIN);
    let remote_staged = in_data(WINDOW_APP_STAGED);
    let mut cleanup_staged = false;
    if let Ok(bytes) = fs::read(&app_path)
        && !remote_matches_sha256(task, WINDOW_APP_BIN, &bytes)
    {
        cleanup_staged = put_big_file(task, &app_path, &remote_staged)?;
        if cleanup_staged {
            script.push_str(&format!(
                "    '{WINDOW_APP_BIN}' = [IO.File]::ReadAllBytes({})\n",
                quoted(&remote_staged)
            ));
        } else {
            log_line(task, "window app upload failed; guest keeps existing copy");
        }
    }
    script.push_str("}\n");
    if cleanup_staged {
        script.push_str(&format!(
            "Remove-Item -LiteralPath {} -Force -ErrorAction SilentlyContinue\n",
            quoted(&remote_staged)
        ));
    }

    script.push_str("$refresh = @{\n");
    let refresh_items = [
        (SETMODE_SCRIPT.to_owned(), src_dir.join(SETMODE_SCRIPT)),
        (format!("idd\\{TAKE_OVER_SCRIPT}"), task.context.paths.display_driver().join(TAKE_OVER_SCRIPT)),
    ];
    for (remote_name, local_path) in refresh_items {
        if let Ok(bytes) = fs::read(local_path) {
            script.push_str(&format!(
                "    '{remote_name}' = [Convert]::FromBase64String('{}')\n",
                base64_encode(&bytes)
            ));
        }
    }
    script.push_str(&format!("}}\n$version = '{VERSION}'\n{}", guest_script(task.context, INSTALL_SCRIPT)?));
    Ok(task.ask_guest(&script, INSTALL_TIMEOUT_SECS))
}

#[cfg(test)]
#[path = "guest_tools_tests.rs"]
mod tests;
