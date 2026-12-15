// SPDX-License-Identifier: GPL-2.0-or-later
//! Exporting a stopped machine to a portable `.guesthouse` archive and importing one back, using
//! the shared streaming format in `guesthouse-carry-core`.

use crate::create::{self, CODE_FILE, DISK_FILE, VARS_FILE};
use crate::snapshots::refuse_unless_stopped;
use crate::store::{self, MACHINE_FILE};
use guesthouse_carry_core::{Reader, Writer};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// File extension used for portable machine archives.
pub const EXTENSION: &str = "guesthouse";

const DROP_KEYS: &[&str] = &[
    "disk_folder",
    "shared_folder",
    "shared_folder_read_only",
    "shared_folder_virtiofs",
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
    // A key older versions wrote; its file is not carried.
    "option_rom",
];

/// Exports stopped machine `id` into a `.guesthouse` archive at `destination`.
/// Writes to a sibling `.part` file first and renames atomically once every file has been hashed.
pub fn export(machines: &Path, id: &str, destination: &Path) -> Result<(), String> {
    let machine = store::find(machines, id)?;
    refuse_unless_stopped(machines, &machine)?;
    let launch = machine
        .launch
        .as_ref()
        .ok_or_else(|| format!("{} has no firmware files in {MACHINE_FILE}.", machine.name))?;
    if !launch.disk.is_file() {
        return Err(format!("The disk image is missing: {}", launch.disk.display()));
    }
    if !launch.firmware_vars.is_file() {
        return Err(format!("The firmware variables file is missing: {}", launch.firmware_vars.display()));
    }

    let machine_folder = Path::new(&machine.folder);
    let raw = fs::read_to_string(machine_folder.join(MACHINE_FILE))
        .map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;

    let extra_sources = extra_disk_sources(&settings, machine_folder)?;
    sanitize_settings(&mut settings, launch.firmware_code.is_file(), &extra_sources)?;
    let settings_bytes =
        serde_json::to_vec_pretty(&settings).map_err(|e| format!("Cannot encode {MACHINE_FILE}: {e}"))?;

    if let Some(parent) = destination.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("Cannot make {}: {e}", parent.display()))?;
    }
    let temp = part_path(destination);
    let _ = fs::remove_file(&temp);

    let write_res = (|| -> Result<(), String> {
        let out = File::create(&temp).map_err(|e| format!("Cannot create {}: {e}", temp.display()))?;
        let mut writer = Writer::new(BufWriter::new(out)).map_err(|e| e.0)?;
        writer
            .file(MACHINE_FILE, settings_bytes.len() as u64, &mut Cursor::new(&settings_bytes))
            .map_err(|e| e.0)?;
        stream_file(&mut writer, VARS_FILE, &launch.firmware_vars)?;
        if launch.firmware_code.is_file() {
            stream_file(&mut writer, CODE_FILE, &launch.firmware_code)?;
        }
        for (name, path) in &extra_sources {
            stream_file(&mut writer, name, path)?;
        }
        stream_file(&mut writer, DISK_FILE, &launch.disk)?;
        let buf = writer.end().map_err(|e| e.0)?;
        drop(buf);
        fs::rename(&temp, destination).map_err(|e| format!("Cannot finish {}: {e}", destination.display()))
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_res
}

/// Imports a `.guesthouse` archive at `archive` into `machines`, returning the new machine's id.
pub fn import(
    machines: &Path,
    archive: &Path,
    name_override: Option<&str>,
    firmware_dir: Option<&Path>,
) -> Result<String, String> {
    if !archive.is_file() {
        return Err(format!("The archive is not there: {}", archive.display()));
    }
    fs::create_dir_all(machines).map_err(|e| format!("Cannot make {}: {e}", machines.display()))?;
    let staging = staging_dir(machines);
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("Cannot make {}: {e}", staging.display()))?;

    let result = (|| -> Result<String, String> {
        extract_archive(archive, &staging)?;
        let settings_path = staging.join(MACHINE_FILE);
        let raw = fs::read_to_string(&settings_path)
            .map_err(|_| format!("The archive does not contain a valid {MACHINE_FILE}."))?;
        let mut settings: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;

        let staged_disk = staging.join(DISK_FILE);
        if !staged_disk.is_file() {
            return Err("The archive does not contain a disk image.".into());
        }
        if create::is_qcow2(&staged_disk) {
            return Err(
                "This exported machine uses a qcow2 disk image. Guesthouse for Mac runs raw images; convert it with qemu-img first."
                    .into(),
            );
        }

        ensure_firmware_file(
            &staging.join(VARS_FILE),
            firmware_dir,
            "edk2-aarch64-vars.fd",
            "firmware variables",
        )?;
        ensure_firmware_file(
            &staging.join(CODE_FILE),
            firmware_dir,
            "edk2-aarch64-code.fd",
            "firmware code",
        )?;

        let archived_name = settings["name"].as_str().unwrap_or("Imported Machine").trim();
        let chosen_name = match name_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(explicit) => {
                if let Some(problem) = create::name_problem(machines, None, explicit) {
                    return Err(problem);
                }
                explicit.to_owned()
            }
            None => unique_name(machines, archived_name),
        };

        let new_id = create::pick_id(machines, &chosen_name)?;
        prepare_imported_settings(machines, &mut settings, &chosen_name, &staging)?;
        create::write_settings(&staging, &settings)
            .map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))?;
        let _ = crate::lean::remake_imported(&staging);

        let target = machines.join(&new_id);
        fs::rename(&staging, &target).map_err(|e| format!("Cannot save imported machine: {e}"))?;
        Ok(new_id)
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn stream_file(writer: &mut Writer<BufWriter<File>>, name: &str, path: &Path) -> Result<(), String> {
    let size = fs::metadata(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?.len();
    let mut file = File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    writer.file(name, size, &mut file).map_err(|e| e.0)
}

fn part_path(destination: &Path) -> PathBuf {
    let mut name = destination.file_name().map(|s| s.to_os_string()).unwrap_or_default();
    name.push(".part");
    destination.with_file_name(name)
}

fn staging_dir(machines: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!(".importing-{}-{n}", std::process::id());
    match machines.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => machines.with_file_name(name),
    }
}

