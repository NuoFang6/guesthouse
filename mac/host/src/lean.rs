// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Lean Windows helpers wrapping `guesthouse-recipes-core::lean` and live application over the
//! virtio-serial guest channel.

use crate::guest_channel;
use crate::launch::WINDOWS;
use crate::store;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

pub use guesthouse_recipes_core::lean::{
    DATA_ON_DISC, Outcome, SCRIPT, guest_data, is_lean, names_taken_out, read_outcome, remake_imported,
    state_text, what_it_does, write_lean, write_outcome,
};

pub const LEAN_SCRIPT: &str = include_str!("../../../guest/windows/lean.ps1");
const LEAN_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeanStatus {
    pub lean: bool,
    pub outcome_text: Option<String>,
    pub what_it_does: String,
}

/// Returns the Lean Windows state and plain-text summary for machine `id`.
pub fn status(machines: &Path, id: &str) -> Result<LeanStatus, String> {
    let machine = store::find(machines, id)?;
    let folder = Path::new(&machine.folder);
    let lean = is_lean(folder);
    let outcome = read_outcome(folder);
    let outcome_text = state_text(&outcome);
    Ok(LeanStatus { lean, outcome_text, what_it_does: what_it_does() })
}

/// Runs `lean.ps1` with the shared `guest_data()` inside running Windows machine `id` via the
/// guest channel, saves `lean.json` + `lean-result.json`, and returns updated status.
pub fn apply_now(machines: &Path, id: &str) -> Result<LeanStatus, String> {
    let machine = store::find(machines, id)?;
    if machine.kind != WINDOWS {
        return Err("Lean Windows only applies to Windows machines.".to_owned());
    }
    let socket = guest_channel::socket_path(machines, id);
    let reply = guest_channel::call(
        &socket,
        &json!({
            "op": "apply_lean",
            "script": LEAN_SCRIPT,
            "data": guest_data(),
        }),
        LEAN_TIMEOUT,
    )?;

    let output = reply.get("output").and_then(Value::as_str).unwrap_or("");
    let folder = Path::new(&machine.folder);
    write_lean(folder, true).map_err(|e| e.to_string())?;

    let mut outcome = read_outcome(folder);
    for pkg in names_taken_out(output) {
        if !outcome.taken_out.contains(&pkg) {
            outcome.taken_out.push(pkg);
        }
    }
    write_outcome(folder, &outcome).map_err(|e| e.to_string())?;
    status(machines, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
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
            "gh-lean-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    #[test]
    fn apply_now_records_lean_choice_and_taken_out_packages_and_remake_imported_marks_flag() {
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

        let initial = status(&machines, "win").unwrap();
        assert!(!initial.lean);
        assert!(initial.what_it_does.contains("Lean Windows"));

        let listener = UnixListener::bind(run.join("agent.sock")).unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["op"], "apply_lean");
            assert!(req["script"].as_str().unwrap().contains("Remove-AppxProvisionedPackage"));
            assert!(req["data"].as_str().unwrap().contains("Microsoft.BingNews"));
            let mut writer = stream;
            writeln!(
                writer,
                r#"{{"ok":true,"output":"begin\ndeprovisioned Microsoft.BingNews\nremoved Clipchamp.Clipchamp\n"}}"#
            )
            .unwrap();
        });

        let applied = apply_now(&machines, "win").unwrap();
        server.join().unwrap();
        assert!(applied.lean);
        assert!(applied.outcome_text.as_deref().unwrap().contains("News"));

        write_lean(&machines.join("win"), true).unwrap();
        remake_imported(&machines.join("win")).unwrap();
        assert!(is_lean(&machines.join("win")));
    }
}
