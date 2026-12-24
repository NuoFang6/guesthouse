//! A crash while the machine goes back to a snapshot, once its new disk is in place and the index still names the
//! snapshot from before.

use super::*;

/// How far it had come with what goes with the disk.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Placed {
    Disk,
    State,
    Record,
}

const EACH: [Placed; 3] = [Placed::Disk, Placed::State, Placed::Record];

/// A machine with three snapshots, each made on the one before, that wrote after the last.
fn three(test: &str, disks: &dyn Disks) -> Machine {
    let m = machine(test);
    for now in 1..=3 {
        fs::write(state_file(&m.disk), format!("tpm {now}")).unwrap();
        named(&m.disk, now);
        assert_eq!(take(&m.disk, "", now, disks), Ok(now));
        write(&m.disk, &format!("after {now}"));
    }
    fs::write(state_file(&m.disk), "tpm now").unwrap();
    named(&m.disk, 9);
    m
}

/// Something in the machine's record to tell one from another by.
fn named(disk: &Path, screen: u64) {
    Record { installed: true, screen: Some(screen.to_string()), ..Record::default() }.save(disk).unwrap();
}

fn index_file(disk: &Path) -> PathBuf {
    folder(disk).join(INDEX)
}

/// Goes back to snapshot `id` and leaves what a crash would have.
fn crash_going_back(disk: &Path, id: u64, placed: Placed, disks: &dyn Disks) {
    let before =
        [index_file(disk), state_file(disk), Record::path(disk)].map(|file| (fs::read(&file).unwrap(), file));
    revert(disk, id, disks).unwrap();
    let new = going_back(disk);
    let [(index, index_path), (state, state_path), (record, record_path)] = before;
    fs::write(index_path, index).unwrap();
    if placed == Placed::Disk {
        fs::rename(&state_path, state_file(&new)).unwrap();
        fs::write(state_path, state).unwrap();
    }
    if placed != Placed::Record {
        fs::rename(&record_path, Record::path(&new)).unwrap();
        fs::write(record_path, record).unwrap();
    }
}

fn disks_of(disk: &Path, ids: &[u64]) -> Vec<Vec<u8>> {
    ids.iter().map(|id| fs::read(snapshot_disk(disk, *id)).unwrap()).collect()
}

fn current(disk: &Path) -> Option<u64> {
    list(disk).unwrap().iter().find(|snapshot| snapshot.current).map(|snapshot| snapshot.id)
}

#[test]
fn going_back_is_finished_and_no_kept_snapshot_changes() {
    for placed in EACH {
        // To one that others are made on, and to the one it was on.
        for to in [1, 3] {
            let fake = Fake::default();
            let m = three("went-back", &fake);
            let kept = disks_of(&m.disk, &[1, 2]);
            crash_going_back(&m.disk, to, placed, &fake);
            assert_eq!(repair(&m.disk, &fake), Ok(false));
            assert_eq!(current(&m.disk), Some(to), "{placed:?}");
            assert_eq!(fs::read_to_string(state_file(&m.disk)).unwrap(), format!("tpm {to}"), "{placed:?}");
            assert_eq!(Record::load(&m.disk).unwrap().screen, Some(to.to_string()), "{placed:?}");
            let new = going_back(&m.disk);
            assert!(!state_file(&new).exists() && !Record::path(&new).exists());

            write(&m.disk, "since");
            let now = read(&m.disk).unwrap();
            delete(&m.disk, 3, &fake).unwrap();
            assert_eq!(read(&m.disk).unwrap(), now, "{placed:?} to {to}");
            assert!(disks_of(&m.disk, &[1, 2]) == kept, "{placed:?} to {to}");
        }
    }
}

