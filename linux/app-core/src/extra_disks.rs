//! Extra virtual disks (`qcow2`) and mounting an ISO on machines that have an AHCI controller.
//!
//! Host drives and extra virtual disks share the free ports on the machine's SATA/AHCI controller
//! (`MAX_DRIVES`). Snapshots and Throwaway apply to the main disk only.

use crate::context::Context;
use crate::disk_image::backing::checked_chain;
use crate::disk_image::{disk_info, disk_size_gib};
use crate::disk_users::{self, But, is_same_file};
use crate::duplicate::{disk_in_use, disk_is_free};
use crate::failure::{Failure, Result};
use crate::library::{MAX_DISK_GIB, MIN_PLAIN_DISK_GIB};
use crate::machine::{ExtraDisk, Kind, MAX_DRIVES, Machine};
use crate::network_settings::other_machines;
use crate::tasks::{State, status};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SHUT_DOWN_FIRST: &str = "Shut the VM down first.";

/// Whether a machine's QEMU has an AHCI/SATA controller and drivers for extra virtual disks.
pub fn can_have_extra_disks(machine: &Machine) -> bool {
    machine.kind != Kind::Linux && !machine.android()
}

/// Whether a user can choose an ISO to mount as a DVD on this machine.
pub fn can_mount_iso(machine: &Machine) -> bool {
    machine.kind != Kind::Linux && !machine.android() && !machine.macos()
}

fn ensure_off(context: &Context, machine: &Machine) -> Result<()> {
    let found = status(context, machine);
    if found.state != State::Off || found.busy {
        return Err(Failure::new(SHUT_DOWN_FIRST));
    }
    Ok(())
}

fn ensure_ready_for_change(context: &Context, machine: &Machine, what: &str) -> Result<()> {
    if machine.installing {
        return Err(Failure(format!("{what} can be changed once the install finishes.")));
    }
    ensure_off(context, machine)
}

/// Sets the ISO file mounted as the guest's optical drive (`cd0`) while the machine is off.
pub fn mount_iso(context: &Context, machine: &mut Machine, path: &str) -> Result<()> {
    if !can_mount_iso(machine) {
        return Err(Failure::new("An ISO can only be mounted on a Windows or plain machine."));
    }
    ensure_ready_for_change(context, machine, "The ISO")?;
    let file = Path::new(path);
    if !file.is_absolute() {
        return Err(Failure(format!("{path} must be a full path on this PC.")));
    }
    if !file.is_file() {
        return Err(Failure(format!("{path} is not a file on this PC.")));
    }
    machine.iso = path.to_owned();
    machine.save(context)
}

fn ensure_slot_available(machine: &Machine) -> Result<()> {
    if !can_have_extra_disks(machine) {
        return Err(Failure::new("Virtual disks are not supported on this kind of machine."));
    }
    if machine.drives.len() + machine.extra_disks.len() >= MAX_DRIVES {
        return Err(Failure(format!("A machine can have {MAX_DRIVES} drives at most.")));
    }
    Ok(())
}

fn target_folder(context: &Context, machine: &Machine, folder: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = folder {
        if !dir.is_absolute() {
            return Err(Failure(format!("{} must be a full path on this PC.", dir.display())));
        }
        if !dir.is_dir() {
            return Err(Failure(format!("{} is not a folder on this PC.", dir.display())));
        }
        return Ok(dir.to_owned());
    }
    if !machine.disk_folder.is_empty() {
        return Ok(PathBuf::from(&machine.disk_folder));
    }
    Ok(machine.folder(context))
}

fn next_disk_path(machine: &Machine, folder: &Path) -> PathBuf {
    for number in 2u32.. {
        let candidate = folder.join(format!("disk-{number}.qcow2"));
        let text = candidate.to_string_lossy();
        let taken = candidate.exists()
            || machine.disk == text.as_ref()
            || machine.extra_disks.iter().any(|disk| disk.path == text.as_ref());
        if !taken {
            return candidate;
        }
    }
    unreachable!("unbounded range")
}

