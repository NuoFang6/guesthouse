// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Whether a machine starts when Guesthouse opens at login: the `start_with_pc` key of its
//! `machine.json`, off unless the person turned it on, as on the Linux host.

use crate::store::{self, MACHINE_FILE};
use serde_json::Value;
#[cfg(test)]
use std::fs;
use std::path::Path;

/// Turns starting the machine with this Mac on or off. Every other setting in the file stays.
pub fn set_start_with_pc(machines: &Path, id: &str, on: bool) -> Result<(), String> {
    let machine = store::find(machines, id)?;
    let path = Path::new(&machine.folder).join(MACHINE_FILE);
    let text = store::read_settings(&path).map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: Value =
        serde_json::from_str(&text).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;
    settings["start_with_pc"] = on.into();
    crate::create::write_settings(Path::new(&machine.folder), &settings)
        .map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::create::{self, NewMachine};
    use std::path::PathBuf;

    fn a_machine() -> (PathBuf, PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("gh-startup-{}-{number}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let machines = root.join("Machines");
        fs::create_dir_all(&machines).unwrap();
        let source = |file: &str| {
            let path = root.join(file);
            fs::write(&path, file).unwrap();
            path
        };
        let request = NewMachine {
            name: "m".into(),
            cores: 2,
            memory_mb: 4096,
            disk: source("disk"),
            firmware_code: source("code"),
            firmware_vars: source("vars"),
            disk_folder: None,
            host_memory_mb: 16384,
            host_cores: 8,
        };
        create::create(&machines, &request).unwrap();
        (root, machines)
    }

    #[test]
    fn start_with_pc_is_off_when_absent_and_reads_back_what_was_set() {
        let (root, machines) = a_machine();
        let file = store::default_folder_of(&machines, "m").join(MACHINE_FILE);
        let text = fs::read_to_string(&file).unwrap();
        assert!(!text.contains("\"start_with_pc\""), "a new machine's file has no key");
        assert!(!store::find(&machines, "m").unwrap().start_with_pc);
        set_start_with_pc(&machines, "m", true).unwrap();
        assert!(store::find(&machines, "m").unwrap().start_with_pc);
        let kept: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(kept["cores"], 2, "every other setting stays");
        set_start_with_pc(&machines, "m", false).unwrap();
        assert!(!store::find(&machines, "m").unwrap().start_with_pc);
        assert!(set_start_with_pc(&machines, "nobody", true).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