/// The TPM and the variables of Guesthouse's own VMM come after the disk too, one by one.
#[test]
fn what_the_own_vmm_has_is_put_in_place_too() {
    let fake = Fake::default();
    let m = machine("went-back-own");
    let own = |disk: &Path| [tpm_state(disk), variables(disk)];
    let write_both = |text: &str| own(&m.disk).map(|file| fs::write(file, text).unwrap());
    let read_both = || own(&m.disk).map(|file| fs::read_to_string(file).unwrap());
    write_both("then");
    let id = take(&m.disk, "", 1, &fake).unwrap();
    let new = going_back(&m.disk);
    for in_place in 0..=1 {
        write_both("since");
        revert(&m.disk, id, &fake).unwrap();
        let back = read_both();
        assert!(back.iter().all(|text| text.ends_with("then")), "{back:?}");
        for (file, waits) in own(&m.disk).into_iter().zip(own(&new)).skip(in_place) {
            fs::rename(&file, waits).unwrap();
            fs::write(file, "since").unwrap();
        }
        assert_eq!(repair(&m.disk, &fake), Ok(false));
        assert_eq!(read_both(), back);
        assert!(own(&new).iter().all(|file| !file.exists()));
    }
}

/// The service puts it right at its start, and may not have been started since.
#[test]
fn deleting_or_taking_one_right_after_goes_by_the_disk() {
    let fake = Fake::default();
    let m = three("went-back-delete", &fake);
    let kept = disks_of(&m.disk, &[1, 2]);
    crash_going_back(&m.disk, 1, Placed::Record, &fake);
    delete(&m.disk, 3, &fake).unwrap();
    assert_eq!((read(&m.disk).unwrap(), current(&m.disk)), (vec!["installed".to_owned()], Some(1)));
    assert!(disks_of(&m.disk, &[1, 2]) == kept);

    crash_going_back(&m.disk, 2, Placed::Record, &fake);
    let taken = take(&m.disk, "", 4, &fake).unwrap();
    let index = load(&m.disk).unwrap();
    assert_eq!(index.snapshots.iter().find(|entry| entry.id == taken).unwrap().parent, Some(2));
}

#[test]
fn a_crash_before_the_disk_is_in_place_changes_nothing() {
    let fake = Fake::default();
    let m = three("not-back", &fake);
    let new = going_back(&m.disk);
    fake.differencing(&new, &snapshot_disk(&m.disk, 1)).unwrap();
    fs::write(state_file(&new), "tpm 1").unwrap();
    assert_eq!(repair(&m.disk, &fake), Ok(false));
    assert_eq!(fs::read_to_string(state_file(&m.disk)).unwrap(), "tpm now");
    assert_eq!((read(&m.disk).unwrap().len(), current(&m.disk)), (4, Some(3)));
    revert(&m.disk, 2, &fake).unwrap();
    assert_eq!(fs::read_to_string(state_file(&m.disk)).unwrap(), "tpm 2", "what it left isn't in the way");
}

/// A crash of an older version, after which the machine may have run for long.
#[test]
fn what_an_older_version_left_does_not_replace_the_tpm_in_use() {
    let fake = Fake::default();
    let m = three("went-back-older", &fake);
    crash_going_back(&m.disk, 1, Placed::Disk, &fake);
    let (new, older) = (going_back(&m.disk), m.disk.with_extension("new.vhdx"));
    fs::rename(state_file(&new), state_file(&older)).unwrap();
    fs::rename(Record::path(&new), Record::path(&older)).unwrap();
    assert_eq!(repair(&m.disk, &fake), Ok(false));
    assert_eq!(current(&m.disk), Some(1));
    assert_eq!(fs::read_to_string(state_file(&m.disk)).unwrap(), "tpm now");
    assert_eq!(Record::load(&m.disk).unwrap().screen, Some("9".into()));
    revert(&m.disk, 1, &fake).unwrap();
    assert!(!state_file(&older).exists() && !Record::path(&older).exists());
}

