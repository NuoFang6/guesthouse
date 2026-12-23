// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The same guest on VHDX files, which Windows makes before and reads after.

use super::*;
use crate::storage::vhdx_by_windows::{New, make, read_by_windows, written_by_windows};

#[test]
fn linux_copies_a_vhdx_to_one_that_is_made_on_a_snapshot() {
    let (Ok(()), Some(kernel)) = (WhpPartition::available(), kernel()) else {
        eprintln!("skipped: no hypervisor, or no kernel to boot");
        return;
    };
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let file = |name: &str| folder.path().join(name);
    let (from, snapshot, to) = (file("from.vhdx"), file("snapshot.vhdx"), file("to.vhdx"));
    let old = vec![0xa5; DISK];
    written_by_windows(&from, &disk_contents(), New { block: 1 << 20, sector: 512, ..New::default() });
    written_by_windows(&snapshot, &old, New { block: 2 << 20, sector: 512, ..New::default() });
    make(&to, &New { parent: Some(&snapshot), ..New::default() });
    let before = [&from, &snapshot].map(|path| std::fs::read(path).unwrap());

    // Neither half ends with a block, so each program has a part of one to write.
    const HALF: usize = DISK / 2 + 0x7_3000;
    let first = initrd(copy_and(0..HALF, RESTART));
    let second = initrd(copy_and(HALF..DISK, POWER_OFF));
    std::fs::write(file("initrd"), first).unwrap();
    let disk = |path: &Path, controller| DiskSpec {
        controller: Some(controller),
        ..DiskSpec::from_path(path.into())
    };
    let cfg = MachineConfig {
        cpus: 2,
        no_net: true,
        memory_mb: 512,
        kernel: Some(kernel),
        initrd: Some(file("initrd")),
        append: Some("console=ttyS0 earlyprintk=serial,ttyS0 panic=-1".into()),
        disks: vec![disk(&from, DiskController::Virtio), disk(&to, DiskController::Nvme)],
        disk_cow: DiskCowMode::Off,
        console_log: Some(file("console.log")),
        tpm_builtin: true,
        ..MachineConfig::default()
    };
    let machine = WindowsMachine::new(&cfg).unwrap();
    // Some seconds, or minutes on a PC that is busy with something else.
    end_after(&machine, Duration::from_secs(300));
    std::fs::write(file("initrd"), second).unwrap();
    let end = machine.run();
    drop(machine);
    let log = String::from_utf8_lossy(&std::fs::read(file("console.log")).unwrap()).into_owned();
    assert_eq!(end, ExitReason::PowerOff, "{log}");
    assert_eq!(log.matches(GREETING.trim_end()).count(), 2, "{log}");
    assert!(!log.contains("I/O error"), "{log}");
    assert!(read_by_windows(&to) == disk_contents(), "the copy differs\n{log}");
    let after = [&from, &snapshot].map(|path| std::fs::read(path).unwrap());
    assert!(before == after, "a disk that was only read has changed");
}
