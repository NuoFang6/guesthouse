// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! A manual Linux installation normally starts through the ISO's EFI boot loader.
//! The agent can start a recognized installer kernel directly for display support.
//! The ISO stays attached read-only until the user shuts the machine down and ejects it.

use super::{GIB, LinuxIso, MAX_DISK_GB, NewMachine, common_problems, file_problem, make_machine};
use crate::{agent::PID_FILE, install::state::STATE_FILE, process, store};
use std::fs;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// Check the first volume descriptor (ISO 9660 or UDF). The guest firmware decides
/// whether the disc can boot on ARM64. No distribution-specific files are required.
fn installer_path(path: &Path) -> Result<PathBuf, String> {
    if let Some(problem) = file_problem("The Linux ISO", path) {
        return Err(problem);
    }
    let path = path.canonicalize().map_err(|e| format!("Cannot locate {}: {e}", path.display()))?;
    let file = fs::File::open(&path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let mut signature = [0; 5];
    if file.read_exact_at(&mut signature, 16 * 2048 + 1).is_err()
        || !matches!(&signature, b"CD001" | b"BEA01")
    {
        return Err("Choose a bootable ARM64 Linux ISO image.".into());
    }
    Ok(path)
}

/// Creates a Linux machine with a sparse disk of its own. `request.disk` names the ISO.
pub fn create_linux_iso(machines: &Path, request: &NewMachine, disk_gb: u64) -> Result<String, Vec<String>> {
    let mut found = common_problems(machines, request);
    if !(1..=MAX_DISK_GB).contains(&disk_gb) {
        found.push(format!("Disk size: choose from 1 to {MAX_DISK_GB} GB."));
    }
    let path = match installer_path(&request.disk) {
        Ok(path) => path,
        Err(problem) => {
            found.push(problem);
            return Err(found);
        }
    };
    if !found.is_empty() {
        return Err(found);
    }
    make_machine(machines, request, Some(LinuxIso { path, disk_bytes: disk_gb * GIB }))
}

/// The disc a manually installed Linux machine boots directly.
pub fn linux_iso(machine: &store::Machine) -> Option<&Path> {
    let launch = machine.launch.as_ref()?;
    if !launch.manual_linux || launch.answer_disc.is_some() || launch.installer_boot.is_some() {
        return None;
    }
    launch.installer.as_deref()
}

/// Remove the boot disc from a stopped, manually installed machine. This also works
/// if the user moved the ISO after installing the system.
pub fn eject_linux_iso(machines: &Path, id: &str) -> Result<(), String> {
    let machine = store::find(machines, id)?;
    let run = store::run_folder(machines, id);
    if process::read_file(&run.join(PID_FILE)).is_some_and(|pid| process::is_running(&pid)) {
        return Err(format!("Shut {} down before ejecting the ISO.", machine.name));
    }
    if linux_iso(&machine).is_none() || Path::new(&machine.folder).join(STATE_FILE).exists() {
        return Err("This machine has no manually attached Linux ISO.".into());
    }
    store::update_settings_json(machines, id, |settings| {
        if let Some(object) = settings.as_object_mut() {
            object.remove("installer");
        }
        Ok(())
    })
}
