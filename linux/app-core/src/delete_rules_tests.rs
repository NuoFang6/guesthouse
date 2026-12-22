//! What this app never deletes: a disk of the user's, whatever it is called and wherever it is, and one that
//! any machine still needs.

use crate::actions::Task;
use crate::context::Context;
use crate::disk_image::backing::BackingFile;
use crate::extra_disks::{add_virtual_disk, attach_virtual_disk, remove_virtual_disk};
use crate::library::{self, make_disk};
use crate::machine::{ExtraDisk, Machine, load};
use crate::testing::{Scratch, scratch_context};
use crate::vm_host::stand_in::RecordingHost;
use std::fs;
use std::path::{Path, PathBuf};

const MIB: usize = 1 << 20;

/// A machine with a disk, which has `change` in its settings.
fn machine(context: &Context, id: &str, change: impl FnOnce(&mut Machine)) -> Machine {
    let folder = context.paths.machines.join(id);
    let file = |name: &str| folder.join(name).display().to_string();
    let mut machine = Machine::new(id, &id.to_uppercase(), &file("disk.qcow2"), &file("vars.fd"));
    change(&mut machine);
    machine.save(context).unwrap();
    make_disk(context, &machine, 1).unwrap();
    machine
}

/// A file of the user's own, as large as a disk may be.
fn theirs(path: &Path) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![9; MIB]).unwrap();
    path.to_owned()
}

fn deleted(context: &Context, id: &str) -> String {
    library::delete(context, &load(context, id).unwrap())
        .map_or_else(|refused| refused.0, |()| "deleted".to_owned())
}

/// The machine is not deleted, for this file of the user's alone, which then goes.
fn refused_by(context: &Context, made: &str, theirs: &Path) {
    let said = deleted(context, "vm");
    assert!(said.contains(&format!("in it: {}. Move", theirs.display())), "{said}");
    assert!(theirs.exists() && Path::new(made).exists());
    fs::remove_file(theirs).unwrap();
}

/// Attached or taken off again, by any name, and in a folder of theirs in there.
#[test]
fn a_machine_with_a_disk_of_the_users_in_its_folder_is_not_deleted() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let mut vm = machine(&context, "vm", |_| {});
    let made = add_virtual_disk(&context, &mut vm, 1, None).unwrap();
    let folder = vm.folder(&context);
    let attached = theirs(&folder.join("photos.bin"));
    let mut with = vm.clone();
    with.extra_disks.push(ExtraDisk::attached(attached.display().to_string()));
    with.save(&context).unwrap();
    refused_by(&context, &made.path, &attached);
    vm.save(&context).unwrap();
    let films = theirs(&folder.join("films/2026.img"));
    // Nor does it go with a copy, which has the disks of the machine.
    let host = RecordingHost::default();
    let mut task = Task::new(&context, &host, "duplicate", vm.clone());
    crate::duplicate::duplicate(&mut task, "Copy", false, false).unwrap();
    let copy = load(&context, "copy").unwrap();
    assert!(!copy.folder(&context).join("films/2026.img").exists());
    assert!(Path::new(&copy.extra_disks[0].path).exists());
    assert_eq!(deleted(&context, "copy"), "deleted");
    refused_by(&context, &made.path, &films);
    // Of any name, and in a folder of Guesthouse's that is not only its own.
    for name in ["photos.bin", "snapshots/mine", "system-drive/mine.fd"] {
        refused_by(&context, &made.path, &theirs(&folder.join(name)));
    }
    assert_eq!(deleted(&context, "vm"), "deleted");
    assert!(!Path::new(&made.path).exists());
}

#[test]
fn a_machine_whose_files_another_one_needs_is_not_deleted() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let vm = machine(&context, "vm", |_| {});
    // A disk of another machine is built on this one's.
    let base = BackingFile { path: vm.disk.clone(), format: "qcow2".into() };
    let other = machine(&context, "other", |other| other.backing_files = vec![base]);
    assert!(deleted(&context, "vm").contains("OTHER needs "));
    // It is one of another machine's, whose settings this PC can't start it by.
    let extra_disks = vec![ExtraDisk::attached(vm.disk.clone())];
    let settings = Machine { backing_files: Vec::new(), extra_disks, ..other.clone() };
    let mut settings = serde_json::to_value(settings).unwrap();
    settings["refresh_hz"] = 1.into();
    let file = other.folder(&context).join("machine.json");
    fs::write(&file, settings.to_string()).unwrap();
    assert!(load(&context, "other").is_err());
    assert!(deleted(&context, "vm").contains("OTHER needs "));
    // Settings nobody can read may need any file.
    fs::write(&file, "{").unwrap();
    assert!(deleted(&context, "vm").contains("other/machine.json can't be read"));
    assert!(Path::new(&vm.disk).exists());
    Machine { backing_files: Vec::new(), ..other }.save(&context).unwrap();
    assert_eq!(deleted(&context, "vm"), "deleted");
}