/// Windows can refuse to replace the state's file, as when a virus scanner reads it.
#[test]
fn a_state_that_could_not_be_put_in_place_is_put_there_later() {
    let fake = Fake::default();
    let m = three("went-back-locked", &fake);
    let state = state_file(&m.disk);
    fs::remove_file(&state).unwrap();
    fs::create_dir(&state).unwrap();
    revert(&m.disk, 1, &fake).unwrap_err();
    fs::remove_dir(&state).unwrap();
    assert_eq!(repair(&m.disk, &fake), Ok(false));
    assert_eq!((fs::read_to_string(&state).unwrap(), current(&m.disk)), ("tpm 1".into(), Some(1)));
    assert_eq!(Record::load(&m.disk).unwrap().screen, Some("1".into()));
}

/// Has `child` say that it's made on `parent`, whatever it was made on.
fn make_on(child: &Path, parent: &Path) {
    let mut disk = read_file(child).unwrap();
    disk["parent"] = json!(parent.to_str().unwrap());
    disk["parent_gen"] = read_file(parent).unwrap()["gen"].clone();
    fs::write(child, disk.to_string()).unwrap();
}

/// A copy of the right one by its identity too, which the disk is told to leave. That's what it holds.
#[test]
fn a_disk_that_is_made_on_a_copy_is_told_the_right_one() {
    let fake = Fake::default();
    let m = three("went-to-a-copy", &fake);
    let copy = m.root.join("copy.vhdx");
    fs::copy(snapshot_disk(&m.disk, 3), &copy).unwrap();
    make_on(&m.disk, &copy);
    let (now, before) = (read(&m.disk).unwrap(), fs::read(&copy).unwrap());
    delete(&m.disk, 3, &fake).unwrap();
    assert!(fs::read(&copy).unwrap() == before, "it was merged into the copy");
    fs::remove_file(&copy).unwrap();
    assert_eq!(read(&m.disk).unwrap(), now);
}

#[test]
fn a_disk_that_is_made_on_none_of_them_has_none_taken_or_deleted() {
    let fake = Fake::default();
    let m = three("went-elsewhere", &fake);
    let elsewhere = m.root.join("elsewhere.vhdx");
    fs::copy(snapshot_disk(&m.disk, 3), &elsewhere).unwrap();
    write(&elsewhere, "its own");
    make_on(&m.disk, &elsewhere);
    let all = || {
        (disks_of(&m.disk, &[1, 2, 3]), fs::read(&m.disk).unwrap(), fs::read(index_file(&m.disk)).unwrap())
    };
    let before = all();
    let said = delete(&m.disk, 3, &fake).unwrap_err();
    assert!(said.contains("Going back to a snapshot puts it right"), "{said}");
    take(&m.disk, "", 4, &fake).unwrap_err();
    // Nor while it can't be asked.
    fake.in_use.set(u32::MAX);
    delete(&m.disk, 3, &fake).unwrap_err();
    fake.in_use.set(0);
    assert!(all() == before);
    revert(&m.disk, 3, &fake).unwrap();
    delete(&m.disk, 3, &fake).unwrap();
}

/// Snapshots 2 and 3 are made on 1, and 4 on 2. An older version took that one after such a crash, so its index
/// says that it's made on 3.
fn wrong_further_down(test: &str, fake: &Fake) -> Machine {
    let m = machine(test);
    for (back_to, taken) in [(None, 1), (None, 2), (Some(1), 3), (Some(2), 4)] {
        if let Some(id) = back_to {
            revert(&m.disk, id, fake).unwrap();
        }
        assert_eq!(take(&m.disk, "", taken, fake), Ok(taken));
        write(&m.disk, &format!("after {taken}"));
    }
    let mut index = load(&m.disk).unwrap();
    index.snapshots[3].parent = Some(3);
    save(&m.disk, &index).unwrap();
    m
}

