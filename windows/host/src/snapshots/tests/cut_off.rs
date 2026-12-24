//! A merge that a power cut ended while the deleted snapshot's disk had a new identity already and the machine's
//! disk still named the one before. Windows does that twice in each merge, at the start, when all that the
//! machine wrote is still in its own disk, and at the end, when it's only in the snapshot's.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq)]
enum When {
    Start,
    End,
}

/// A machine that wrote `new` after its second snapshot, whose merge into that one was cut off.
fn cut_off(test: &str, when: When) -> (Machine, u64, PathBuf) {
    let m = machine(test);
    let fake = Fake::default();
    let first = take(&m.disk, "one", 1, &fake).unwrap();
    let second = take(&m.disk, "two", 2, &fake).unwrap();
    write(&m.disk, "new");
    hide(&m.disk, second);
    let into = snapshot_disk(&m.disk, second);
    let mut disk = read_file(&m.disk).unwrap();
    let mut parent = read_file(&into).unwrap();
    parent["gen"] = json!(77);
    if when == When::End {
        parent["data"] = disk["data"].take();
        disk["data"] = json!([]);
    }
    fs::write(&m.disk, disk.to_string()).unwrap();
    fs::write(&into, parent.to_string()).unwrap();
    assert!(read(&m.disk).is_err(), "{when:?}: it doesn't open");
    (m, first, into)
}

/// As `delete` writes it down before it merges.
fn hide(disk: &Path, id: u64) {
    let mut index = load(disk).unwrap();
    index.snapshots.iter_mut().find(|entry| entry.id == id).unwrap().hidden = true;
    save(disk, &index).unwrap();
}

#[test]
fn the_disk_opens_again_with_all_in_it_and_the_merge_goes_on() {
    for when in [When::Start, When::End] {
        let (m, first, into) = cut_off("cut-off", when);
        let fake = Fake::default();
        assert_eq!(repair(&m.disk, &fake), Ok(true));
        assert_eq!(read(&m.disk).unwrap(), ["installed", "new"], "{when:?}");
        assert_eq!(repair(&m.disk, &fake), Ok(false), "once is enough");

        delete(&m.disk, first, &fake).unwrap();
        assert_eq!(read(&m.disk).unwrap(), ["installed", "new"], "{when:?}");
        assert!(!into.exists() && !made_on_another(&m.disk).unwrap());
    }
}

#[test]
fn going_back_takes_nothing_away_that_could_not_be_read() {
    for when in [When::Start, When::End] {
        let (m, first, into) = cut_off("cut-off-back", when);
        let fake = Fake::default();
        let before = (fs::read(&m.disk).unwrap(), fs::read(&into).unwrap());
        let untouched = |said: String| {
            assert!(
                said.contains(m.disk.to_str().unwrap()) && said.contains(into.to_str().unwrap()),
                "{said}"
            );
            assert!((fs::read(&m.disk).unwrap(), fs::read(&into).unwrap()) == before, "{when:?}");
        };
        // The disk can't be told its parent, or can't be opened at all.
        fake.fail_next.set(true);
        untouched(revert(&m.disk, first, &fake).unwrap_err());
        fake.in_use.set(u32::MAX);
        untouched(revert(&m.disk, first, &fake).unwrap_err());
        fake.in_use.set(0);

        // Put right only now, so whoever asked may not have wanted to lose it.
        let said = revert(&m.disk, first, &fake).unwrap_err();
        assert!(said.contains("nothing is lost"), "{said}");
        assert_eq!(read(&m.disk).unwrap(), ["installed", "new"], "{when:?}");
        revert(&m.disk, first, &fake).unwrap();
        assert_eq!(read(&m.disk).unwrap(), ["installed"], "asked for again, with a disk that opens");
        assert!(!into.exists());
    }
}

/// A virus scanner or a backup may have a file open for a moment.
#[test]
fn a_disk_that_was_in_use_only_a_moment_ago_is_not_given_up() {
    for when in [When::Start, When::End] {
        for calls in 1..=3 {
            let (m, first, into) = cut_off("cut-off-moment", when);
            let fake = Fake::default();
            fake.in_use.set(calls);
            revert(&m.disk, first, &fake).unwrap_err();
            assert!(into.exists(), "{when:?}, in use for {calls}");
            fake.in_use.set(0);
            repair(&m.disk, &fake).unwrap();
            assert_eq!(read(&m.disk).unwrap(), ["installed", "new"], "{when:?}, in use for {calls}");
        }
    }
}

#[test]
fn a_machine_whose_two_files_were_moved_away_can_go_back() {
    let (m, first, into) = cut_off("cut-off-moved", When::End);
    fs::rename(&m.disk, m.root.join("kept.vhdx")).unwrap();
    // With only the one moved, the other would be deleted, and it's the one with the data.
    revert(&m.disk, first, &Fake::default()).unwrap_err();
    assert!(into.exists());
    fs::rename(&into, m.root.join("kept 2.vhdx")).unwrap();
    revert(&m.disk, first, &Fake::default()).unwrap();
    assert_eq!(read(&m.disk).unwrap(), ["installed"]);
}

