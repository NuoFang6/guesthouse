//! No disk is given to Windows before the snapshots' code has looked at that disk and at each that it's made on.

use super::*;
use std::cell::RefCell;
use std::collections::BTreeSet;

/// Insists on that. One is for one piece of work, as whatever runs the machine may write to its disk after it.
pub(super) struct Held<D> {
    disks: D,
    looked_at: RefCell<BTreeSet<PathBuf>>,
}

impl<D: std::ops::Deref<Target: Disks>> Held<D> {
    pub(super) fn new(disks: D) -> Self {
        Held { disks, looked_at: RefCell::default() }
    }

    fn is_opened(&self, disk: &Path) {
        let mut next = Some(disk.to_owned());
        while let Some(disk) = next {
            let is_known = self.looked_at.borrow().contains(&disk);
            assert!(is_known, "Windows opens {}, and nobody has looked at what it names", disk.display());
            next = self.disks.parent_of(&disk).ok();
        }
    }

    fn look_at(&self, disk: &Path, told: Result<(), String>) -> Result<(), String> {
        told.inspect(|()| _ = self.looked_at.borrow_mut().insert(disk.to_owned()))
    }
}

impl<D: std::ops::Deref<Target: Disks>> Disks for Held<D> {
    fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String> {
        self.is_opened(parent);
        self.disks.differencing(child, parent)
    }

    fn merge_into_parent(&self, child: &Path) -> Result<(), String> {
        self.is_opened(child);
        let parent = self.disks.parent_of(child)?;
        self.disks.merge_into_parent(child)?;
        // The one takes the other's place then.
        self.looked_at.borrow_mut().retain(|disk| disk != child && *disk != parent);
        Ok(())
    }

    fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        self.disks.knows(child, parent)
    }

    fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        self.disks.names(child, parent)
    }

    fn know_again(&self, child: &Path, parent: &Path) -> Result<(), String> {
        self.disks.know_again(child, parent)
    }

    fn knows_its_parent(&self, child: &Path) -> Result<bool, String> {
        self.is_opened(child);
        self.disks.knows_its_parent(child)
    }

    fn is_unreadable(&self, disk: &Path) -> bool {
        self.disks.is_unreadable(disk)
    }

    fn is_damaged(&self, disk: &Path) -> bool {
        self.is_opened(disk);
        self.disks.is_damaged(disk)
    }

    fn set_parent(&self, child: &Path, parent: &Path) -> Result<(), String> {
        self.look_at(child, self.disks.set_parent(child, parent))
    }

    fn names_no_parent(&self, disk: &Path) -> Result<(), String> {
        self.look_at(disk, self.disks.names_no_parent(disk))
    }

    fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
        self.is_opened(child);
        self.disks.parent_of(child)
    }

    fn copy_secret(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.disks.copy_secret(from, to)
    }
}

#[test]
#[should_panic(expected = "nobody has looked at what it names")]
fn a_disk_that_nobody_looked_at_is_seen() {
    let m = machine("held-not");
    let one = take(&m.disk, "one", 1, &Fake::default()).unwrap();
    let fake = Fake::default();
    let held = Held::new(&fake);
    // The one below it isn't.
    held.set_parent(&m.disk, &snapshot_disk(&m.disk, one)).unwrap();
    let _ = held.parent_of(&m.disk);
}

#[test]
fn a_machine_is_moved_with_all_its_disks_looked_at() {
    let m = machine("held-moved");
    let fake = Fake::default();
    for (back_to, taken) in [(None, 1), (None, 2), (Some(1), 3)] {
        if let Some(id) = back_to {
            revert(&m.disk, id, &fake).unwrap();
        }
        take(&m.disk, "", taken, &fake).unwrap();
        write(&m.disk, &format!("after {taken}"));
    }
    let moved = m.root.with_file_name(format!("{}-to", m.root.file_name().unwrap().to_string_lossy()));
    let _ = fs::remove_dir_all(&moved);
    copy_all(&m.root, &moved);
    relocate(&m.disk, &moved.join("win.vhdx"), &Held::new(&fake)).unwrap();
    assert_eq!(read(&moved.join("win.vhdx")), read(&m.disk));
    fs::remove_dir_all(&moved).unwrap();
}
