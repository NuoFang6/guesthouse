// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The machine an install makes: its folder and `machine.json`, written before anything is
//! downloaded so the library shows it from the start. The disk and the firmware are the make-disk
//! step's.

use super::plan::Guest;
use crate::create;
use crate::store::MACHINE_FILE;
use std::fs;
use std::path::Path;

/// What a new machine is given unless the person chose otherwise: 8 GB for Windows, whose Setup
/// is slow on less, and what Ubuntu, Debian and Fedora need for a desktop. Processors as
/// `default_cores` says.
pub fn default_sizes(guest: Guest, host_cores: u32) -> (u32, u64, u64) {
    let cores = default_cores(host_cores);
    match guest {
        Guest::Windows => (cores, 8192, 64),
        Guest::Ubuntu | Guest::Debian | Guest::Fedora => (cores, 4096, 32),
    }
}

/// Leave at least half the Mac's RAM for macOS at the suggested size on 8–16 GiB Macs.
/// The UI refuses installation when even 4 GiB would leave less than 2 GiB for macOS.
pub fn windows_sizes(host_cores: u32, host_memory_mb: u64) -> (u32, u32, u32) {
    let (cores, memory, disk) = default_sizes(Guest::Windows, host_cores);
    (cores.max(2), (host_memory_mb / 2048).clamp(4, memory / 1024) as u32, disk as u32)
}

/// Use the desktop defaults for Linux, leaving at least half the memory on small Macs.
/// The same suggestion works for an ARM64 installer supplied by the user.
pub fn linux_sizes(host_cores: u32, host_memory_mb: u64) -> (u32, u32, u32) {
    let (cores, memory, disk) = default_sizes(Guest::Ubuntu, host_cores);
    (cores, (host_memory_mb / 2048).clamp(2, memory / 1024) as u32, disk as u32)
}

/// Half the Mac's processors, an even number as the app's choices are, at least 4 (all of a
/// smaller Mac's) and at most 8: an install on 4 of a big Mac's processors took twice as long
/// as the lab's on 8. The app's `InstallGuest.cores` says the same.
pub fn default_cores(host_cores: u32) -> u32 {
    let half = (host_cores / 2) & !1;
    host_cores.clamp(1, 4).max(half.min(8))
}

/// Makes the machine's folder and file, and returns its id. The name must be free and not empty.
pub fn create_machine(
    machines: &Path,
    name: &str,
    guest: Guest,
    cores: u32,
    memory_mb: u64,
) -> Result<String, String> {
    create_machine_in(machines, name, guest, cores, memory_mb, None)
}

/// Makes the machine's folder and file, optionally placing its main disk inside `disk_folder`.
pub fn create_machine_in(
    machines: &Path,
    name: &str,
    guest: Guest,
    cores: u32,
    memory_mb: u64,
    disk_folder: Option<&Path>,
) -> Result<String, String> {
    if let Some(problem) = create::name_problem(machines, None, name) {
        return Err(problem);
    }
    let clean_dir = disk_folder.filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = clean_dir
        && let Some(problem) = crate::extra_disks::disk_folder_problem(machines, dir)
    {
        return Err(problem);
    }
    let id = create::pick_id(machines, name)?;
    let custom_disk = clean_dir
        .map(|dir| dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()).join(format!("{id}.img")));
    if let Some(ref target) = custom_disk
        && target.exists()
    {
        return Err(format!("A disk image already exists at {}", target.display()));
    }
    let folder = machines.join(&id);
    fs::create_dir_all(&folder).map_err(|e| format!("Cannot make {}: {e}", folder.display()))?;
    let disk_entry = custom_disk.as_ref().map_or_else(|| "disk.img".to_string(), |p| p.display().to_string());
    let mut settings = serde_json::json!({
        "name": name.trim(),
        "kind": guest.machine_kind(),
        "cores": cores,
        "memory_mb": memory_mb,
        "disk": disk_entry,
        "firmware_code": "code.fd",
        "firmware_vars": "vars.fd",
    });
    if let Some(dir) = clean_dir {
        let real_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        settings["disk_folder"] = real_dir.display().to_string().into();
    }
    fs::write(
        folder.join(MACHINE_FILE),
        serde_json::to_string_pretty(&settings).expect("settings are JSON") + "\n",
    )
    .map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;

    #[test]
    fn a_machine_is_made_with_the_files_it_will_have_and_its_name_is_kept_unique() {
        let root = std::env::temp_dir().join(format!("gh-install-machine-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let machines = root.join("Machines");
        fs::create_dir_all(&machines).unwrap();
        let id = create_machine(&machines, "Windows 11", Guest::Windows, 4, 6144).unwrap();
        assert_eq!(id, "windows-11");
        let listing = store::list(&machines).unwrap();
        let machine = &listing.machines[0];
        assert_eq!((machine.name.as_str(), machine.kind.as_str()), ("Windows 11", "windows"));
        assert!(machine.startable);
        assert!(
            create_machine(&machines, "Windows 11", Guest::Windows, 4, 6144)
                .unwrap_err()
                .contains("already exists")
        );
        assert!(create_machine(&machines, " ", Guest::Ubuntu, 4, 4096).is_err());
        assert_eq!(
            store::find(&machines, &create_machine(&machines, "Ubuntu", Guest::Ubuntu, 2, 4096).unwrap())
                .unwrap()
                .kind,
            "linux"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_sizes_follow_the_design_and_the_macs_processors() {
        assert_eq!(linux_sizes(2, 4096), (2, 2, 32));
        assert_eq!(linux_sizes(8, 8192), (4, 4, 32));
        assert_eq!(linux_sizes(16, 32768), (8, 4, 32));
        assert_eq!(windows_sizes(8, 8192), (4, 4, 64));
        assert_eq!(windows_sizes(10, 16384), (4, 8, 64));
        assert_eq!(windows_sizes(16, 32768), (8, 8, 64));
        assert_eq!(default_sizes(Guest::Windows, 10), (4, 8192, 64));
        assert_eq!(default_cores(12), 6);
        assert_eq!(default_cores(14), 6);
        assert_eq!(default_cores(18), 8, "an M5 Max: eight, not all eighteen");
        assert_eq!(default_cores(32), 8);
        assert_eq!(default_cores(8), 4);
        assert_eq!(default_sizes(Guest::Ubuntu, 2), (2, 4096, 32));
    }
}