#[test]
fn no_file_goes_that_a_kept_snapshot_is_made_on() {
    // Below the machine's own disk, and as the one that it's made on itself.
    for back_to in [4, 2] {
        // Another program has the disks open for the first few times that they're asked in each deletion.
        for calls in 0..=8 {
            let fake = Fake::default();
            let m = wrong_further_down("went-back-below", &fake);
            revert(&m.disk, back_to, &fake).unwrap();
            let mut index = load(&m.disk).unwrap();
            index.snapshots[3].parent = Some(3);
            save(&m.disk, &index).unwrap();
            write(&m.disk, "since");
            let now = read(&m.disk).unwrap();
            let mut kept = [1, 2, 3, 4].map(|id| (id, read(&snapshot_disk(&m.disk, id)).unwrap())).to_vec();
            let mut check = |deleted: u64, said: Result<(), String>| {
                kept.retain(|(id, _)| *id != deleted);
                let why = format!("on {back_to}, {deleted} deleted, in use for {calls}: {said:?}");
                assert_eq!(read(&m.disk).as_ref(), Ok(&now), "{why}");
                for (id, held) in &kept {
                    assert_eq!(read(&snapshot_disk(&m.disk, *id)).as_ref(), Ok(held), "{id}, {why}");
                }
            };
            for id in [2, 4, 3] {
                fake.in_use.set(calls);
                check(id, delete(&m.disk, id, &fake));
            }
            // Nothing stays in the way once they can be asked.
            fake.in_use.set(0);
            for id in [2, 4, 3] {
                check(id, delete(&m.disk, id, &fake).or(Ok(())));
            }
            delete(&m.disk, 1, &fake).unwrap();
            assert_eq!(read(&m.disk).as_ref(), Ok(&now), "on {back_to}, in use for {calls}");
            assert!(!made_on_another(&m.disk).unwrap());
        }
    }
}

#[test]
fn a_file_stays_while_another_disk_can_not_say_what_it_is_made_on() {
    let fake = Fake::default();
    let m = wrong_further_down("went-back-unread", &fake);
    revert(&m.disk, 1, &fake).unwrap();
    let mut index = load(&m.disk).unwrap();
    index.snapshots[3].parent = Some(3);
    save(&m.disk, &index).unwrap();
    let [second, fourth] = [2, 4].map(|id| snapshot_disk(&m.disk, id));
    let (whole, held) = (fs::read(&fourth).unwrap(), read(&fourth));
    fs::write(&fourth, "{}").unwrap();
    let said = delete(&m.disk, 2, &fake).unwrap_err();
    assert!(
        said.contains("2.vhdx is kept for now, as") && said.contains("4.vhdx may be made on it"),
        "{said}"
    );
    assert!(second.exists());
    fs::write(&fourth, whole).unwrap();
    assert_eq!(read(&fourth), held);
    // One that is gone needs nothing any more.
    fs::remove_file(&fourth).unwrap();
    delete(&m.disk, 3, &fake).unwrap();
    assert!(!second.exists());

    // Two that can't be asked can both be deleted, in any order.
    for ids in [[2, 3], [3, 2]] {
        let m = three("went-back-both", &fake);
        revert(&m.disk, 1, &fake).unwrap();
        for id in ids {
            fs::write(snapshot_disk(&m.disk, id), "{}").unwrap();
        }
        for id in ids {
            delete(&m.disk, id, &fake).unwrap();
        }
        assert!(ids.iter().all(|id| !snapshot_disk(&m.disk, *id).exists()), "{ids:?}");
        assert_eq!(read(&m.disk).unwrap(), ["installed"]);
    }
}