/// An older version may have merged into another snapshot than its index says, and been cut off there. Told the one
/// that the index says, the machine would start with what is in neither.
#[test]
fn a_disk_that_names_another_snapshot_is_not_told_the_wrong_one() {
    let (m, first, into) = cut_off("cut-off-elsewhere", When::Start);
    let other = snapshot_disk(&m.disk, first);
    let mut disk = read_file(&m.disk).unwrap();
    disk["parent"] = json!(other.to_str().unwrap());
    fs::write(&m.disk, disk.to_string()).unwrap();
    let mut changed = read_file(&other).unwrap();
    changed["gen"] = json!(55);
    fs::write(&other, changed.to_string()).unwrap();
    let all = || [&m.disk, &into, &other].map(|file| fs::read(file).unwrap());
    let before = all();
    assert_eq!(repair(&m.disk, &Fake::default()), Ok(false));
    revert(&m.disk, first, &Fake::default()).unwrap_err();
    assert!(all() == before);
}

/// A machine from an earlier run may still have the disk open, and is ended only after this.
#[test]
fn a_disk_that_is_in_use_does_not_keep_the_machine_from_starting() {
    let (m, ..) = cut_off("cut-off-in-use", When::Start);
    let fake = Fake::default();
    fake.in_use.set(u32::MAX);
    assert_eq!(repair(&m.disk, &fake), Ok(false));
}

/// A disk that isn't being merged is only asked what it's made on and whether it's damaged.
#[test]
fn no_other_disk_is_changed() {
    struct Asked;
    impl Disks for Asked {
        fn differencing(&self, _: &Path, _: &Path) -> Result<(), String> {
            unreachable!()
        }
        fn merge_into_parent(&self, _: &Path) -> Result<(), String> {
            unreachable!()
        }
        fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
            Fake::default().knows(child, parent)
        }
        fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
            Fake::default().names(child, parent)
        }
        fn know_again(&self, _: &Path, _: &Path) -> Result<(), String> {
            unreachable!()
        }
        fn names_no_parent(&self, disk: &Path) -> Result<(), String> {
            Fake::default().names_no_parent(disk)
        }
        fn knows_its_parent(&self, _: &Path) -> Result<bool, String> {
            unreachable!()
        }
        fn is_unreadable(&self, disk: &Path) -> bool {
            Fake::default().is_unreadable(disk)
        }
        fn is_damaged(&self, disk: &Path) -> bool {
            Fake::default().is_damaged(disk)
        }
        fn set_parent(&self, child: &Path, parent: &Path) -> Result<(), String> {
            // It's told only what it says already.
            assert_eq!((self.names(child, parent), self.knows(child, parent)), (Ok(true), Ok(true)));
            Ok(())
        }
        fn parent_of(&self, _: &Path) -> Result<PathBuf, String> {
            unreachable!()
        }
        fn copy_secret(&self, _: &Path, _: &Path) -> Result<(), String> {
            unreachable!()
        }
    }
    let m = machine("cut-off-others");
    let fake = Fake::default();
    assert_eq!(repair(&m.disk, &Asked), Ok(false), "without a snapshot");
    let first = take(&m.disk, "one", 1, &fake).unwrap();
    assert_eq!(repair(&m.disk, &Asked), Ok(false), "on a snapshot that is there for the user");
    take(&m.disk, "two", 2, &fake).unwrap();
    revert(&m.disk, first, &fake).unwrap();
    delete(&m.disk, first, &fake).unwrap();
    assert_eq!(repair(&m.disk, &Asked), Ok(false), "on a deleted one that another is made on too");
}

/// The same on real disks through virtdisk, with a block written into the files, as attaching a disk to write to
/// it needs elevation.
#[cfg(windows)]
pub(super) mod real {
    use super::*;
    use crate::windows::RealDisks;
    use guesthouse_hcs::disk::create_vhdx;
    use std::os::windows::fs::FileExt;

    const KIB: u64 = 1 << 10;
    pub(in super::super) const MIB: u64 = 1 << 20;
    /// The size of a block of a disk that's made on another.
    pub(in super::super) const BLOCK: usize = 2 << 20;
    /// What an entry in the list of blocks says of one that is all there.
    pub(in super::super) const THERE: u64 = 6;
    /// The list of blocks, as the list of a VHDX's regions names it.
    const BLOCKS: [u8; 16] = 0x6677_c22d_23f6_0042_9d64_115e_9bfd_4a08_u128.to_be_bytes();

    pub(in super::super) fn open(path: &Path) -> File {
        File::options().read(true).write(true).open(path).unwrap()
    }

