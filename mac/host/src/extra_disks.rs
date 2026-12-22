// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Extra raw disk images and custom disk-storage folder validation.
//! NVMe uses the inbox driver on both systems. Linux also supports VirtIO block devices.

use crate::create::{self, GIB};
use crate::snapshots::refuse_unless_stopped;
use crate::store::{self, MACHINE_FILE};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

/// Most extra virtual disks attached to one machine.
pub const MAX_EXTRA_DISKS: usize = 4;
pub const MIN_SIZE_GB: u64 = 1;
pub const MAX_SIZE_GB: u64 = 4096;

/// The controller is per attachment. Existing machines omit it and keep NVMe.
#[derive(Serialize, Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DiskController {
    #[default]
    Nvme,
    VirtioBlk,
    #[serde(rename = "virtio-blk-iothread")]
    VirtioBlkIoThread,
}

impl DiskController {
    fn is_nvme(&self) -> bool {
        *self == Self::Nvme
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Nvme => "nvme",
            Self::VirtioBlk => "virtio-blk",
            Self::VirtioBlkIoThread => "virtio-blk-iothread",
        }
    }
}

/// One extra disk stored in `machine.json` (`path` may be relative to the machine folder).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ExtraDisk {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "DiskController::is_nvme")]
    pub controller: DiskController,
}

/// Validates a custom disk folder chosen for a new or installed machine, or an extra disk.
pub fn disk_folder_problem(machines: &Path, folder: &Path) -> Option<String> {
    if folder.as_os_str().is_empty() || !folder.is_dir() {
        return Some(format!("The disk folder is not there: {}", folder.display()));
    }
    let dir_real = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
    let machines_real = machines.canonicalize().unwrap_or_else(|_| machines.to_path_buf());
    if dir_real == machines_real || dir_real.starts_with(&machines_real) {
        return Some("Choose a disk folder outside Guesthouse's own Machines folder.".into());
    }
    let probe = dir_real.join(format!(".gh-write-check-{}", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            None
        }
        Err(e) => Some(format!("Cannot write to {}: {e}", folder.display())),
    }
}

/// Creates a new sparse raw disk image of `size_gb` GiB and attaches it to stopped machine `id`.
pub fn create_disk(
    machines: &Path,
    id: &str,
    size_gb: u64,
    folder: Option<&Path>,
    label: Option<&str>,
) -> Result<ExtraDisk, String> {
    if !(MIN_SIZE_GB..=MAX_SIZE_GB).contains(&size_gb) {
        return Err(format!("Extra disk size: choose from {MIN_SIZE_GB} to {MAX_SIZE_GB} GB."));
    }
    let machine = store::find(machines, id)?;
    refuse_unless_stopped(machines, &machine)?;
    if machine.extra_disks.len() >= MAX_EXTRA_DISKS {
        return Err(format!("{} already has {MAX_EXTRA_DISKS} extra disks.", machine.name));
    }

    let bytes = size_gb.checked_mul(GIB).ok_or_else(|| "The requested disk size is too large.".to_owned())?;
    let machine_dir = Path::new(&machine.folder);
    let (disk_path, stored_path) = match folder.filter(|p| !p.as_os_str().is_empty()) {
        Some(custom) => {
            if let Some(problem) = disk_folder_problem(machines, custom) {
                return Err(problem);
            }
            let target = next_disk_path(custom, &format!("{}-extra", machine.id))?;
            let stored = target.canonicalize().unwrap_or_else(|_| target.clone()).display().to_string();
            (target, stored)
        }
        None => {
            let target = next_disk_path(machine_dir, "extra")?;
            let stored = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "extra.img".into());
            (target, stored)
        }
    };

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&disk_path)
        .and_then(|file| file.set_len(bytes))
        .map_err(|e| format!("Cannot create {}: {e}", disk_path.display()))?;

    let entry = ExtraDisk {
        path: stored_path,
        label: label.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
        read_only: false,
        controller: DiskController::Nvme,
    };
    let resolved = ExtraDisk { path: disk_path.display().to_string(), ..entry.clone() };
    let write_res = push_entry(machines, id, &entry);
    if write_res.is_err() {
        let _ = fs::remove_file(&disk_path);
    }
    write_res.map(|()| resolved)
}