/// The copies would be told the wrong ones, and the old ones be deleted.
#[test]
fn disks_are_not_moved_by_a_wrong_index() {
    let fake = Fake::default();
    let m = wrong_further_down("went-back-move", &fake);
    let new_root = m.root.with_file_name(format!("{}-moved", m.root.file_name().unwrap().to_string_lossy()));
    let _ = fs::remove_dir_all(&new_root);
    copy_all(&m.root, &new_root);
    let said = relocate(&m.disk, &new_root.join("win.vhdx"), &fake).unwrap_err();
    assert!(said.contains("4.vhdx is made on"), "{said}");
    fs::remove_dir_all(&new_root).unwrap();
    repair(&m.disk, &fake).unwrap();
    copy_all(&m.root, &new_root);
    relocate(&m.disk, &new_root.join("win.vhdx"), &fake).unwrap();
    fs::remove_dir_all(&new_root).unwrap();
}

/// A virus scanner may have the new state open, so that it can be neither written nor deleted.
#[test]
fn a_state_that_was_never_whole_is_not_put_in_place() {
    /// Has something at the state's place that can't be written over or deleted, once the disk is made.
    struct Held(Fake);
    impl Disks for Held {
        fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String> {
            self.0.differencing(child, parent)?;
            fs::create_dir(state_file(child)).map_err(|error| error.to_string())
        }
        fn merge_into_parent(&self, child: &Path) -> Result<(), String> {
            self.0.merge_into_parent(child)
        }
        fn is_unreadable(&self, disk: &Path) -> bool {
            self.0.is_unreadable(disk)
        }
        fn is_damaged(&self, disk: &Path) -> bool {
            self.0.is_damaged(disk)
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
        fn set_parent(&self, child: &Path, parent: &Path) -> Result<(), String> {
            self.0.set_parent(child, parent)
        }
        fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
            self.0.parent_of(child)
        }
        fn copy_secret(&self, from: &Path, to: &Path) -> Result<(), String> {
            self.0.copy_secret(from, to)
        }
    }
    let fake = Fake::default();
    let m = three("went-back-held", &fake);
    let before = read(&m.disk).unwrap();
    revert(&m.disk, 1, &Held(Fake::default())).unwrap_err();
    // It isn't in the way of the next one either, which says so while it can't be deleted.
    revert(&m.disk, 1, &fake).unwrap_err();
    let half = state_file(&going_back(&m.disk));
    fs::remove_dir(&half).unwrap();
    fs::write(&half, "half").unwrap();
    assert_eq!(repair(&m.disk, &fake), Ok(false));
    assert_eq!(fs::read_to_string(state_file(&m.disk)).unwrap(), "tpm now");
    assert_eq!((read(&m.disk).unwrap(), current(&m.disk)), (before, Some(3)));
    revert(&m.disk, 1, &fake).unwrap();
    assert_eq!(fs::read_to_string(state_file(&m.disk)).unwrap(), "tpm 1");
}

/// The same on real disks through virtdisk.
#[cfg(windows)]
#[test]
fn a_real_snapshot_that_is_kept_does_not_change_by_a_byte() {
    use crate::windows::RealDisks;
    let root = std::env::temp_dir().join(format!("gh-real-went-back-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let m = Machine { disk: root.join("win.vhdx"), root };
    guesthouse_hcs::disk::create_vhdx(&m.disk, 1 << 30).unwrap();
    for now in 1..=3 {
        take(&m.disk, "", now, &RealDisks).unwrap();
    }
    let kept = disks_of(&m.disk, &[1, 2]);
    let before = fs::read(index_file(&m.disk)).unwrap();
    revert(&m.disk, 1, &RealDisks).unwrap();
    fs::write(index_file(&m.disk), before).unwrap();
    delete(&m.disk, 3, &RealDisks).unwrap();
    assert!(disks_of(&m.disk, &[1, 2]) == kept);
    assert_eq!(current(&m.disk), Some(1));
    assert_eq!(RealDisks.knows(&m.disk, &snapshot_disk(&m.disk, 1)), Ok(true));
    // Once the user deletes the others too, all goes into one disk.
    delete(&m.disk, 2, &RealDisks).unwrap();
    delete(&m.disk, 1, &RealDisks).unwrap();
    assert!(!made_on_another(&m.disk).unwrap());
}