    pub(in super::super) fn at(file: &File, place: u64, length: usize) -> Vec<u8> {
        let mut bytes = vec![0; length];
        let mut done = 0;
        while done < length {
            done += file.seek_read(&mut bytes[done..], place + done as u64).unwrap();
        }
        bytes
    }

    pub(in super::super) fn put(file: &File, place: u64, bytes: &[u8]) {
        assert_eq!(file.seek_write(bytes, place).unwrap(), bytes.len());
    }

    pub(in super::super) fn number(bytes: &[u8]) -> u64 {
        u64::from_le_bytes(bytes[..8].try_into().unwrap())
    }

    /// CRC-32C, which a VHDX has over its headers.
    fn checksum(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(!0, |sum, byte| {
            (0..8)
                .fold(sum ^ u32::from(*byte), |sum, _| (sum >> 1) ^ (0x82f6_3b78 & (sum & 1).wrapping_neg()))
        })
    }

    /// Gives the disk another identity, in both of its headers.
    pub(in super::super) fn give_identity(path: &Path, identity: u8) {
        let file = open(path);
        for place in [64 * KIB, 128 * KIB] {
            let mut header = at(&file, place, 4096);
            header[32..48].fill(identity);
            header[4..8].fill(0);
            let sum = checksum(&header);
            header[4..8].copy_from_slice(&sum.to_le_bytes());
            put(&file, place, &header);
        }
    }

    /// Where the entry of the disk's first block is.
    pub(in super::super) fn first_entry(file: &File) -> u64 {
        let regions = at(file, 192 * KIB, 4096);
        let blocks = regions[16..].chunks(32).find(|entry| entry[..16] == BLOCKS).unwrap();
        number(&blocks[16..])
    }

    pub(in super::super) fn write_block(path: &Path, with: u8) {
        let file = open(path);
        let end = file.metadata().unwrap().len().next_multiple_of(MIB);
        put(&file, end, &vec![with; BLOCK]);
        put(&file, first_entry(&file), &(end | THERE).to_le_bytes());
    }

    fn has_block(path: &Path, with: u8) -> bool {
        let file = open(path);
        let entry = number(&at(&file, first_entry(&file), 8));
        entry & 7 == THERE && at(&file, entry & !(MIB - 1), BLOCK).iter().all(|byte| *byte == with)
    }

    /// A machine on its second snapshot, which is deleted and not merged yet. Its disk has a block of its own.
    fn before_a_merge(test: &str) -> (Machine, u64, PathBuf) {
        let root = std::env::temp_dir().join(format!("gh-real-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let m = Machine { disk: root.join("win.vhdx"), root };
        create_vhdx(&m.disk, 1 << 30).unwrap();
        let first = take(&m.disk, "one", 1, &RealDisks).unwrap();
        let second = take(&m.disk, "two", 2, &RealDisks).unwrap();
        write_block(&m.disk, 0x33);
        give_identity(&m.disk, 3);
        hide(&m.disk, second);
        let into = snapshot_disk(&m.disk, second);
        (m, first, into)
    }

    fn cut_off(test: &str, when: When) -> (Machine, u64, PathBuf) {
        let (m, first, into) = before_a_merge(test);
        if when == When::End {
            RealDisks.merge_into_parent(&m.disk).unwrap();
        }
        give_identity(&into, 7);
        assert_eq!(
            (has_block(&m.disk, 0x33), has_block(&into, 0x33)),
            (when == When::Start, when == When::End)
        );
        assert_eq!(RealDisks.knows_its_parent(&m.disk), Ok(false), "as Windows says");
        (m, first, into)
    }

    #[test]
    fn windows_opens_the_disk_again_and_merges_all_of_it() {
        for when in [When::Start, When::End] {
            let (m, first, _) = cut_off("cut-off", when);
            assert_eq!(repair(&m.disk, &RealDisks), Ok(true));
            assert_eq!(RealDisks.knows_its_parent(&m.disk), Ok(true));
            delete(&m.disk, first, &RealDisks).unwrap();
            assert!(!made_on_another(&m.disk).unwrap());
            assert!(has_block(&m.disk, 0x33), "{when:?}");
        }
    }

    #[test]
    fn going_back_leaves_the_only_copy_where_it_is() {
        let (m, first, into) = cut_off("cut-off-back", When::End);
        revert(&m.disk, first, &RealDisks).unwrap_err();
        assert!(has_block(&into, 0x33));
        assert_eq!(RealDisks.knows_its_parent(&m.disk), Ok(true));
        assert_eq!(chain(&m.disk).unwrap(), [into, snapshot_disk(&m.disk, first)]);
    }

    #[test]
    fn disks_that_are_whole_stay_as_they_are() {
        let (m, first, into) = before_a_merge("not-cut-off");
        let files = [m.disk.clone(), into, snapshot_disk(&m.disk, first)];
        let read = || files.each_ref().map(|file| fs::read(file).unwrap());
        let before = read();
        assert_eq!(repair(&m.disk, &RealDisks), Ok(false));
        assert!(read() == before);
    }
}
