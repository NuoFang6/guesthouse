//! What the VMM's jail is told, against the VMM itself and what Windows says of the files.

use super::super::keeper::{MTU, NET_HELPER};
use super::*;
use crate::native_vmm::Use;
use guesthouse_vmm::MachineConfig;
use std::process::Command;

#[test]
fn the_network_is_started_as_the_vmm_would_do_it() {
    assert_eq!(NET_HELPER, guesthouse_vmm::virtio::NET_HELPER);
    assert_eq!(MTU, u32::from(MachineConfig::default().mtu));
}

#[test]
fn a_machine_has_ids_of_128_random_bits() {
    let ids: Vec<u128> = (0..64).map(|_| new_id().unwrap().0).collect();
    let (ever, always) = ids.iter().fold((0, !0), |(ever, always), id| (ever | id, always & id));
    assert_eq!((ever, always), (!0, 0), "a bit that is the same in all of them");
}

/// Its disk goes on being let to it, and a snapshot's that it has left isn't any more.
#[test]
fn a_disk_that_is_set_aside_is_closed_to_the_machine() {
    let folder = Folder::new("aside");
    let [disk, snapshot] = ["m.vhdx", "m.snapshot.vhdx"].map(|name| folder.path(name));
    for file in [&disk, &snapshot] {
        fs::write(file, "").unwrap();
    }
    let id = new_id().unwrap();
    let let_in = |files: &[(PathBuf, Use)], set_aside: &[PathBuf]| {
        let Keeper::Jail { jail, .. } = Keeper::of(id).with(files, set_aside).unwrap() else { panic!() };
        jail.let_in().unwrap();
    };
    let container = Keeper::of(id).container().unwrap().unwrap();
    let is_let_at = |file: &Path| {
        let list = Command::new("icacls").arg(file).output().unwrap().stdout;
        String::from_utf8_lossy(&list).contains(&container)
    };
    let_in(&[(disk.clone(), Use::Changes), (snapshot.clone(), Use::Reads)], &[]);
    assert!(is_let_at(&disk) && is_let_at(&snapshot));
    let_in(&[(disk.clone(), Use::Changes)], std::slice::from_ref(&snapshot));
    assert!(is_let_at(&disk) && !is_let_at(&snapshot));
}
