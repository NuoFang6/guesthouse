// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::disk::{Disk, Fault};
use super::*;

/// Three sectors with what comes before it, and no two of them alike.
const SIZE: usize = 1200;
const KIND: Kind = Kind::Builtin;
const PLACE: usize = KIND.place();
const MAX_STATE: usize = KIND.most();
const ID: Id = [0x1d; 16];

fn state(of: u8) -> Vec<u8> {
    (0..SIZE as u32).map(|n| of ^ (n.wrapping_mul(0x9e37_79b9) >> 24) as u8).collect()
}

fn over(disk: &Disk) -> io::Result<(StateFile, Found)> {
    StateFile::over(Box::new(disk.clone()), KIND)
}

/// What the next process finds there.
fn found(disk: &Disk) -> Vec<u8> {
    over(disk).unwrap().1.state
}

fn why_not(disk: &Disk) -> String {
    let before = disk.cached();
    let error = over(disk).err().expect("refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
    assert!(disk.cached() == before, "it was written to");
    error.to_string()
}

fn at(place: usize) -> usize {
    offset(KIND, place) as usize
}

/// As the VMM makes one, but anybody may open it.
fn new_file(folder: &std::path::Path, kind: Kind) -> std::path::PathBuf {
    let path = folder.join(format!("{kind:?}"));
    write_new(&File::create_new(&path).unwrap(), kind, &ID, &state(0)).unwrap();
    path
}

fn open(path: &std::path::Path, kind: Kind) -> io::Result<(StateFile, Found)> {
    StateFile::open(File::options().read(true).write(true).open(path).unwrap(), kind)
}

#[test]
fn what_was_saved_last_is_there_for_the_next_one() {
    let folder = tempfile::tempdir().unwrap();
    for kind in [Kind::Builtin, Kind::Full] {
        let path = new_file(folder.path(), kind);
        assert_eq!(id(&File::open(&path).unwrap(), kind).unwrap(), ID);
        for round in 1..=5 {
            let (mut file, before) = open(&path, kind).unwrap();
            assert!(before == Found { state: state(round - 1), is_last: true }, "round {round}");
            for saved in [state(99), state(round)] {
                file.save(&saved).unwrap();
            }
        }
        // None of a longer state stays behind a shorter one.
        let (mut file, _) = open(&path, kind).unwrap();
        file.save(b"short").unwrap();
        file.save(b"short").unwrap();
        drop(file);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len() as u64, kind.length());
        assert!(!bytes.windows(16).any(|part| part == &state(5)[1000..1016]));
    }
    let other = open(&folder.path().join("Full"), Kind::Builtin).err().expect("refused");
    assert_eq!(other.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn a_saved_state_is_on_the_disk_and_not_only_in_the_cache() {
    let disk = Disk::new(KIND, &state(0));
    let (mut file, _) = over(&disk).unwrap();
    for round in 1..=4 {
        file.save(&state(round)).unwrap();
        for cut in disk.power_cuts() {
            assert!(found(&cut) == state(round), "round {round}");
        }
    }
}

/// The flush really asks Windows, which only does it for a file that may be written.
#[cfg(windows)]
#[test]
fn a_flush_of_the_file_reaches_windows() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path(), KIND);
    Storage::flush(&File::options().write(true).open(&path).unwrap()).unwrap();
    Storage::flush(&File::open(&path).unwrap()).unwrap_err();
}

/// The power fails while a state is written: any of its sectors may be on the disk, and the others not.
#[test]
fn a_write_cut_short_anywhere_leaves_the_state_before_it() {
    let disk = Disk::new(KIND, &state(0));
    // Once into each place.
    for round in 1..=2 {
        let (mut file, before) = over(&disk).unwrap();
        assert!(before.state == state(round - 1));
        disk.fail(Fault::Flush);
        file.save(&state(round)).unwrap_err();
        disk.fail(None);
        let (mut cuts, mut whole) = (0, 0);
        for cut in disk.power_cuts() {
            let (_, after) = over(&cut).unwrap();
            cuts += 1;
            if after.state == state(round) {
                whole += 1;
                assert!(after.is_last);
            } else {
                assert!(after.state == before.state, "round {round}, cut {cuts}");
            }
        }
        assert_eq!((cuts, whole), (1 << (STATE + SIZE).div_ceil(512), 1), "only with all of it there");
        // A sector is written whole, but nothing here has to rely on that.
        file.save(&state(round)).unwrap();
        let (after, place) = (disk.cached(), at(usize::from(round == 2)));
        for end in (place..place + STATE + SIZE).step_by(7) {
            let mut bytes = after.clone();
            bytes[end..place + PLACE].fill(0x77);
            assert!(found(&Disk::of(bytes)) == state(round - 1), "round {round}, up to {end}");
        }
    }
}