/// Attaches an existing raw disk image at `path` to stopped machine `id`.
pub fn attach_disk(
    machines: &Path,
    id: &str,
    path: &Path,
    read_only: bool,
    label: Option<&str>,
) -> Result<ExtraDisk, String> {
    let machine = store::find(machines, id)?;
    refuse_unless_stopped(machines, &machine)?;
    if machine.extra_disks.len() >= MAX_EXTRA_DISKS {
        return Err(format!("{} already has {MAX_EXTRA_DISKS} extra disks.", machine.name));
    }
    if path.as_os_str().is_empty() || !path.is_file() {
        return Err(format!("The disk image is not there: {}", path.display()));
    }
    if create::is_qcow2(path) {
        return Err(
            "This disk image is in qcow2 format. Guesthouse for Mac uses raw images (.img); convert it with qemu-img first."
                .into(),
        );
    }
    let candidate = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let main_real = Path::new(&machine.disk).canonicalize().unwrap_or_else(|_| PathBuf::from(&machine.disk));
    if candidate == main_real {
        return Err("That file is already the machine's main disk.".into());
    }
    for existing in &machine.extra_disks {
        let existing_real =
            Path::new(&existing.path).canonicalize().unwrap_or_else(|_| PathBuf::from(&existing.path));
        if candidate == existing_real {
            return Err("That disk image is already attached to this machine.".into());
        }
    }

    let stored_path = candidate.display().to_string();
    let entry = ExtraDisk {
        path: stored_path.clone(),
        label: label.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
        read_only,
        controller: DiskController::Nvme,
    };
    push_entry(machines, id, &entry)?;
    Ok(entry)
}

/// Change only the selected attachment. The guest may need to update device-based mount names.
pub fn set_controller(
    machines: &Path,
    machine: &store::Machine,
    index: usize,
    controller: DiskController,
) -> Result<(), String> {
    refuse_unless_stopped(machines, machine)?;
    if machine.kind != crate::launch::LINUX && !controller.is_nvme() {
        return Err("VirtIO block devices require a Linux guest.".into());
    }
    let disk =
        machine.extra_disks.get(index).ok_or_else(|| format!("No extra disk at position {}.", index + 1))?;
    store::update_settings_json(machines, &machine.id, |settings| {
        let entry = settings["extra_disks"]
            .get_mut(index)
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("The extra disk list changed.")?;
        let path = entry.get("path").and_then(serde_json::Value::as_str);
        if !path.is_some_and(|p| Path::new(&machine.folder).join(p) == Path::new(&disk.path)) {
            return Err("The extra disk list changed.".into());
        }
        if controller.is_nvme() {
            entry.remove("controller");
        } else {
            entry.insert("controller".into(), controller.name().into());
        }
        Ok(())
    })
}

/// Detaches the extra disk at `index` from stopped machine `id`. When `delete_file` is true, deletes
/// the file only if it lives inside the machine's own folder or its configured `disk_folder`.
pub fn detach_disk(machines: &Path, id: &str, index: usize, delete_file: bool) -> Result<(), String> {
    let machine = store::find(machines, id)?;
    refuse_unless_stopped(machines, &machine)?;
    let removed =
        machine.extra_disks.get(index).ok_or_else(|| format!("No extra disk at position {}.", index + 1))?;
    let removed_path = PathBuf::from(&removed.path);

    store::update_settings_json(machines, id, |settings| {
        let list = settings
            .get_mut("extra_disks")
            .and_then(|v| v.as_array_mut())
            .ok_or_else(|| format!("{MACHINE_FILE} has no extra disks list."))?;
        if index >= list.len() {
            return Err(format!("No extra disk at position {}.", index + 1));
        }
        list.remove(index);
        Ok(())
    })?;

    if delete_file && is_owned_disk(&machine, &removed_path) && removed_path.is_file() {
        fs::remove_file(&removed_path).map_err(|e| {
            format!("Detached the disk, but could not remove {}: {e}", removed_path.display())
        })?;
    }
    Ok(())
}

fn is_owned_disk(machine: &store::Machine, disk: &Path) -> bool {
    let real_disk = disk.canonicalize().unwrap_or_else(|_| disk.to_path_buf());
    let Some(parent) = real_disk.parent() else {
        return false;
    };
    let folder_real =
        Path::new(&machine.folder).canonicalize().unwrap_or_else(|_| PathBuf::from(&machine.folder));
    if parent == folder_real {
        return true;
    }
    machine.disk_folder.as_deref().is_some_and(|dir| {
        let dir_real = Path::new(dir).canonicalize().unwrap_or_else(|_| PathBuf::from(dir));
        parent == dir_real
    })
}

fn push_entry(machines: &Path, id: &str, entry: &ExtraDisk) -> Result<(), String> {
    let encoded = serde_json::to_value(entry).map_err(|e| e.to_string())?;
    store::update_settings_json(machines, id, |settings| {
        if !settings.get("extra_disks").is_some_and(serde_json::Value::is_array) {
            settings["extra_disks"] = serde_json::json!([]);
        }
        settings["extra_disks"].as_array_mut().expect("just initialized as array").push(encoded);
        Ok(())
    })
}