/// Creates a new standalone `qcow2` virtual disk and attaches it to the machine.
pub fn add_virtual_disk(
    context: &Context,
    machine: &mut Machine,
    gib: u32,
    folder: Option<&Path>,
) -> Result<ExtraDisk> {
    ensure_ready_for_change(context, machine, "Virtual disks")?;
    ensure_slot_available(machine)?;
    if !(MIN_PLAIN_DISK_GIB..=MAX_DISK_GIB).contains(&gib) {
        return Err(Failure(format!(
            "The disk size must be a whole number from {MIN_PLAIN_DISK_GIB} to {MAX_DISK_GIB} GiB."
        )));
    }
    let dir = target_folder(context, machine, folder)?;
    fs::create_dir_all(&dir)?;
    let path = next_disk_path(machine, &dir);
    let path_str = path.to_string_lossy().into_owned();
    let created = Command::new("qemu-img")
        .args(["create", "-q", "-f", "qcow2", &path_str, &format!("{gib}G")])
        .output()?;
    if !created.status.success() {
        let said = String::from_utf8_lossy(&created.stderr);
        return Err(Failure(format!("The virtual disk could not be made: {}", said.trim())));
    }
    let added = ExtraDisk { path: path_str, made: true };
    machine.extra_disks.push(added.clone());
    if let Err(failure) = machine.save(context) {
        machine.extra_disks.pop();
        let _ = fs::remove_file(&path);
        return Err(failure);
    }
    Ok(added)
}

/// Attaches an existing standalone `qcow2` virtual disk file to the machine.
pub fn attach_virtual_disk(context: &Context, machine: &mut Machine, path: &str) -> Result<ExtraDisk> {
    ensure_ready_for_change(context, machine, "Virtual disks")?;
    ensure_slot_available(machine)?;
    let file = Path::new(path);
    if !file.is_absolute() {
        return Err(Failure(format!("{path} must be a full path on this PC.")));
    }
    if !file.is_file() {
        return Err(Failure(format!("{path} is not a file on this PC.")));
    }
    if is_same_file(file, machine.disk.as_ref()) {
        return Err(Failure(format!("{path} is already this machine's main disk.")));
    }
    if machine.extra_disks.iter().any(|disk| is_same_file(file, disk.path.as_ref())) {
        return Err(Failure(format!("{path} is already attached to this machine.")));
    }
    disk_users::check_stands_by_itself(context, file)?;
    if let Some(other) = other_machines(context)
        .into_iter()
        .find(|other| other.disk == path || other.extra_disks.iter().any(|disk| disk.path == path))
    {
        return Err(Failure(format!("{path} is in use by {}, which is running.", other.name)));
    }
    let info = disk_info(path)?;
    if info["format"].as_str() != Some("qcow2") {
        return Err(Failure(format!("{path} must be a qcow2 virtual disk.")));
    }
    checked_chain(file, &[])?;
    let added = ExtraDisk::attached(path.to_owned());
    machine.extra_disks.push(added.clone());
    if let Err(failure) = machine.save(context) {
        machine.extra_disks.pop();
        return Err(failure);
    }
    Ok(added)
}

