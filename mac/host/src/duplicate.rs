// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Duplicating a stopped machine using APFS copy-on-write clones.
//!
//! Disk images and firmware files are cloned (`clonefile` on APFS, falling back to byte copy off
//! APFS), while host-specific settings (shared folders, remote view port, install discs, port
//! forwards) are stripped and any custom MAC address is regenerated so the copy can safely run
//! alongside the original.

use crate::create::{self, CODE_FILE, DISK_FILE, VARS_FILE};
use crate::snapshots::refuse_unless_stopped;
use crate::store::{self, MACHINE_FILE};
use crate::throwaway::DELETE_WHEN_STOPPED;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const DROP_KEYS: &[&str] = &[
    "disk_folder",
    "shared_folder",
    "mac_folders",
    "share_drive",
    "share_quarantine",
    "shared_folder_read_only",
    "shared_folder_virtiofs",
    "shared_folder_virtiofs_cache_ms",
    "shared_folder_virtiofs_write",
    "shared_folder_virtiofs_project",
    "allow_remote_view",
    "remote_port",
    "start_with_pc",
    "installer",
    "installer_kernel",
    "installer_initrd",
    "installer_command_line",
    "answer_disc",
    "stick",
    // A key older versions wrote; its file is not copied.
    "option_rom",
];

/// Clones stopped machine `id` into a new machine named `name` and returns its id.
/// When `throwaway_copy` is true, the copy is marked as a throwaway that deletes itself after its
/// run stops.
pub fn duplicate(machines: &Path, id: &str, name: &str, throwaway_copy: bool) -> Result<String, String> {
    let source = store::find(machines, id)?;
    refuse_unless_stopped(machines, &source)?;
    let launch = source
        .launch
        .as_ref()
        .ok_or_else(|| format!("{} has no firmware files in {MACHINE_FILE}.", source.name))?;
    if let Some(problem) = create::name_problem(machines, None, name) {
        return Err(problem);
    }
    let new_id = create::pick_id(machines, name)?;
    let dest = machines.join(&new_id);
    fs::create_dir_all(machines).map_err(|e| format!("Cannot make {}: {e}", machines.display()))?;
    fs::create_dir(&dest).map_err(|e| format!("Cannot make {}: {e}", dest.display()))?;

    let result = populate_copy(&source, launch, &dest, name.trim(), throwaway_copy);
    if result.is_err() {
        let _ = fs::remove_dir_all(&dest);
    }
    result.map(|()| new_id)
}

