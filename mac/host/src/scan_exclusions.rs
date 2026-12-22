// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Microsoft Defender scan exclusions for Windows guests: validates folder paths using
//! `guesthouse-guest-names-core`, persists `scan-exclusions.json`, and updates live Defender
//! preferences over the guest channel when the machine is running.

use crate::guest_channel::{self, RPC_TIMEOUT};
use crate::launch::WINDOWS;
use crate::store;
use guesthouse_basics::json_file::write_json;
use guesthouse_guest_names_core::linux_host::scan_exclusions::{MOST, WHAT_IT_MEANS, list_problem};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub const EXCLUSIONS_FILE: &str = "scan-exclusions.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanExclusionsState {
    pub folders: Vec<String>,
    pub what_it_means: String,
    pub max_folders: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredExclusions {
    #[serde(default)]
    folders: Vec<String>,
}

fn read_stored(folder: &Path) -> Vec<String> {
    let text = fs::read_to_string(folder.join(EXCLUSIONS_FILE)).unwrap_or_default();
    serde_json::from_str::<StoredExclusions>(&text).map(|s| s.folders).unwrap_or_default()
}

/// Returns the saved Defender scan exclusions and explanation for machine `id`.
pub fn read(machines: &Path, id: &str) -> Result<ScanExclusionsState, String> {
    let machine = store::find(machines, id)?;
    let folders = read_stored(Path::new(&machine.folder));
    Ok(ScanExclusionsState { folders, what_it_means: WHAT_IT_MEANS.to_owned(), max_folders: MOST })
}

fn normalize_folders(raw: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut cleaned = Vec::new();
    for entry in raw {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            cleaned.push(trimmed.to_owned());
        }
    }
    cleaned
}

/// Validates `folders`, persists them to `scan-exclusions.json`, and pushes them to Defender if
/// Windows machine `id` is currently running with an active guest channel.
pub fn set(machines: &Path, id: &str, raw_folders: Vec<String>) -> Result<String, String> {
    let machine = store::find(machines, id)?;
    if machine.kind != WINDOWS {
        return Err("Defender scan exclusions only apply to Windows machines.".to_owned());
    }
    let folders = normalize_folders(raw_folders);
    if let Some(problem) = list_problem(&folders) {
        return Err(problem);
    }

    let file = Path::new(&machine.folder).join(EXCLUSIONS_FILE);
    write_json(&file, &StoredExclusions { folders: folders.clone() })
        .map_err(|e| format!("Cannot save {EXCLUSIONS_FILE}: {e}"))?;

    let socket = guest_channel::socket_path(machines, id);
    if !socket.exists() {
        return Ok("Saved scan exclusions. Start Windows and save again while running to update Defender."
            .to_owned());
    }

    guest_channel::call(&socket, &json!({ "op": "set_scan_exclusions", "folders": folders }), RPC_TIMEOUT)?;
    Ok("Updated Microsoft Defender scan exclusions inside Windows.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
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
            "gh-excl-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    #[test]
    fn validates_persists_and_pushes_exclusions_over_guest_channel() {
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

        assert!(set(&machines, "win", vec![r"C:\Windows".into()]).is_err());
        assert!(set(&machines, "win", vec![r"C:\Users\alex\Downloads".into()]).is_err());

        let offline = set(&machines, "win", vec![r" D:\Games ".into(), r"d:\games".into()]).unwrap();
        assert!(offline.contains("Saved"));
        assert_eq!(read(&machines, "win").unwrap().folders, vec![r"D:\Games"]);

        let listener = UnixListener::bind(run.join("agent.sock")).unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            let mut writer = stream;
            writeln!(writer, r#"{{"ok":true}}"#).unwrap();
            req
        });

        let live = set(&machines, "win", vec![r"D:\Games".into(), r"C:\BuildCache".into()]).unwrap();
        assert!(live.contains("Updated"));
        let req = server.join().unwrap();
        assert_eq!(req["op"], "set_scan_exclusions");
        assert_eq!(req["folders"], json!([r"D:\Games", r"C:\BuildCache"]));
    }
}