/// Detaches an extra virtual disk from the machine, optionally deleting its image file.
pub fn remove_virtual_disk(
    context: &Context,
    machine: &mut Machine,
    path: &str,
    delete_file: bool,
) -> Result<()> {
    ensure_off(context, machine)?;
    if !machine.extra_disks.iter().any(|disk| disk.path == path) {
        return Err(Failure(format!("{path} is not attached to this machine.")));
    }
    if delete_file && disk_in_use(path) {
        return Err(Failure::new("That disk is in use by a running VM."));
    }
    let mut after = machine.clone();
    after.extra_disks.retain(|disk| disk.path != path);
    if delete_file {
        disk_users::check_file(context, Path::new(path), But::After(&after))?;
    }
    after.save(context)?;
    *machine = after;
    if delete_file && Path::new(path).exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Grows an attached extra virtual disk (`qcow2`) to `new_gib` GiB while the VM is off.
pub fn grow_virtual_disk(context: &Context, machine: &Machine, path: &str, new_gib: u32) -> Result<()> {
    ensure_ready_for_change(context, machine, "Virtual disks")?;
    if !machine.extra_disks.iter().any(|disk| disk.path == path) {
        return Err(Failure(format!("{path} is not attached to this machine.")));
    }
    if new_gib > MAX_DISK_GIB {
        return Err(Failure(format!("The largest disk here is {MAX_DISK_GIB} GiB.")));
    }
    if !disk_is_free(path) {
        return Err(Failure::new("That disk is in use by a running VM."));
    }
    let size = disk_size_gib(path)?;
    if f64::from(new_gib) <= size {
        return Err(Failure(format!("That disk is already {size} GiB, and it can only grow.")));
    }
    let resized =
        Command::new("qemu-img").args(["resize", "-f", "qcow2", path, &format!("{new_gib}G")]).output()?;
    if !resized.status.success() {
        let said = String::from_utf8_lossy(&resized.stderr);
        return Err(Failure(format!("The virtual disk did not grow: {}", said.trim())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Drive;
    use crate::processes::stand_in::fake_process;
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};

    fn machine(context: &Context, id: &str) -> Machine {
        let disk = context.paths.machines.join(id).join("disk.qcow2");
        let vars = context.paths.machines.join(id).join("vars.fd");
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        let vm = Machine::new(id, id, &disk.to_string_lossy(), &vars.to_string_lossy());
        vm.save(context).unwrap();
        vm
    }

    fn run(context: &Context, vm: &Machine) {
        let qemu = context.paths.qemu.display().to_string();
        let drive = format!("file={},format=qcow2", vm.disk);
        let socket =
            format!("unix:{}/qmp.sock,server=on", context.paths.run_folder(slots::first()).display());
        fake_process(context, 70, &[&qemu, "-qmp", &socket, "-drive", &drive], &[], "");
    }

    #[test]
    fn mount_iso_checks_machine_kind_file_and_running_state() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let mut vm = machine(&context, "win");
        let iso = scratch.write("tools.iso", "disc");
        mount_iso(&context, &mut vm, iso.to_str().unwrap()).unwrap();
        assert_eq!(vm.iso, iso.to_str().unwrap());

        assert!(mount_iso(&context, &mut vm, "relative.iso").is_err());
        assert!(mount_iso(&context, &mut vm, scratch.path("missing.iso").to_str().unwrap()).is_err());
        assert!(mount_iso(&context, &mut vm, scratch.path("").to_str().unwrap()).is_err());

        run(&context, &vm);
        assert!(mount_iso(&context, &mut vm, iso.to_str().unwrap()).is_err());

        let mut ubuntu = Machine { kind: Kind::Linux, ..machine(&context, "ub") };
        assert!(mount_iso(&context, &mut ubuntu, iso.to_str().unwrap()).is_err());

        let mut android =
            Machine { kind: Kind::Plain, android_data: "/a.qcow2".into(), ..machine(&context, "and") };
        assert!(mount_iso(&context, &mut android, iso.to_str().unwrap()).is_err());

        let mut mac = Machine { kind: Kind::Plain, opencore: "/oc.qcow2".into(), ..machine(&context, "mac") };
        assert!(mount_iso(&context, &mut mac, iso.to_str().unwrap()).is_err());
    }

    #[test]
    fn add_grow_and_remove_virtual_disks_respect_limits_and_cleanup() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let mut vm = machine(&context, "win");

        assert!(add_virtual_disk(&context, &mut vm, 0, None).is_err());
        assert!(add_virtual_disk(&context, &mut vm, MAX_DISK_GIB + 1, None).is_err());

        let d1 = add_virtual_disk(&context, &mut vm, 1, None).unwrap();
        assert!(d1.path.ends_with("disk-2.qcow2"));
        assert!(Path::new(&d1.path).is_file());
        assert_eq!(disk_size_gib(&d1.path).unwrap(), 1.0);

        let custom = scratch.path("extra-folder");
        fs::create_dir_all(&custom).unwrap();
        let d2 = add_virtual_disk(&context, &mut vm, 1, Some(&custom)).unwrap();
        assert_eq!(Path::new(&d2.path).parent().unwrap(), custom);
        assert!(d2.path.ends_with("disk-2.qcow2"));

        vm.drives.push(Drive::new("host-drive"));
        assert!(add_virtual_disk(&context, &mut vm, 1, None).is_err(), "combined limit reached");
        vm.drives.clear();

        grow_virtual_disk(&context, &vm, &d1.path, 2).unwrap();
        assert_eq!(disk_size_gib(&d1.path).unwrap(), 2.0);
        assert!(grow_virtual_disk(&context, &vm, &d1.path, 2).is_err(), "cannot shrink or stay same");
        assert!(grow_virtual_disk(&context, &vm, &d1.path, 1).is_err());

        remove_virtual_disk(&context, &mut vm, &d2.path, false).unwrap();
        assert!(Path::new(&d2.path).exists(), "detach keeps file");

        attach_virtual_disk(&context, &mut vm, &d2.path).unwrap();
        assert!(attach_virtual_disk(&context, &mut vm, &d2.path).is_err(), "duplicate refused");
        let main_disk = vm.disk.clone();
        assert!(attach_virtual_disk(&context, &mut vm, &main_disk).is_err(), "main disk refused");
        fs::copy(&d2.path, &main_disk).unwrap();
        for (disk, name, why) in
            [(&main_disk, "main.qcow2", "main disk"), (&d2.path, "again.qcow2", "already")]
        {
            let link = scratch.path(name);
            std::os::unix::fs::symlink(disk, &link).unwrap();
            let refused = attach_virtual_disk(&context, &mut vm, link.to_str().unwrap()).unwrap_err().0;
            assert!(refused.contains(why), "by another name: {refused}");
        }

        remove_virtual_disk(&context, &mut vm, &d2.path, true).unwrap();
        assert!(!Path::new(&d2.path).exists(), "delete removes file");
        remove_virtual_disk(&context, &mut vm, &d1.path, true).unwrap();
        assert!(vm.extra_disks.is_empty());
    }

    #[test]
    fn attach_refuses_backing_chains_and_non_qcow2() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let mut vm = machine(&context, "win");

        let raw = scratch.write("raw.img", "raw");
        assert!(attach_virtual_disk(&context, &mut vm, raw.to_str().unwrap()).is_err());

        let base = scratch.path("base.qcow2");
        let child = scratch.path("child.qcow2");
        assert!(
            Command::new("qemu-img")
                .args(["create", "-q", "-f", "qcow2", base.to_str().unwrap(), "1G"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("qemu-img")
                .args([
                    "create",
                    "-q",
                    "-f",
                    "qcow2",
                    "-F",
                    "qcow2",
                    "-b",
                    base.to_str().unwrap(),
                    child.to_str().unwrap(),
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(attach_virtual_disk(&context, &mut vm, child.to_str().unwrap()).is_err());
    }

    #[test]
    fn machine_problems_validates_extra_disks() {
        let mut vm = Machine::new("win", "Win", "/m/disk.qcow2", "/m/vars.fd");
        vm.extra_disks.push(ExtraDisk::attached("/m/extra.qcow2".into()));
        assert!(vm.problems(28).is_empty());

        vm.extra_disks.push(ExtraDisk::attached("/m/extra.qcow2".into()));
        assert!(vm.problems(28).iter().any(|p| p.contains("attached twice")));

        vm.extra_disks = vec![ExtraDisk::attached("relative.qcow2".into())];
        assert!(vm.problems(28).iter().any(|p| p.contains("full path")));

        vm.extra_disks = vec![ExtraDisk::attached("/m/disk.qcow2".into())];
        assert!(vm.problems(28).iter().any(|p| p.contains("main disk")));

        vm.kind = Kind::Linux;
        assert!(vm.problems(28).iter().any(|p| p.contains("Extra virtual disks")));
    }
}