fn populate_copy(
    source: &store::Machine,
    launch: &crate::launch::Launch,
    dest: &Path,
    new_name: &str,
    throwaway_copy: bool,
) -> Result<(), String> {
    let mut files: Vec<(&Path, &str)> = vec![
        (&launch.disk, DISK_FILE),
        (&launch.firmware_code, CODE_FILE),
        (&launch.firmware_vars, VARS_FILE),
    ];
    if let Some(rom) = &launch.kosm_rom {
        files.push((rom, crate::launch::KOSM_ROM_FILE));
    }
    for (from, target) in files {
        create::clone_or_copy(from, &dest.join(target))
            .map_err(|e| format!("Cannot copy {} for the duplicate: {e}", from.display()))?;
    }
    let source_tpm = Path::new(&source.folder).join(crate::security::TPM_DIR);
    if source_tpm.is_dir() {
        crate::security::copy_tpm_state(&source_tpm, &dest.join(crate::security::TPM_DIR))?;
    }
    let source_screen_mode = Path::new(&source.folder).join(store::SCREEN_MODE_FILE);
    copy_regular_file_if_present(&source_screen_mode, &dest.join(store::SCREEN_MODE_FILE))?;
    let raw = store::read_settings(&Path::new(&source.folder).join(MACHINE_FILE))
        .map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;
    // Each copied entry keeps every key of the source's own (its controller, and any a newer
    // version wrote); only the file it names is the copy's.
    let stored =
        settings.get("extra_disks").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    if stored.len() != source.extra_disks.len() {
        return Err("The extra disk list changed while copying.".into());
    }
    let mut cloned_extras = Vec::with_capacity(source.extra_disks.len());
    for (idx, (extra, mut entry)) in source.extra_disks.iter().zip(stored).enumerate() {
        let filename = format!("extra-{}.img", idx + 1);
        create::clone_or_copy(Path::new(&extra.path), &dest.join(&filename))
            .map_err(|e| format!("Cannot copy extra disk {} for the duplicate: {e}", idx + 1))?;
        let Some(object) = entry.as_object_mut() else {
            return Err(format!("extra_disks[{idx}] in {MACHINE_FILE} must be a JSON object."));
        };
        object.insert("path".into(), filename.into());
        cloned_extras.push(entry);
    }

    let Some(map) = settings.as_object_mut() else {
        return Err(format!("{MACHINE_FILE} must be a JSON object."));
    };

    map.insert("name".into(), new_name.into());
    map.insert("disk".into(), DISK_FILE.into());
    map.insert("firmware_code".into(), CODE_FILE.into());
    map.insert("firmware_vars".into(), VARS_FILE.into());
    if cloned_extras.is_empty() {
        map.remove("extra_disks");
    } else {
        map.insert("extra_disks".into(), serde_json::Value::Array(cloned_extras));
    }
    for key in DROP_KEYS {
        map.remove(*key);
    }
    if let Some(serde_json::Value::Object(net)) = map.get_mut("network") {
        net.remove("forwards");
        net.remove("port_forwards");
        if let Some(old_mac) = net.get("mac").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            let taken = [old_mac];
            net.insert("mac".into(), crate::network::new_mac(taken).into());
        }
    }
    if throwaway_copy {
        map.insert("throwaway".into(), true.into());
        fs::write(dest.join(DELETE_WHEN_STOPPED), b"waiting\n")
            .map_err(|e| format!("Cannot write {DELETE_WHEN_STOPPED}: {e}"))?;
    }

    create::write_settings(dest, &settings).map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))
}