/// One save goes wrong in each way it can, the VMM goes on or is killed, and in the next save the power fails.
/// What was promised last is there each time, or something newer.
#[test]
fn two_saves_that_go_wrong_one_after_the_other_never_cost_the_state_before_them() {
    let sectors = (STATE + SIZE).div_ceil(512);
    let faults = (0..=sectors).map(Fault::Write).chain([Fault::Flush, Fault::Forget]).map(Some).chain([None]);
    let mut cuts = 0;
    for fault in faults {
        for (which, killed) in (0..1 << sectors).flat_map(|which| [(which, false), (which, true)]) {
            let what = format!("{fault:?}, then sectors {which:b}, killed: {killed}");
            let disk = Disk::new(KIND, &state(0));
            let (mut file, _) = over(&disk).unwrap();
            file.save(&state(1)).unwrap();
            // What gets to the disk by itself does that before the system forgets the rest, or after a save.
            if fault == Some(Fault::Forget) {
                disk.fail(Fault::Flush);
                file.save(&state(2)).unwrap_err();
                disk.trickle(which);
            }
            disk.fail(fault);
            let mut last = if file.save(&state(2)).is_ok() { 2 } else { 1 };
            assert_eq!(last == 2, fault.is_none());
            disk.fail(None);
            if fault != Some(Fault::Forget) {
                disk.trickle(which);
            }
            for cut in disk.power_cuts() {
                let after = found(&cut);
                assert!(after == state(last) || after == state(2), "{what}");
            }
            if killed {
                drop(file);
                let next = over(&disk).unwrap();
                last = if next.1.state == state(2) { 2 } else { last };
                assert!(next.1.state == state(last), "{what}");
                file = next.0;
            }
            disk.fail(Fault::Flush);
            file.save(&state(3)).unwrap_err();
            for cut in disk.power_cuts() {
                let after =
                    over(&cut).map(|(_, found)| found.state).unwrap_or_else(|e| panic!("{what}: {e}"));
                // The failed one can have got there by itself. Nobody was told anything since, so that is fine.
                let failed = !killed && after == state(2);
                assert!(after == state(last) || after == state(3) || failed, "{what}");
                cuts += 1;
            }
            disk.fail(None);
            file.save(&state(4)).unwrap();
            assert!(disk.power_cuts().all(|cut| found(&cut) == state(4)), "{what}");
        }
    }
    assert!(cuts > 500, "{cuts}");
}

#[test]
fn a_file_whose_last_save_cannot_be_flushed_is_not_opened() {
    let disk = Disk::new(KIND, &state(0));
    let (mut file, _) = over(&disk).unwrap();
    disk.fail(Fault::Flush);
    file.save(&state(1)).unwrap_err();
    drop(file);
    let error = over(&disk).err().expect("refused");
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    assert!(error.to_string().contains("can't be brought to the disk"), "{error}");
}

#[test]
fn a_file_cut_short_while_it_was_made_is_refused() {
    // After each step, with any of the sectors that weren't flushed.
    for steps in 0..=5 {
        let disk = Disk::empty(KIND);
        disk.fail(Fault::After(steps));
        assert_eq!(write_new(&disk, KIND, &ID, &state(0)).is_ok(), steps == 5);
        for cut in disk.power_cuts() {
            match over(&cut) {
                Ok((_, found)) => assert!(found == Found { state: state(0), is_last: true }),
                Err(error) => {
                    assert!(steps < 5);
                    assert!(error.to_string().contains("isn't the state of a TPM"), "{steps}: {error}");
                }
            }
        }
    }
    let folder = tempfile::tempdir().unwrap();
    let whole = Disk::new(KIND, &state(0)).cached();
    for length in [0, 1, HEAD, PLACES as usize, PLACES as usize + PLACE, whole.len() - 1] {
        let path = folder.path().join(format!("cut at {length}"));
        std::fs::write(&path, &whole[..length]).unwrap();
        let error = open(&path, KIND).err().expect("refused");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("not all of it"), "{length}: {error}");
    }
}

#[test]
fn a_file_that_has_become_longer_is_cut_back_and_keeps_its_state() {
    let folder = tempfile::tempdir().unwrap();
    for kind in [Kind::Builtin, Kind::Full] {
        let path = new_file(folder.path(), kind);
        open(&path, kind).unwrap().0.save(&state(1)).unwrap();
        let whole = std::fs::read(&path).unwrap();
        for more in [1, 5 << 20] {
            std::fs::write(&path, [&whole[..], &vec![0x5a; more]].concat()).unwrap();
            assert_eq!(id(&File::open(&path).unwrap(), kind).unwrap(), ID);
            let (_, found) = open(&path, kind).unwrap();
            assert!(found == Found { state: state(1), is_last: true });
            assert!(std::fs::read(&path).unwrap() == whole, "{more} more");
        }
        // It has to be a TPM's to be cut.
        let foreign = vec![0x5a; whole.len() + 1];
        std::fs::write(&path, &foreign).unwrap();
        assert_eq!(open(&path, kind).err().unwrap().kind(), io::ErrorKind::InvalidData);
        assert!(std::fs::read(&path).unwrap() == foreign);
    }
}