fn extract_archive(archive: &Path, staging: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| format!("Cannot open {}: {e}", archive.display()))?;
    let mut reader = Reader::new(BufReader::new(file)).map_err(|e| e.0)?;
    let mut seen = HashSet::new();
    while let Some(member) = reader.next_file().map_err(|e| e.0)? {
        if !seen.insert(member.path.clone()) {
            return Err(format!("The archive lists {} twice.", member.path.display()));
        }
        let target = staging.join(&member.path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Cannot make {}: {e}", parent.display()))?;
        }
        let mut out =
            File::create(&target).map_err(|e| format!("Cannot create {}: {e}", target.display()))?;
        reader.copy_to(&member, &mut out).map_err(|e| e.0)?;
    }
    Ok(())
}

fn ensure_firmware_file(
    staged: &Path,
    firmware_dir: Option<&Path>,
    bundled_name: &str,
    label: &str,
) -> Result<(), String> {
    if staged.is_file() {
        return Ok(());
    }
    if let Some(bundled) = firmware_dir.map(|d| d.join(bundled_name)).filter(|p| p.is_file()) {
        create::clone_or_copy(&bundled, staged)
            .map_err(|e| format!("Cannot copy {label} from {}: {e}", bundled.display()))?;
        return Ok(());
    }
    Err(format!("The archive does not contain {label} and none was found in Guesthouse."))
}

fn unique_name(machines: &Path, base: &str) -> String {
    let clean = if base.is_empty() { "Imported Machine" } else { base };
    if create::name_problem(machines, None, clean).is_none() {
        return clean.to_owned();
    }
    for n in 2.. {
        let candidate = format!("{clean} {n}");
        if create::name_problem(machines, None, &candidate).is_none() {
            return candidate;
        }
    }
    unreachable!()
}

fn extra_disk_sources(settings: &serde_json::Value, folder: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let Some(list) = settings.get("extra_disks").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(list.len());
    for (idx, item) in list.iter().enumerate() {
        let raw = item["path"].as_str().ok_or_else(|| format!("extra_disks[{idx}] has no path."))?;
        let path = folder.join(raw);
        if !path.is_file() {
            return Err(format!("Extra disk {} is missing: {}", idx + 1, path.display()));
        }
        out.push((format!("extra-{}.img", idx + 1), path));
    }
    Ok(out)
}

fn sanitize_settings(
    settings: &mut serde_json::Value,
    has_code: bool,
    extra_names: &[(String, PathBuf)],
) -> Result<(), String> {
    let Some(map) = settings.as_object_mut() else {
        return Err(format!("{MACHINE_FILE} must be a JSON object."));
    };
    map.insert("disk".into(), DISK_FILE.into());
    map.insert("firmware_vars".into(), VARS_FILE.into());
    if has_code {
        map.insert("firmware_code".into(), CODE_FILE.into());
    } else {
        map.remove("firmware_code");
    }
    if let Some(serde_json::Value::Array(disks)) = map.get_mut("extra_disks") {
        for (disk, (archive_name, _)) in disks.iter_mut().zip(extra_names.iter()) {
            if let Some(obj) = disk.as_object_mut() {
                obj.insert("path".into(), archive_name.clone().into());
            }
        }
    }
    for key in DROP_KEYS {
        map.remove(*key);
    }
    if let Some(serde_json::Value::Object(net)) = map.get_mut("network") {
        net.remove("forwards");
        net.remove("port_forwards");
        net.remove("bridge_interface");
        if net.get("mode").and_then(|m| m.as_str()) == Some("bridged") {
            net.insert("mode".into(), "nat".into());
        }
    }
    Ok(())
}