fn copy_regular_file_if_present(src: &Path, dst: &Path) -> Result<(), String> {
    let mut file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(src) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("Cannot open {} for the duplicate: {e}", src.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("Cannot inspect {} for the duplicate: {e}", src.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file.", src.display()));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| format!("Cannot read {} for the duplicate: {e}", src.display()))?;
    fs::write(dst, bytes).map_err(|e| format!("Cannot copy {} for the duplicate: {e}", dst.display()))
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
        let name = format!("gh-dup-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    #[test]
    fn duplicate_clones_files_sanitizes_host_settings_and_marks_throwaway_copy() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let src = machines.join("win");
        fs::create_dir_all(src.join("Snapshots")).unwrap();
        fs::write(src.join(DISK_FILE), b"disk payload").unwrap();
        fs::write(src.join(CODE_FILE), b"code").unwrap();
        fs::write(src.join(VARS_FILE), b"vars").unwrap();
        fs::write(src.join("share.key"), b"secretkey").unwrap();
        fs::write(src.join(store::SCREEN_MODE_FILE), b"1920x1080@60\n").unwrap();
        fs::write(
            src.join(MACHINE_FILE),
            serde_json::json!({
                "name": "Windows 11",
                "kind": "windows",
                "cores": 4,
                "memory_mb": 6144,
                "disk": DISK_FILE,
                "firmware_code": CODE_FILE,
                "firmware_vars": VARS_FILE,
                "shared_folder": root.0.join("Shared"),
                "mac_folders": {"enabled": true},
                "share_drive": "G",
                "share_quarantine": true,
                "shared_folder_read_only": true,
                "shared_folder_virtiofs_write": {"path": root.0.join("Shared"), "device": 1, "inode": 2},
                "shared_folder_virtiofs_project": {"path": root.0.join("Shared"), "device": 1, "inode": 2},
                "allow_remote_view": true,
                "remote_port": 5990,
                "start_with_pc": true,
                "network": { "mode": "nat", "mac": "52:54:00:11:22:33", "forwards": [{"protocol": "tcp", "host": 8080, "guest": 80}] }
            })
            .to_string(),
        )
        .unwrap();

        let copy_id = duplicate(&machines, "win", "Windows 11 Copy", false).unwrap();
        let copy = store::find(&machines, &copy_id).unwrap();
        assert_eq!(copy.name, "Windows 11 Copy");
        assert!(!copy.remote_view);
        assert_eq!(copy.remote_port, None);
        assert_eq!(copy.shared_folder, None);
        assert!(!copy.start_with_pc);
        assert!(!copy.throwaway);
        assert!(!copy.delete_when_stopped);
        assert!(!machines.join(&copy_id).join("Snapshots").exists());
        assert!(!machines.join(&copy_id).join("share.key").exists());
        assert_eq!(
            fs::read_to_string(machines.join(&copy_id).join(store::SCREEN_MODE_FILE)).unwrap(),
            "1920x1080@60\n"
        );
        let raw_copy: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(machines.join(&copy_id).join(MACHINE_FILE)).unwrap())
                .unwrap();
        assert!(raw_copy["network"]["forwards"].is_null());
        assert!(raw_copy.get("shared_folder_virtiofs_write").is_none());
        assert!(raw_copy.get("mac_folders").is_none());
        assert!(raw_copy.get("share_drive").is_none());
        assert!(raw_copy.get("share_quarantine").is_none());
        assert!(raw_copy.get("shared_folder_virtiofs_project").is_none());
        assert_ne!(raw_copy["network"]["mac"].as_str(), Some("52:54:00:11:22:33"));

        let temp_id = duplicate(&machines, "win", "Temp Copy", true).unwrap();
        let temp = store::find(&machines, &temp_id).unwrap();
        assert!(temp.throwaway);
        assert!(temp.delete_when_stopped);
    }

    #[test]
    fn duplicate_rejects_taken_name() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let src = machines.join("win");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join(DISK_FILE), b"disk").unwrap();
        fs::write(src.join(CODE_FILE), b"code").unwrap();
        fs::write(src.join(VARS_FILE), b"vars").unwrap();
        fs::write(
            src.join(MACHINE_FILE),
            serde_json::json!({
                "name": "Windows 11",
                "kind": "windows",
                "cores": 4,
                "memory_mb": 6144,
                "disk": DISK_FILE,
                "firmware_code": CODE_FILE,
                "firmware_vars": VARS_FILE
            })
            .to_string(),
        )
        .unwrap();
        assert!(duplicate(&machines, "win", "Windows 11", false).unwrap_err().contains("already exists"));
    }

    #[test]
    fn duplicate_succeeds_without_screen_mode() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let src = machines.join("win");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join(DISK_FILE), b"disk").unwrap();
        fs::write(src.join(CODE_FILE), b"code").unwrap();
        fs::write(src.join(VARS_FILE), b"vars").unwrap();
        fs::write(
            src.join(MACHINE_FILE),
            serde_json::json!({
                "name": "Windows 11",
                "kind": "windows",
                "cores": 4,
                "memory_mb": 6144,
                "disk": DISK_FILE,
                "firmware_code": CODE_FILE,
                "firmware_vars": VARS_FILE
            })
            .to_string(),
        )
        .unwrap();

        let copy_id = duplicate(&machines, "win", "No Screen Mode", false).unwrap();
        assert!(!machines.join(&copy_id).join(store::SCREEN_MODE_FILE).exists());
    }

    #[test]
    fn duplicate_refuses_symlink_screen_mode() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let src = machines.join("win");
        let secret = root.0.join("secret");
        fs::create_dir_all(&src).unwrap();
        fs::write(&secret, b"unrelated").unwrap();
        fs::write(src.join(DISK_FILE), b"disk").unwrap();
        fs::write(src.join(CODE_FILE), b"code").unwrap();
        fs::write(src.join(VARS_FILE), b"vars").unwrap();
        std::os::unix::fs::symlink(&secret, src.join(store::SCREEN_MODE_FILE)).unwrap();
        fs::write(
            src.join(MACHINE_FILE),
            serde_json::json!({
                "name": "Windows 11",
                "kind": "windows",
                "cores": 4,
                "memory_mb": 6144,
                "disk": DISK_FILE,
                "firmware_code": CODE_FILE,
                "firmware_vars": VARS_FILE
            })
            .to_string(),
        )
        .unwrap();

        let err = duplicate(&machines, "win", "Symlink Copy", false).unwrap_err();
        assert!(err.contains("Cannot open"), "unexpected error: {err}");
        assert!(!machines.join("symlink-copy").exists());
    }
}
