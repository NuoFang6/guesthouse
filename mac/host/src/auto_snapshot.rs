// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Automatic pre-change snapshots and *Go Back* restore-point discovery.
//!
//! When opted into per machine (`auto_snapshot: true`), Guesthouse takes one automatic APFS
//! snapshot before a risky change (pending driver update, changed VM settings, or growing a disk),
//! replacing any earlier automatic snapshot while leaving user snapshots untouched. A snapshot
//! failure never blocks starting or resizing the machine.

use crate::snapshots::{self, Shown};
use crate::store;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Name prefix distinguishing automatic snapshots from user-created ones.
pub const PREFIX: &str = "Automatic: before ";

/// Stored inside the machine folder so the next start knows whether settings changed since the last
/// successful launch.
pub const LAST_CONFIG_FILE: &str = "last-started-config.sha256";

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Enables or disables automatic pre-change snapshots for machine `id`.
pub fn set_enabled(machines: &Path, id: &str, on: bool) -> Result<(), String> {
    store::update_settings_json(machines, id, |settings| {
        settings["auto_snapshot"] = on.into();
        Ok(())
    })
}

/// Returns the most recent automatic snapshot of `id`, if one exists.
pub fn latest(machines: &Path, id: &str) -> Result<Option<Shown>, String> {
    let all = snapshots::list(machines, id)?;
    Ok(all.into_iter().filter(|s| s.name.starts_with(PREFIX)).max_by_key(|s| (s.taken, s.id)))
}

/// Takes an automatic snapshot labeled `Automatic: before <reason>` if `id` has `auto_snapshot`
/// enabled and is not a throwaway machine, replacing any older automatic snapshot. Returns the new
/// snapshot id on success, or `None` without failing the caller.
pub fn before_change(machines: &Path, id: &str, reason: &str, now: u64) -> Option<u64> {
    let machine = store::find(machines, id).ok()?;
    if !machine.auto_snapshot || machine.throwaway {
        return None;
    }
    if let Ok(existing) = snapshots::list(machines, id) {
        for snap in existing.into_iter().filter(|s| s.name.starts_with(PREFIX)) {
            if let Err(err) = snapshots::delete(machines, id, snap.id) {
                eprintln!("guesthouse: {id}: could not prune old auto snapshot {}: {err}", snap.id);
            }
        }
    }
    let name = format!("{PREFIX}{reason}");
    match snapshots::take(machines, id, &name, now) {
        Ok(snap_id) => Some(snap_id),
        Err(err) => {
            eprintln!("guesthouse: {id}: auto snapshot ({name}) skipped: {err}");
            None
        }
    }
}

/// Stable hash of the machine hardware/config properties that affect a guest boot.
pub fn config_fingerprint(machine: &store::Machine) -> String {
    let summary = serde_json::json!({
        "cores": machine.cores,
        "memory_mb": machine.memory_mb,
        "extra_disks": machine.extra_disks,
        "network": machine.network,
    });
    let mut hasher = Sha256::new();
    hasher.update(summary.to_string().as_bytes());
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Takes a pre-start automatic snapshot when a driver update stick is attached or when the machine's
/// hardware configuration changed since the last started run.
pub fn before_start(machines: &Path, machine: &store::Machine, now: u64) {
    if !machine.auto_snapshot || machine.throwaway {
        return;
    }
    if machine.launch.as_ref().is_some_and(|l| l.stick.is_some()) {
        before_change(machines, &machine.id, "driver update", now);
        return;
    }
    let fingerprint_path = Path::new(&machine.folder).join(LAST_CONFIG_FILE);
    if let Ok(previous) = fs::read_to_string(&fingerprint_path)
        && previous.trim() != config_fingerprint(machine)
    {
        before_change(machines, &machine.id, "settings change", now);
    }
}

/// Records the machine's current configuration fingerprint after QEMU launches cleanly.
pub fn remember_started(machine: &store::Machine) {
    let path = Path::new(&machine.folder).join(LAST_CONFIG_FILE);
    let _ = fs::write(path, format!("{}\n", config_fingerprint(machine)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("gh-autosnap-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    fn make_machine(machines: &Path, id: &str, throwaway: bool) {
        let dir = machines.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("disk.img"), b"disk data").unwrap();
        fs::write(dir.join("code.fd"), b"code").unwrap();
        fs::write(dir.join("vars.fd"), b"vars").unwrap();
        fs::write(
            dir.join(store::MACHINE_FILE),
            serde_json::json!({
                "name": id,
                "kind": "windows",
                "cores": 4,
                "memory_mb": 6144,
                "disk": "disk.img",
                "firmware_code": "code.fd",
                "firmware_vars": "vars.fd",
                "throwaway": throwaway
            })
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn auto_snapshot_is_off_by_default_and_replaces_only_automatic_ones() {
        let root = scratch();
        let machines = root.0.join("Machines");
        make_machine(&machines, "win", false);

        assert!(!store::find(&machines, "win").unwrap().auto_snapshot);
        assert!(before_change(&machines, "win", "settings change", 100).is_none());

        snapshots::take(&machines, "win", "Manual backup", 90).unwrap();
        set_enabled(&machines, "win", true).unwrap();

        let first = before_change(&machines, "win", "settings change", 100).unwrap();
        let second = before_change(&machines, "win", "growing disk", 200).unwrap();
        assert_ne!(first, second);

        let all = snapshots::list(&machines, "win").unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|s| s.name == "Manual backup"));
        let auto = latest(&machines, "win").unwrap().unwrap();
        assert_eq!(auto.id, second);
        assert_eq!(auto.name, "Automatic: before growing disk");
    }

    #[test]
    fn throwaway_machines_skip_auto_snapshots_and_start_detects_config_changes() {
        let root = scratch();
        let machines = root.0.join("Machines");
        make_machine(&machines, "temp", true);
        set_enabled(&machines, "temp", true).unwrap();
        assert!(before_change(&machines, "temp", "settings change", 100).is_none());

        make_machine(&machines, "prod", false);
        set_enabled(&machines, "prod", true).unwrap();
        let m1 = store::find(&machines, "prod").unwrap();
        before_start(&machines, &m1, 100);
        assert!(latest(&machines, "prod").unwrap().is_none(), "no baseline yet");
        remember_started(&m1);

        crate::create::set_hardware(&machines, "prod", 6, 8192, 16, 32768).unwrap();
        let m2 = store::find(&machines, "prod").unwrap();
        before_start(&machines, &m2, 200);
        assert_eq!(latest(&machines, "prod").unwrap().unwrap().name, "Automatic: before settings change");
    }
}
