// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Post-install guest management over the virtio-serial guest channel: Remote Desktop / SSH
//! toggles (`remote-access.json`) and local account password/creation.

use crate::guest_channel::{self, RPC_TIMEOUT};
use crate::install::password;
use crate::install::plan::Guest;
use crate::launch::WINDOWS;
use crate::store;
use guesthouse_basics::json_file::write_json;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::Path;

pub const REMOTE_ACCESS_FILE: &str = "remote-access.json";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAccessState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_desktop: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<bool>,
}

/// Reads saved post-install or install-time remote access preferences beside `machine.json`.
pub fn read_remote_access(folder: &Path) -> RemoteAccessState {
    let text = fs::read_to_string(folder.join(REMOTE_ACCESS_FILE)).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// Atomically persists `remote-access.json` beside `machine.json`.
pub fn write_remote_access(folder: &Path, state: &RemoteAccessState) -> Result<(), String> {
    write_json(&folder.join(REMOTE_ACCESS_FILE), state)
        .map_err(|e| format!("Cannot save {REMOTE_ACCESS_FILE}: {e}"))
}

/// Updates Remote Desktop and/or SSH preferences for machine `id` and pushes live changes to the
/// guest agent when the machine is running with a Phase 4 guest channel.
pub fn set_remote_access(
    machines: &Path,
    id: &str,
    remote_desktop: Option<bool>,
    ssh: Option<bool>,
) -> Result<String, String> {
    let machine = store::find(machines, id)?;
    let is_windows = machine.kind == WINDOWS;
    if remote_desktop == Some(true) && !is_windows {
        return Err("Remote Desktop is only supported on Windows guests.".to_owned());
    }
    if remote_desktop.is_none() && ssh.is_none() {
        return Err("No remote access change was requested.".to_owned());
    }

    let folder = Path::new(&machine.folder);
    let mut state = read_remote_access(folder);
    if is_windows && let Some(rdp) = remote_desktop {
        state.remote_desktop = Some(rdp);
    }
    if let Some(s) = ssh {
        state.ssh = Some(s);
    }
    write_remote_access(folder, &state)?;

    let socket = guest_channel::socket_path(machines, id);
    if !socket.exists() {
        return Ok(
            "Saved remote access preference. Start the machine and apply while running to update the guest."
                .to_owned(),
        );
    }

    let mut payload = Map::new();
    payload.insert("op".into(), Value::String("set_remote_access".into()));
    if is_windows && let Some(rdp) = remote_desktop {
        payload.insert("remote_desktop".into(), Value::Bool(rdp));
    }
    if let Some(s) = ssh {
        payload.insert("ssh".into(), Value::Bool(s));
    }
    guest_channel::call(&socket, &Value::Object(payload), RPC_TIMEOUT)?;
    Ok("Updated remote access settings inside the running guest.".to_owned())
}

/// Validates credentials and changes an existing guest account password or creates a new local
/// administrator/sudo account inside the running guest. Passwords are never persisted.
pub fn update_account(
    machines: &Path,
    id: &str,
    action: &str,
    account: &str,
    password_text: &str,
) -> Result<String, String> {
    if action != "password" && action != "create" {
        return Err(format!("Unsupported account action: {action}"));
    }
    let machine = store::find(machines, id)?;
    let guest = Guest::from_name(&machine.kind).ok_or_else(|| {
        "Account management is only supported for managed Windows or Linux guests.".to_owned()
    })?;
    let trimmed = account.trim();
    password::check_account(guest, trimmed)?;
    password::check(password_text)?;

    let socket = guest_channel::socket_path(machines, id);
    guest_channel::call(
        &socket,
        &json!({
            "op": "set_account",
            "action": action,
            "account": trimmed,
            "password": password_text,
        }),
        RPC_TIMEOUT,
    )?;

    Ok(if action == "create" {
        format!("Created guest account '{trimmed}'.")
    } else {
        format!("Updated password for guest account '{trimmed}'.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gh-gmng-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    #[test]
    fn saves_remote_access_offline_and_pushes_remote_and_account_when_running() {
        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run = store::run_folder(&machines, "win");
        fs::create_dir_all(machines.join("win")).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            machines.join("win/machine.json"),
            r#"{"name":"Windows 11","kind":"windows","cores":4,"memory_mb":4096,"disk":"win.img"}"#,
        )
        .unwrap();

        let offline = set_remote_access(&machines, "win", Some(true), Some(false)).unwrap();
        assert!(offline.contains("Saved"));
        let loaded = store::find(&machines, "win").unwrap();
        assert_eq!(loaded.remote_desktop, Some(true));
        assert_eq!(loaded.ssh, Some(false));

        let listener = UnixListener::bind(run.join("agent.sock")).unwrap();
        let server = thread::spawn(move || {
            let mut seen = Vec::new();
            for stream in listener.incoming().flatten().take(2) {
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
                seen.push(serde_json::from_str::<Value>(&line).unwrap());
                let mut writer = stream;
                writeln!(writer, r#"{{"ok":true}}"#).unwrap();
            }
            seen
        });

        let live = set_remote_access(&machines, "win", Some(false), None).unwrap();
        assert!(live.contains("Updated"));
        assert!(update_account(&machines, "win", "create", "alex", "Pass!1234").is_ok());

        let requests = server.join().unwrap();
        assert_eq!(requests[0]["op"], "set_remote_access");
        assert_eq!(requests[0]["remote_desktop"], false);
        assert_eq!(requests[1]["op"], "set_account");
        assert_eq!(requests[1]["action"], "create");
        assert_eq!(requests[1]["account"], "alex");
        assert!(update_account(&machines, "win", "password", "alex", "bad:pass").is_err());
    }
}
