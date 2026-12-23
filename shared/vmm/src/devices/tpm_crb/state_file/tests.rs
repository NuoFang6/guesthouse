// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::disk::{Disk, Fault};
use super::*;

/// Three sectors with what comes before it, and no two of them alike.
const SIZE: usize = 1200;

fn state(of: u8) -> Vec<u8> {
    (0..SIZE as u32).map(|n| of ^ (n.wrapping_mul(0x9e37_79b9) >> 24) as u8).collect()
}

fn over(disk: &Disk) -> io::Result<(StateFile, Found)> {
    StateFile::over(Box::new(disk.clone()), Kind::Builtin)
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

fn new_file(folder: &Path) -> std::path::PathBuf {
    let path = folder.join("tpm.state");
    StateFile::create(&path, Kind::Builtin, &state(0)).unwrap();
    path
}

#[test]
fn what_was_saved_last_is_there_for_the_next_one() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    for round in 1..=5 {
        let (mut file, before) = StateFile::open(&path, Kind::Builtin).unwrap();
        assert!(before == Found { state: state(round - 1), is_last: true }, "round {round}");
        for saved in [state(99), state(round)] {
            file.save(&saved).unwrap();
        }
    }
    // None of a longer state stays behind a shorter one.
    let (mut file, _) = StateFile::open(&path, Kind::Builtin).unwrap();
    file.save(b"short").unwrap();
    file.save(b"short").unwrap();
    drop(file);
    let bytes = std::fs::read(&path).unwrap();
    assert!(!bytes.windows(16).any(|part| part == &state(5)[1000..1016]));
}

#[test]
fn a_saved_state_is_on_the_disk_and_not_only_in_the_cache() {
    let disk = Disk::new(&state(0));
    let (mut file, _) = over(&disk).unwrap();
    for round in 1..=4 {
        file.save(&state(round)).unwrap();
        for cut in disk.power_cuts() {
            assert!(found(&cut) == state(round), "round {round}");
        }
    }
}

/// `sync_file_full` really asks Windows, which only does it for a file that may be written.
#[cfg(windows)]
#[test]
fn a_flush_of_the_file_reaches_windows() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    Storage::flush(&File::options().write(true).open(&path).unwrap()).unwrap();
    Storage::flush(&File::open(&path).unwrap()).unwrap_err();
}

#[test]
fn a_file_that_is_there_is_never_made_anew() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    let error = StateFile::create(&path, Kind::Builtin, &state(1)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(StateFile::open(&path, Kind::Builtin).unwrap().1.state == state(0));
    // Nor does opening one that isn't there make it.
    let missing = folder.path().join("missing");
    let error = StateFile::open(&missing, Kind::Builtin).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(!missing.exists());
}

/// The power fails while a state is written: any of its sectors may be on the disk, and the others not.
#[test]
fn a_write_cut_short_anywhere_leaves_the_state_before_it() {
    let disk = Disk::new(&state(0));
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
        let (after, place) = (disk.cached(), offset(usize::from(round == 2)) as usize);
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
            let disk = Disk::new(&state(0));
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
    let disk = Disk::new(&state(0));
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
        let disk = Disk::empty();
        disk.fail(Fault::After(steps));
        assert_eq!(write_new(&disk, Kind::Builtin, &state(0)).is_ok(), steps == 5);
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
    let whole = Disk::new(&state(0)).cached();
    for length in [0, 1, HEAD, PLACES as usize, PLACES as usize + PLACE, whole.len() - 1] {
        let path = folder.path().join(format!("cut at {length}"));
        crate::os::create_secret(&path).unwrap().write_all_at(&whole[..length], 0).unwrap();
        let error = StateFile::open(&path, Kind::Builtin).err().expect("refused");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("not all of it"), "{length}: {error}");
    }
}

