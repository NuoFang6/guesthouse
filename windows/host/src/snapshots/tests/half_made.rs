//! The disk that a machine gets as a snapshot is taken, cut off while it was made. Up to 0.24 it was made in its
//! place, and the index could take the snapshot for a whole one.

use super::*;

/// A machine whose second snapshot was taken, with `held` for its new disk.
fn half_made(test: &str, held: &[u8]) -> (Machine, u64) {
    let m = machine(test);
    let fake = Fake::default();
    take(&m.disk, "one", 1, &fake).unwrap();
    write(&m.disk, "before");
    let id = take(&m.disk, "two", 2, &fake).unwrap();
    fs::write(&m.disk, held).unwrap();
    (m, id)
}

#[test]
fn it_is_made_again_on_the_snapshot_that_has_everything() {
    let (m, id) = half_made("half", b"");
    let fake = Fake::default();
    let kept = fs::read(snapshot_disk(&m.disk, id)).unwrap();
    assert_eq!(repair(&m.disk, &fake), Ok(true));
    assert_eq!(read(&m.disk).unwrap(), ["installed", "before"]);
    assert!(fs::read(snapshot_disk(&m.disk, id)).unwrap() == kept);
    assert_eq!(repair(&m.disk, &fake), Ok(false), "once is enough");
    delete(&m.disk, id, &fake).unwrap();
    assert_eq!(read(&m.disk).unwrap(), ["installed", "before"]);
}

/// The user may have tried to get rid of it. Its file is all that there is of the machine then.
#[test]
fn it_is_made_again_on_a_snapshot_that_was_deleted_too() {
    let (m, id) = half_made("half-deleted", b"");
    let mut index = load(&m.disk).unwrap();
    index.snapshots.iter_mut().find(|entry| entry.id == id).unwrap().hidden = true;
    save(&m.disk, &index).unwrap();
    assert_eq!(repair(&m.disk, &Fake::default()), Ok(true));
    assert_eq!(read(&m.disk).unwrap(), ["installed", "before"]);
}

#[test]
fn a_damaged_disk_with_anything_in_it_stays_as_it_is() {
    let held = [b'x'; 5000];
    let (m, _) = half_made("damaged", &held);
    assert_eq!(repair(&m.disk, &Fake::default()), Ok(false));
    assert!(fs::read(&m.disk).unwrap() == held);
    assert!(!new_disk(&m.disk).exists());
}

/// It may be a machine from an earlier run that has it open.
#[test]
fn a_disk_in_use_is_not_made_again() {
    let (m, _) = half_made("half-in-use", b"");
    let fake = Fake::default();
    fake.in_use.set(u32::MAX);
    assert_eq!(repair(&m.disk, &fake), Ok(false));
    assert_eq!(fs::read(&m.disk).unwrap(), b"");
}

/// What keeps the new disk from being made can keep the old one from its place.
#[test]
fn a_disk_that_could_not_go_back_at_once_goes_back_later() {
    /// Has something at the machine's place that can't be written over, and makes no disk.
    struct Blocked(Fake, PathBuf);
    impl Disks for Blocked {
        fn differencing(&self, _: &Path, _: &Path) -> Result<(), String> {
            fs::create_dir(&self.1).unwrap();
            Err("another program has it open".into())
        }
        fn merge_into_parent(&self, _: &Path) -> Result<(), String> {
            unreachable!()
        }
        fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
            self.0.knows(child, parent)
        }
        fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
            self.0.names(child, parent)
        }
        fn know_again(&self, child: &Path, parent: &Path) -> Result<(), String> {
            self.0.know_again(child, parent)
        }
        fn names_no_parent(&self, disk: &Path) -> Result<(), String> {
            self.0.names_no_parent(disk)
        }
        fn knows_its_parent(&self, child: &Path) -> Result<bool, String> {
            self.0.knows_its_parent(child)
        }
        fn is_unreadable(&self, disk: &Path) -> bool {
            self.0.is_unreadable(disk)
        }
        fn is_damaged(&self, disk: &Path) -> bool {
            self.0.is_damaged(disk)
        }
        fn set_parent(&self, _: &Path, _: &Path) -> Result<(), String> {
            unreachable!()
        }
        fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
            self.0.parent_of(child)
        }
        fn copy_secret(&self, _: &Path, _: &Path) -> Result<(), String> {
            unreachable!()
        }
    }
    let m = machine("blocked");
    write(&m.disk, "mine");
    take(&m.disk, "one", 1, &Blocked(Fake::default(), m.disk.clone())).unwrap_err();
    fs::remove_dir(&m.disk).unwrap();
    assert_eq!(repair(&m.disk, &Fake::default()), Ok(false));
    assert_eq!(read(&m.disk).unwrap(), ["installed", "mine"]);
    assert_eq!(fs::read_to_string(state_file(&m.disk)).unwrap(), "tpm 1");
    assert!(list(&m.disk).unwrap().is_empty());
    let one = snapshot_disk(&m.disk, 1);
    assert!(!one.exists() && !state_file(&one).exists() && !Record::path(&one).exists());
}

/// The same on real disks, as Windows leaves them.
#[cfg(windows)]
mod real {
    use super::super::cut_off::real::{at, first_entry, number, open, put, write_block};
    use super::*;
    use crate::windows::RealDisks;

    fn taken(test: &str) -> (Machine, u64) {
        let root = std::env::temp_dir().join(format!("gh-real-half-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let m = Machine { disk: root.join("win.vhdx"), root };
        guesthouse_hcs::disk::create_vhdx(&m.disk, 1 << 30).unwrap();
        let id = take(&m.disk, "one", 1, &RealDisks).unwrap();
        (m, id)
    }

    #[test]
    fn it_is_made_again_however_far_windows_came() {
        let (m, id) = taken("again");
        let whole = fs::read(&m.disk).unwrap();
        let kept = fs::read(snapshot_disk(&m.disk, id)).unwrap();
        // The file, its length, and then its first parts, but not yet its list of regions.
        let mut started = vec![0; whole.len()];
        started[..64 << 10].copy_from_slice(&whole[..64 << 10]);
        for held in [vec![], vec![0; whole.len()], whole[..whole.len() / 2].to_vec(), started] {
            fs::write(&m.disk, &held).unwrap();
            assert!(RealDisks.is_damaged(&m.disk), "{} bytes", held.len());
            assert_eq!(repair(&m.disk, &RealDisks), Ok(true), "{} bytes", held.len());
            assert_eq!(RealDisks.knows_its_parent(&m.disk), Ok(true));
            assert!(fs::read(snapshot_disk(&m.disk, id)).unwrap() == kept);
        }
    }

    /// Its list of blocks says that something was written, though the block itself is cut off.
    #[test]
    fn a_damaged_one_that_was_written_to_stays_as_it_is() {
        let (m, _) = taken("written");
        let length = fs::metadata(&m.disk).unwrap().len();
        write_block(&m.disk, 0x33);
        let file = open(&m.disk);
        assert_ne!(number(&at(&file, first_entry(&file), 8)), 0);
        file.set_len(length).unwrap();
        for header in [64 << 10, 128 << 10] {
            put(&file, header, &[0; 4096]);
        }
        drop(file);
        let held = fs::read(&m.disk).unwrap();
        assert!(RealDisks.is_damaged(&m.disk));
        assert_eq!(repair(&m.disk, &RealDisks), Ok(false));
        assert!(fs::read(&m.disk).unwrap() == held);
    }
}