fn next_disk_path(folder: &Path, stem: &str) -> Result<PathBuf, String> {
    for n in 1.. {
        let candidate = folder.join(format!("{stem}-{n}.img"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("gh-extradisk-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    fn make_machine(machines: &Path, id: &str) {
        let dir = machines.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("disk.img"), b"main disk").unwrap();
        fs::write(
            dir.join(MACHINE_FILE),
            serde_json::json!({
                "name": id,
                "kind": "windows",
                "cores": 2,
                "memory_mb": 2048,
                "disk": "disk.img",
            })
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn an_extra_disk_is_on_nvme_unless_its_entry_names_a_controller() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let machine = |id: &str, kind: &str, extra: &str| {
            let dir = machines.join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join(MACHINE_FILE),
                format!(
                    r#"{{"name": "{id}", "kind": "{kind}", "cores": 1, "memory_mb": 1, "disk": "d",
                        "firmware_code": "c", "firmware_vars": "v", "extra_disks": [{extra}]}}"#
                ),
            )
            .unwrap();
        };
        machine("old", "linux", r#"{"path": "a.img", "read_only": true, "label": "A"}"#);
        machine("plain", "linux", r#"{"path": "a.img", "controller": "virtio-blk"}"#);
        machine("thread", "linux", r#"{"path": "/v/b.img", "controller": "virtio-blk-iothread"}"#);
        machine("nvme", "linux", r#"{"path": "a.img", "controller": "nvme"}"#);
        machine("win", "windows", r#"{"path": "a.img", "controller": "virtio-blk"}"#);
        machine("future", "linux", r#"{"path": "a.img", "controller": "virtio-scsi"}"#);
        let read = |id: &str| {
            let m = store::find(&machines, id).unwrap();
            let launch = m.launch.unwrap();
            assert_eq!(launch.extra_disks.len(), 1);
            assert_eq!(launch.extra_disks[0].controller, m.extra_disks[0].controller);
            assert_eq!(launch.extra_disks[0].path, Path::new(&m.extra_disks[0].path));
            m.extra_disks[0].clone()
        };
        let old = read("old");
        assert_eq!(old.controller, DiskController::Nvme);
        assert!(old.read_only);
        assert_eq!(old.label.as_deref(), Some("A"));
        assert_eq!(old.path, machines.join("old/a.img").display().to_string());
        assert_eq!(read("plain").controller, DiskController::VirtioBlk);
        let thread = read("thread");
        assert_eq!(thread.controller, DiskController::VirtioBlkIoThread);
        assert_eq!(thread.path, "/v/b.img");
        assert_eq!(read("nvme").controller, DiskController::Nvme);
        // Read as written; the start is what refuses a Windows machine's VirtIO disk.
        assert_eq!(read("win").controller, DiskController::VirtioBlk);
        let error = store::find(&machines, "future").unwrap_err();
        assert!(error.contains("virtio-scsi"), "{error}");

        // Written back, an NVMe entry has no key, so a file an older version wrote stays as it was.
        assert!(serde_json::to_value(&old).unwrap().get("controller").is_none());
        assert_eq!(serde_json::to_value(&thread).unwrap()["controller"], "virtio-blk-iothread");
    }

    #[test]
    fn create_attach_and_detach_extra_disks_enforces_limits_and_ownership() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let external_dir = root.0.join("External");
        fs::create_dir_all(&external_dir).unwrap();
        make_machine(&machines, "win");

        assert!(disk_folder_problem(&machines, &machines).is_some());
        assert!(disk_folder_problem(&machines, &external_dir).is_none());

        let created = create_disk(&machines, "win", 2, None, Some("Scratch")).unwrap();
        assert!(Path::new(&created.path).is_file());
        assert_eq!(fs::metadata(&created.path).unwrap().len(), 2 * GIB);

        let attached_raw = external_dir.join("games.img");
        fs::write(&attached_raw, b"raw games").unwrap();
        attach_disk(&machines, "win", &attached_raw, true, Some("Games")).unwrap();
        assert!(
            attach_disk(&machines, "win", &attached_raw, false, None)
                .unwrap_err()
                .contains("already attached")
        );

        let qcow = external_dir.join("bad.qcow2");
        fs::write(&qcow, b"QFI\xfbbad").unwrap();
        assert!(attach_disk(&machines, "win", &qcow, false, None).unwrap_err().contains("qcow2"));

        let m = store::find(&machines, "win").unwrap();
        assert_eq!(m.extra_disks.len(), 2);

        // Detaching owned created disk with delete_file removes the file.
        detach_disk(&machines, "win", 0, true).unwrap();
        assert!(!Path::new(&created.path).exists());

        // Detaching unowned external disk with delete_file preserves the external file.
        detach_disk(&machines, "win", 0, true).unwrap();
        assert!(attached_raw.is_file());
    }
}
