//! More of what removing a machine does.

use crate::library::{delete, remove_entry};
use crate::machine::Machine;
use crate::testing::{Scratch, scratch_context};
use std::fs;
use std::process;

#[test]
fn a_disk_that_a_vm_outside_the_app_has_open_is_not_deleted() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let folder = context.paths.machines.join("held");
    fs::create_dir_all(&folder).unwrap();
    let disk = folder.join("disk.qcow2");
    let made = std::process::Command::new("qemu-img")
        .args(["create", "-q", "-f", "qcow2"])
        .arg(&disk)
        .arg("1M")
        .status()
        .unwrap();
    assert!(made.success());
    fs::write(folder.join("vars.fd"), "v").unwrap();
    let held =
        Machine::new("held", "Held", &disk.to_string_lossy(), &folder.join("vars.fd").to_string_lossy());
    held.save(&context).unwrap();
    let mut holder = std::process::Command::new("qemu-io")
        .args(["-f", "qcow2", "-c", "sleep 20000"])
        .arg(&disk)
        .stdout(process::Stdio::null())
        .stderr(process::Stdio::inherit())
        .spawn()
        .unwrap();
    // Looking at the disk meanwhile would take the lock from it, so it is only given time.
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(holder.try_wait().unwrap().is_none(), "the holder took the disk");
    let refused = delete(&context, &held);
    let _ = holder.kill();
    let _ = holder.wait();
    let said = refused.unwrap_err().0;
    assert!(said.contains("in use by a VM"), "{said}");
    assert!(disk.exists());
    delete(&context, &held).unwrap();
    assert!(!folder.exists());
}

#[test]
fn a_new_machine_with_a_removed_ones_id_has_none_of_its_usb_aliases() {
    use crate::usb::alias::{aliases, save_alias};
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.usb_devices = scratch.path("usb");
    for (field, value) in [
        ("busnum", "1"),
        ("devnum", "7"),
        ("idVendor", "abcd"),
        ("idProduct", "0001"),
        ("serial", "unit-0042"),
    ] {
        scratch.write(&format!("usb/1-1/{field}"), value);
    }
    let device = crate::usb::usb_devices(&context).pop().unwrap();
    let alias = |machine: &Machine| {
        aliases(&context, machine, std::slice::from_ref(&device))[&device.qemu_id()].text.clone()
    };
    // One owns its files, so it is deleted, and the other's are elsewhere, so only its entry goes.
    let folder = context.paths.machines.join("owned");
    fs::create_dir_all(&folder).unwrap();
    let (disk, vars) = (folder.join("disk.qcow2"), folder.join("vars.fd"));
    fs::write(&disk, "d").unwrap();
    fs::write(&vars, "v").unwrap();
    let owned = Machine::new("owned", "Owned", &disk.to_string_lossy(), &vars.to_string_lossy());
    let elsewhere = Machine::new("far", "Far", "/elsewhere/disk.qcow2", "/elsewhere/vars.fd");
    type Removal = fn(&crate::context::Context, &Machine) -> crate::Result<()>;
    let removals: [(&Machine, Removal); 2] = [(&owned, delete), (&elsewhere, remove_entry)];
    for (machine, remove) in removals {
        machine.save(&context).unwrap();
        save_alias(&context, machine, &device, "Desk sensor", true).unwrap();
        assert_eq!(alias(machine), "Desk sensor");
        remove(&context, machine).unwrap();
        assert!(!machine.folder(&context).exists());
        assert_eq!(alias(machine), "", "{} took its aliases with it", machine.id);
    }
}