/// What another machine's disk is built on, and what is a part of a machine and no disk by itself.
#[test]
fn a_disk_something_is_left_to_need_is_not_deleted_as_an_extra_one() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let mut vm = machine(&context, "vm", |_| {});
    let base = add_virtual_disk(&context, &mut vm, 1, Some(scratch.root())).unwrap().path;
    let backing = BackingFile { path: base.clone(), format: "qcow2".into() };
    let mut built = machine(&context, "other", |other| other.backing_files = vec![backing]);
    let said = remove_virtual_disk(&context, &mut vm, &base, true).unwrap_err().0;
    assert!(
        said.contains("OTHER needs ") && Path::new(&base).exists() && vm.extra_disks.len() == 1,
        "{said}"
    );
    remove_virtual_disk(&context, &mut vm, &base, false).unwrap();
    // The other's own disk is built on it, so it can't be one beside it, and if it is one it stays.
    let said = attach_virtual_disk(&context, &mut built, &base).unwrap_err().0;
    assert!(said.contains("is a part of OTHER"), "{said}");
    built.extra_disks = vec![ExtraDisk::attached(base.clone())];
    built.save(&context).unwrap();
    let said = remove_virtual_disk(&context, &mut built, &base, true).unwrap_err().0;
    assert!(said.contains("OTHER needs ") && Path::new(&base).exists(), "{said}");
    // Nor any other part of a machine, by whatever name.
    let kept = theirs(&vm.folder(&context).join("snapshots/guesthouse-1.fd"));
    let link = scratch.path("snapshot.qcow2");
    fs::hard_link(&kept, &link).unwrap();
    for part in [&built.vars, link.to_str().unwrap()] {
        let said = attach_virtual_disk(&context, &mut vm, part).unwrap_err().0;
        assert!(said.contains("is a part of "), "{said}");
    }
    // Nor anything while nobody can say what is.
    fs::create_dir_all(context.paths.machines.join("broken")).unwrap();
    fs::write(context.paths.machines.join("broken/machine.json"), "{").unwrap();
    let said = attach_virtual_disk(&context, &mut vm, &base).unwrap_err().0;
    assert!(said.contains("broken/machine.json can't be read"), "{said}");
}

/// Its disk was on a drive that is gone, and with the entry only what is Guesthouse's own goes.
#[test]
fn an_entry_that_goes_leaves_a_disk_of_the_users_in_its_folder() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let gone = scratch.path("not plugged in/vm");
    fs::create_dir_all(&gone).unwrap();
    let vm = machine(&context, "vm", |vm| {
        vm.disk = gone.join("disk.qcow2").display().to_string();
        vm.disk_folder = gone.display().to_string();
    });
    fs::remove_dir_all(&gone).unwrap();
    let photos = theirs(&vm.folder(&context).join("photos.bin"));
    library::remove_entry(&context, &vm).unwrap();
    assert!(photos.exists() && load(&context, "vm").is_err());
    fs::remove_file(photos).unwrap();
    vm.save(&context).unwrap();
    library::remove_entry(&context, &vm).unwrap();
    assert!(!vm.folder(&context).exists());
}

/// All that an install, a report, a run, a crash and a drive of this PC can have left, each large.
#[test]
fn a_machine_with_only_what_guesthouse_put_in_its_folder_can_be_deleted() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let vm = machine(&context, "vm", |_| {});
    let folder = vm.folder(&context);
    let file = |name: &str| folder.join(name).display().to_string();
    for name in [
        "vars.fd",
        "thumbnail.png",
        "answer.iso",
        "answer-disc.new/nvidia/driver.exe",
        "boot/initrd",
        "seed/nvfwd-guest.tar",
        "test-report/dxdiag.txt",
        "throwaway/vars.fd",
        "gpu-cache/shaders",
        "intel-hardware-desktop-daemon.out",
        "virtio-scratch.img",
        "snapshots/guesthouse-0a1b2c3d.fd",
        "system-drive/c4a1d5f2-0b7e-4c36-9b52-6a0f8d1e2c33/vars.fd",
        "OVMF_CODE.fd",
        "boot.part/opencore.qcow2",
        "installer.part",
        "opencore.qcow2",
        "installer.img",
    ] {
        theirs(&folder.join(name));
    }
    let mac = Machine {
        kind: crate::machine::Kind::Plain,
        opencore: file("opencore.qcow2"),
        iso: file("installer.img"),
        ..vm.clone()
    };
    assert!(mac.macos());
    assert_eq!(crate::disk_users::others_in_folder(&context, &mac), [] as [PathBuf; 0]);
    let android = Machine { opencore: String::new(), android_data: file("opencore.qcow2"), ..mac };
    let others = crate::disk_users::others_in_folder(&context, &android);
    assert!(!others.contains(&folder.join("opencore.qcow2")), "{others:?}");
    for name in ["opencore.qcow2", "installer.img"] {
        fs::remove_file(folder.join(name)).unwrap();
    }
    assert_eq!(deleted(&context, "vm"), "deleted");
    assert!(!folder.exists());
}