#[test]
fn damaged_and_foreign_files_are_refused_and_stay_as_they_are() {
    let whole = Disk::new(&state(0)).cached();
    let second = PLACES as usize + PLACE;
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = whole.clone();
        change(&mut bytes);
        why_not(&Disk::of(bytes))
    };
    assert!(why_not(&Disk::of(vec![0x5a; whole.len()])).contains("isn't the state of a TPM"));
    assert!(with(&|bytes| bytes[30] ^= 1).contains("damaged at its beginning"));
    let hashed = |bytes: &mut Vec<u8>| {
        let hash = super::super::crypto::sha256(&bytes[..HEAD_FIELDS]);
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
    let another = Disk::new(&state(0)).cached();
    assert!(with(&|bytes| bytes[HEAD..].copy_from_slice(&another[HEAD..])).contains("neither"));
    let swapped = with(&|bytes| {
        let (first, rest) = bytes[PLACES as usize..].split_at_mut(PLACE);
        first.swap_with_slice(rest);
    });
    assert!(swapped.contains("neither"), "{swapped}");
}

/// The hash is right, but it wasn't this code that wrote it.
#[test]
fn a_number_with_no_room_for_the_next_is_refused() {
    let whole = Disk::new(&state(0)).cached();
    let head: [u8; HEAD] = whole[..HEAD].try_into().unwrap();
    let with = |number: u64| {
        let mut bytes = whole.clone();
        bytes[PLACES as usize..][..PLACE].copy_from_slice(&fill(&head, 0, number, &state(7)).unwrap());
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
    let disk = Disk::new(&state(0));
    let (mut file, _) = over(&disk).unwrap();
    file.save(&state(1)).unwrap();
    for (place, left) in [(0, 0), (1, 1)] {
        let mut bytes = disk.cached();
        bytes[offset(place) as usize + 100] ^= 1;
        let (mut file, found) = over(&Disk::of(bytes)).unwrap();
        assert!(found == Found { state: state(left), is_last: false }, "{place}");
        // The damaged place is the one that is written next.
        file.save(&state(2)).unwrap();
        assert_eq!(file.last, place);
    }
}

#[test]
fn a_state_that_does_not_fit_changes_nothing() {
    let disk = Disk::new(&state(0));
    let (mut file, _) = over(&disk).unwrap();
    file.save(&vec![7; MAX_STATE + 1]).unwrap_err();
    assert!(found(&disk) == state(0));
    file.save(&vec![7; MAX_STATE]).unwrap();
    assert!(found(&disk) == vec![7; MAX_STATE]);
}

#[test]
fn a_guest_that_saves_all_the_time_is_slowed_down() {
    let disk = Disk::new(&state(0));
    let (mut file, _) = over(&disk).unwrap();
    let start = Instant::now();
    file.save(&state(1)).unwrap();
    assert!(start.elapsed().as_millis() < 200);
    file.pace.use_up();
    let start = Instant::now();
    file.save(&state(2)).unwrap();
    file.save(&state(3)).unwrap();
    assert!(start.elapsed().as_millis() >= 400, "{:?}", start.elapsed());
}

#[cfg(windows)]
#[test]
fn two_machines_never_have_one_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    let open = || StateFile::open(&path, Kind::Builtin);
    let first = open().unwrap();
    assert_eq!(open().err().unwrap().kind(), io::ErrorKind::ResourceBusy);
    drop(first);
    open().unwrap();
}

/// As one that was copied to a folder which everybody may read.
#[cfg(windows)]
#[test]
fn a_file_that_others_may_read_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    let icacls = |rights: &str| {
        let list = std::process::Command::new("icacls").arg(&path).args(["/grant", rights]).output().unwrap();
        assert!(list.status.success(), "{list:?}");
    };
    let open = || StateFile::open(&path, Kind::Builtin);
    icacls("*S-1-5-18:(F)");
    drop(open().unwrap());
    icacls("*S-1-5-32-545:(R)");
    let error = open().err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(error.to_string().contains("S-1-5-32-545"), "{error}");
}