fn prepare_imported_settings(
    machines: &Path,
    settings: &mut serde_json::Value,
    chosen_name: &str,
    staging: &Path,
) -> Result<(), String> {
    let extra_paths: Vec<(String, PathBuf)> = settings
        .get("extra_disks")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .enumerate()
                .filter_map(|(i, d)| {
                    d["path"].as_str().map(|p| (p.to_owned(), staging.join(format!("extra-{}.img", i + 1))))
                })
                .collect()
        })
        .unwrap_or_default();
    for (rel, _) in &extra_paths {
        if !staging.join(rel).is_file() {
            return Err(format!("The archive is missing extra disk {rel}."));
        }
    }
    let extra_names: Vec<(String, PathBuf)> =
        extra_paths.into_iter().map(|(rel, _)| (rel.clone(), staging.join(rel))).collect();
    sanitize_settings(settings, true, &extra_names)?;
    settings["name"] = chosen_name.into();
    // Drop host-local network MAC collision if another machine already claims it.
    if let Some(mac) = settings.get("network").and_then(|n| n.get("mac")).and_then(|m| m.as_str())
        && !mac.is_empty()
    {
        let taken = existing_macs(machines);
        if taken.contains(mac) {
            settings["network"]["mac"] = crate::network::new_mac(taken.iter().map(String::as_str)).into();
        }
    }
    Ok(())
}

fn existing_macs(machines: &Path) -> HashSet<String> {
    let Ok(entries) = fs::read_dir(machines) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| fs::read_to_string(e.path().join(MACHINE_FILE)).ok())
        .filter_map(|txt| serde_json::from_str::<serde_json::Value>(&txt).ok())
        .filter_map(|v| v["network"]["mac"].as_str().map(str::to_owned))
        .collect()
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
        let name = format!("gh-carry-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    fn seed_machine(machines: &Path, id: &str, name: &str) {
        let dir = machines.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(DISK_FILE), b"raw disk contents").unwrap();
        fs::write(dir.join(CODE_FILE), b"edk2 code").unwrap();
        fs::write(dir.join(VARS_FILE), b"edk2 vars").unwrap();
        fs::write(
            dir.join(MACHINE_FILE),
            serde_json::json!({
                "name": name,
                "kind": "windows",
                "cores": 4,
                "memory_mb": 6144,
                "disk": DISK_FILE,
                "firmware_code": CODE_FILE,
                "firmware_vars": VARS_FILE,
                "shared_folder": machines.join("Shared"),
                "shared_folder_virtiofs_write": {"path": machines.join("Shared"), "device": 1, "inode": 2},
                "shared_folder_virtiofs_project": {"path": machines.join("Shared"), "device": 1, "inode": 2},
                "allow_remote_view": true,
                "remote_port": 5955,
                "network": { "mode": "bridged", "bridge_interface": "en0", "mac": "52:54:00:aa:bb:cc" }
            })
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn export_and_import_round_trip_sanitizes_host_settings_and_disambiguates_name() {
        let root = scratch();
        let machines = root.0.join("Machines");
        seed_machine(&machines, "win", "Windows 11");
        let archive = root.0.join("out/Windows 11.guesthouse");

        export(&machines, "win", &archive).unwrap();
        assert!(archive.is_file());

        let new_id = import(&machines, &archive, None, None).unwrap();
        let imported = store::find(&machines, &new_id).unwrap();
        assert_eq!(imported.name, "Windows 11 2");
        assert_eq!(imported.shared_folder, None);
        assert!(!imported.remote_view);
        assert_eq!(imported.remote_port, None);
        assert_eq!(fs::read(&imported.disk).unwrap(), b"raw disk contents");

        let raw: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(Path::new(&imported.folder).join(MACHINE_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(raw["network"]["mode"], "nat");
        assert!(raw.get("shared_folder_virtiofs_write").is_none());
        assert!(raw.get("shared_folder_virtiofs_project").is_none());
        assert!(raw["network"]["bridge_interface"].is_null());
        assert_ne!(raw["network"]["mac"].as_str(), Some("52:54:00:aa:bb:cc"));
    }

    #[test]
    fn damaged_archive_and_qcow2_disk_are_refused_without_leaving_garbage() {
        let root = scratch();
        let machines = root.0.join("Machines");
        seed_machine(&machines, "win", "Windows 11");
        let archive = root.0.join("win.guesthouse");
        export(&machines, "win", &archive).unwrap();

        let mut bytes = fs::read(&archive).unwrap();
        let pos = bytes.windows(4).position(|w| w == b"edk2").unwrap();
        bytes[pos] = b'X';
        fs::write(&archive, &bytes).unwrap();
        assert!(import(&machines, &archive, Some("Damaged"), None).is_err());
        assert!(!machines.join("damaged").exists());

        fs::write(machines.join("win").join(DISK_FILE), b"QFI\xfbnot-raw").unwrap();
        let qcow_archive = root.0.join("qcow.guesthouse");
        export(&machines, "win", &qcow_archive).unwrap();
        let err = import(&machines, &qcow_archive, Some("QcowTest"), None).unwrap_err();
        assert!(err.contains("qcow2"));
        assert!(!machines.join("qcowtest").exists());
    }
}