#[test]
fn damaged_and_foreign_files_are_refused_and_stay_as_they_are() {
    let whole = Disk::new(KIND, &state(0)).cached();
    let second = PLACES as usize + PLACE;
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = whole.clone();
        change(&mut bytes);
        why_not(&Disk::of(bytes))
    };
    assert!(why_not(&Disk::of(vec![0x5a; whole.len()])).contains("isn't the state of a TPM"));
    assert!(with(&|bytes| bytes[30] ^= 1).contains("damaged at its beginning"));
    let hashed = |bytes: &mut Vec<u8>| {
        let hash = Sha256::digest(&bytes[..HEAD_FIELDS]);
        bytes[HEAD_FIELDS..HEAD].copy_from_slice(&hash);
    };
    let newer = with(&|bytes| {
        bytes[16] = 2;
        hashed(bytes);
    });
    assert!(newer.contains("format 2") && newer.contains("format 1"), "{newer}");
    let other_kind = with(&|bytes| {
        bytes[20] = 2;
        hashed(bytes);
    });
    assert!(other_kind.contains("another kind of TPM"), "{other_kind}");
    // One bit in each state, in the number, the length, the hash and what they are about.
    for at in [0, 8, 11, 12, STATE, STATE + SIZE - 1] {
        let why = with(&|bytes| {
            bytes[PLACES as usize + at] ^= 1;
            bytes[second + at] ^= 1;
        });
        assert!(why.contains("neither"), "{at}: {why}");
    }
    // The states of another TPM's file under this one's head, and the two places swapped.
    let another = Disk::new(KIND, &state(0)).cached();
    assert!(with(&|bytes| bytes[HEAD..].copy_from_slice(&another[HEAD..])).contains("neither"));
    let swapped = with(&|bytes| {
        let (first, rest) = bytes[PLACES as usize..].split_at_mut(PLACE);
        first.swap_with_slice(rest);
    });
    assert!(swapped.contains("neither"), "{swapped}");
}

#[test]
fn a_state_says_which_tpm_made_it() {
    let folder = tempfile::tempdir().unwrap();
    for made_by in [Kind::Builtin, Kind::Full] {
        let path = new_file(folder.path(), made_by);
        let file = File::options().read(true).write(true).open(&path).unwrap();
        assert_eq!(kind(&file).unwrap(), made_by);
        for (length, why) in [(made_by.length() - 1, "not all of it"), (HEAD as u64 - 1, "too short")] {
            file.set_len(length).unwrap();
            let error = kind(&file).unwrap_err();
            assert!(error.kind() == io::ErrorKind::InvalidData && error.to_string().contains(why), "{error}");
        }
    }
}

/// The hash is right, but it wasn't this code that wrote it.
#[test]
fn a_number_with_no_room_for_the_next_is_refused() {
    let whole = Disk::new(KIND, &state(0)).cached();
    let head: [u8; HEAD] = whole[..HEAD].try_into().unwrap();
    let with = |number: u64| {
        let mut bytes = whole.clone();
        bytes[PLACES as usize..][..PLACE].copy_from_slice(&fill(KIND, &head, 0, number, &state(7)).unwrap());
        Disk::of(bytes)
    };
    for number in [LAST_NUMBER + 1, u64::MAX] {
        assert!(why_not(&with(number)).contains("makes no sense"));
    }
    let (mut file, found) = over(&with(LAST_NUMBER)).unwrap();
    assert!(found.state == state(7));
    file.save(&state(8)).unwrap();
}

#[test]
fn a_file_with_only_one_whole_state_says_so() {
    let disk = Disk::new(KIND, &state(0));
    let (mut file, _) = over(&disk).unwrap();
    file.save(&state(1)).unwrap();
    for (place, left) in [(0, 0), (1, 1)] {
        let mut bytes = disk.cached();
        bytes[at(place) + 100] ^= 1;
        let (mut file, found) = over(&Disk::of(bytes)).unwrap();
        assert!(found == Found { state: state(left), is_last: false }, "{place}");
        assert!(found.doubt().is_some_and(|why| why.contains("isn't whole")));
        // The damaged place is the one that is written next.
        file.save(&state(2)).unwrap();
        assert_eq!(file.last, place);
    }
}

#[test]
fn a_state_that_does_not_fit_changes_nothing() {
    let disk = Disk::new(KIND, &state(0));
    let (mut file, _) = over(&disk).unwrap();
    file.save(&vec![7; MAX_STATE + 1]).unwrap_err();
    assert!(found(&disk) == state(0));
    file.save(&vec![7; MAX_STATE]).unwrap();
    assert!(found(&disk) == vec![7; MAX_STATE]);
}

#[test]
fn a_guest_that_saves_all_the_time_is_slowed_down() {
    let disk = Disk::new(KIND, &state(0));
    let (mut file, _) = over(&disk).unwrap();
    let start = Instant::now();
    file.save(&state(1)).unwrap();
    assert!(start.elapsed().as_millis() < 200);
    file.use_up();
    let start = Instant::now();
    file.save(&state(2)).unwrap();
    file.save(&state(3)).unwrap();
    assert!(start.elapsed().as_millis() >= 400, "{:?}", start.elapsed());
}
