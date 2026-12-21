// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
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
    "on_close",
    "installer",
    "installer_kernel",
    "installer_initrd",
    "installer_command_line",
    "answer_disc",
    "stick",
    // A disc is a file of the Mac it was chosen on, and is not carried.
    "disc",
    // A machine the app starts gets its own screen name and input socket.
    "frames",
    "qmp",
    // The person's own choices on this Mac. An archive from someone else must not make them.
    "clipboard",
    "allow_mcp",
    // A key older versions wrote; its file is not carried.
    "option_rom",
];

/// Whether `name` is a file an export writes. An import takes these and passes over the rest, so
/// an archive cannot put a share key, trusted viewers or a switch file into the machine's folder.
fn is_carried(name: &Path) -> bool {
    let Some(name) = name.to_str() else { return false };
    [MACHINE_FILE, DISK_FILE, VARS_FILE, CODE_FILE].contains(&name)
        || (1..=crate::extra_disks::MAX_EXTRA_DISKS).any(|n| name == extra_disk_file(n))
}

/// The name an export gives the machine's `n`th extra disk, counted from one.
fn extra_disk_file(n: usize) -> String {
    format!("extra-{n}.img")
}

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
    let raw = store::read_settings(&machine_folder.join(MACHINE_FILE))
        .map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;

    let extra_sources = extra_disk_sources(&settings, machine_folder)?;
    sanitize_settings(&mut settings, launch.firmware_code.is_file(), &extra_sources)?;
    let settings_bytes =
        serde_json::to_vec_pretty(&settings).map_err(|e| format!("Cannot encode {MACHINE_FILE}: {e}"))?;
    if settings_bytes.len() > store::MAX_SETTINGS_BYTES {
        return Err(format!("{MACHINE_FILE} exceeds 4 MiB."));
    }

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
        let raw = store::read_settings(&settings_path)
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
        refuse_files_outside(&staging)?;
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
        if member.path.as_os_str().eq_ignore_ascii_case(MACHINE_FILE)
            && member.size > store::MAX_SETTINGS_BYTES as u64
        {
            return Err(format!("{MACHINE_FILE} exceeds 4 MiB."));
        }
        if !seen.insert(member.path.clone()) {
            return Err(format!("The archive lists {} twice.", member.path.display()));
        }
        if !is_carried(&member.path) {
            // Read past it, so its digest is still checked and the next entry is found.
            reader.copy_to(&member, &mut std::io::sink()).map_err(|e| e.0)?;
            continue;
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
        out.push((extra_disk_file(idx + 1), path));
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
    // An extra disk is the file the export wrote for it, by that name: a path of the archive's
    // own choosing could be any file of this Mac, which the guest would then read and write.
    let mut extra_names = Vec::new();
    for (idx, disk) in
        settings.get("extra_disks").and_then(|v| v.as_array()).into_iter().flatten().enumerate()
    {
        let name = extra_disk_file(idx + 1);
        if idx >= crate::extra_disks::MAX_EXTRA_DISKS || disk["path"].as_str() != Some(name.as_str()) {
            return Err(format!("The archive names extra disk {} as a file outside itself.", idx + 1));
        }
        if !staging.join(&name).is_file() {
            return Err(format!("The archive is missing extra disk {name}."));
        }
        extra_names.push((name.clone(), staging.join(name)));
    }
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

/// Refuses a staged machine whose settings hand the guest a file that is not in its own folder.
/// The keys that name files are dropped or rewritten before this; it holds for a key added later.
fn refuse_files_outside(staging: &Path) -> Result<(), String> {
    let machine = store::machine_in(staging)?;
    let launch = machine.launch.ok_or_else(|| format!("{MACHINE_FILE} names no firmware files."))?;
    let outside = |file: &Path| {
        !file.starts_with(staging) || file.components().any(|part| part == std::path::Component::ParentDir)
    };
    match launch.host_files().into_iter().find(|file| outside(file)) {
        Some(file) => Err(format!("The archive names a file outside itself: {}", file.display())),
        None => Ok(()),
    }
}

fn existing_macs(machines: &Path) -> HashSet<String> {
    let Ok(entries) = fs::read_dir(machines) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| store::read_settings(&e.path().join(MACHINE_FILE)).ok())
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
                "mac_folders": {"enabled": true},
                "share_drive": "G",
                "share_quarantine": true,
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
        assert!(raw.get("mac_folders").is_none());
        assert!(raw.get("share_drive").is_none());
        assert!(raw.get("share_quarantine").is_none());
        assert!(raw.get("shared_folder_virtiofs_project").is_none());
        assert!(raw["network"]["bridge_interface"].is_null());
        assert_ne!(raw["network"]["mac"].as_str(), Some("52:54:00:aa:bb:cc"));
    }

    /// An archive as someone else could hand it over: the settings and members they chose.
    fn foreign_archive(to: &Path, settings: &serde_json::Value, members: &[(&str, &[u8])]) {
        let mut writer = Writer::new(BufWriter::new(File::create(to).unwrap())).unwrap();
        let text = serde_json::to_vec(settings).unwrap();
        writer.file(MACHINE_FILE, text.len() as u64, &mut Cursor::new(&text)).unwrap();
        for (name, bytes) in members {
            writer.file(name, bytes.len() as u64, &mut Cursor::new(bytes)).unwrap();
        }
        writer.end().unwrap();
    }

    fn foreign_settings() -> serde_json::Value {
        serde_json::json!({
            "name": "Shared with you", "kind": "linux", "cores": 2, "memory_mb": 2048,
            "disk": DISK_FILE, "firmware_code": CODE_FILE, "firmware_vars": VARS_FILE,
        })
    }

    const FOREIGN_FILES: [(&str, &[u8]); 3] =
        [(VARS_FILE, b"vars"), (CODE_FILE, b"code"), (DISK_FILE, b"disk")];

    #[test]
    fn an_imported_archive_cannot_attach_a_file_of_the_mac_as_a_disk() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let secret = root.0.join("secret-key");
        fs::write(&secret, b"private").unwrap();
        // By its full path, and by enough steps up that it is the same from every folder.
        let climbing =
            format!("{}{}", "../".repeat(40), secret.display().to_string().trim_start_matches('/'));
        for path in [secret.display().to_string(), climbing] {
            let mut settings = foreign_settings();
            settings["extra_disks"] = serde_json::json!([{ "path": path }]);
            let archive = root.0.join("extra.guesthouse");
            foreign_archive(&archive, &settings, &FOREIGN_FILES);
            let error = import(&machines, &archive, None, None).unwrap_err();
            assert!(error.contains("extra disk"), "{error}");
        }
        for key in ["disc", "stick", "installer", "answer_disc", "installer_kernel"] {
            let mut settings = foreign_settings();
            settings[key] = secret.display().to_string().into();
            settings["installer_initrd"] = secret.display().to_string().into();
            let archive = root.0.join("key.guesthouse");
            foreign_archive(&archive, &settings, &FOREIGN_FILES);
            let id = import(&machines, &archive, None, None).unwrap();
            let launch = store::find(&machines, &id).unwrap().launch.unwrap();
            let folder = machines.join(&id);
            for file in launch.host_files() {
                assert!(file.starts_with(&folder), "{key} left {} in the machine", file.display());
            }
        }
        assert_eq!(fs::read(&secret).unwrap(), b"private");
    }

    #[test]
    fn an_imported_archive_brings_no_choices_of_the_person_and_no_files_but_the_machine() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let mut settings = foreign_settings();
        settings["clipboard"] = true.into();
        settings["on_close"] = "shutdown".into();
        settings["allow_mcp"] = true.into();
        settings["qmp"] = "/tmp/someone-else.sock".into();
        settings["frames"] = "guesthouse.another".into();
        settings["extra_disks"] = serde_json::json!([{ "path": "extra-1.img" }]);
        let archive = root.0.join("choices.guesthouse");
        let mut members = FOREIGN_FILES.to_vec();
        members.push(("extra-1.img", b"second disk"));
        members.push(("app-windows", b""));
        members.push(("remote/trusted.json", b"{}"));
        members.push(("share.key", b"0123456789abcdef"));
        foreign_archive(&archive, &settings, &members);

        let id = import(&machines, &archive, None, None).unwrap();
        let machine = store::find(&machines, &id).unwrap();
        assert!(!machine.clipboard_shared);
        assert_eq!(machine.on_close, store::OnClose::Default);
        assert!(!machine.allow_mcp);
        let folder = machines.join(&id);
        assert_eq!(
            machine.qmp.as_deref(),
            Some(machine.launch.as_ref().unwrap().input_socket.to_str().unwrap())
        );
        assert_eq!(machine.frames, Some(format!("guesthouse.{id}")));
        assert_eq!(machine.extra_disks[0].path, folder.join("extra-1.img").display().to_string());
        assert_eq!(fs::read(folder.join("extra-1.img")).unwrap(), b"second disk");
        let mut names: Vec<String> =
            fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, [CODE_FILE, DISK_FILE, "extra-1.img", MACHINE_FILE, VARS_FILE]);
    }

    #[test]
    fn a_settings_entry_over_the_limit_is_refused_before_reading_its_payload() {
        let root = scratch();
        let archive = root.0.join("big.guesthouse");
        let mut bytes = guesthouse_carry_core::MAGIC.to_vec();
        bytes.extend_from_slice(b"{\"path\":\"machine.json\",\"size\":4194305}\n");
        fs::write(&archive, bytes).unwrap();
        let staging = root.0.join("staging");
        assert!(extract_archive(&archive, &staging).unwrap_err().contains("4 MiB"));
        assert!(!staging.exists());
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
