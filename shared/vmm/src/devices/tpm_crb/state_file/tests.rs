// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;

const SECTOR: usize = 512;

fn state(of: u8) -> Vec<u8> {
    // Longer than a few sectors, and no two of them alike.
    (0..2100u32).map(|n| of ^ (n.wrapping_mul(0x9e37_79b9) >> 24) as u8).collect()
}

fn new_file(folder: &Path) -> std::path::PathBuf {
    let path = folder.join("tpm.state");
    StateFile::create(&path, Kind::Builtin, &state(0)).unwrap();
    path
}

fn open(path: &Path) -> io::Result<Vec<u8>> {
    StateFile::open(path, Kind::Builtin).map(|(_, state)| state)
}

fn why_not(path: &Path) -> String {
    let error = open(path).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
    error.to_string()
}

#[test]
fn what_was_saved_last_is_there_for_the_next_one() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    assert!(open(&path).unwrap() == state(0));
    for round in 1..=5 {
        let (mut file, before) = StateFile::open(&path, Kind::Builtin).unwrap();
        assert!(before == state(round - 1), "round {round}");
        for saved in [state(99), state(round)] {
            file.save(&saved).unwrap();
            assert!(file.load().unwrap() == saved);
        }
        assert_eq!(file.syncs, 2, "each save goes to the disk");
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
fn a_file_that_is_there_is_never_made_anew() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    let error = StateFile::create(&path, Kind::Builtin, &state(1)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(open(&path).unwrap() == state(0));
    // Nor does opening one that isn't there make it.
    let missing = folder.path().join("missing");
    assert_eq!(open(&missing).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert!(!missing.exists());
}

/// The power fails while a state is written: any of its sectors may be on the disk, and the others not.
#[test]
fn a_write_cut_short_anywhere_leaves_the_state_before_it() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    let torn = folder.path().join("torn");
    let mut last = 0;
    // Once into each place.
    for round in 1..=2 {
        let before = std::fs::read(&path).unwrap();
        StateFile::open(&path, Kind::Builtin).unwrap().0.save(&state(round)).unwrap();
        let after = std::fs::read(&path).unwrap();
        let changed: Vec<_> = (0..after.len() / SECTOR)
            .map(|n| n * SECTOR..(n + 1) * SECTOR)
            .filter(|sector| before[sector.clone()] != after[sector.clone()])
            .collect();
        assert_eq!(changed.len(), (STATE + 2100).div_ceil(SECTOR));
        let mut whole = 0;
        for written in 0..1u32 << changed.len() {
            let mut bytes = before.clone();
            for (n, sector) in changed.iter().enumerate() {
                if written & 1 << n != 0 {
                    bytes[sector.clone()].copy_from_slice(&after[sector.clone()]);
                }
            }
            std::fs::write(&torn, &bytes).unwrap();
            let found = open(&torn).unwrap();
            if found == state(round) {
                whole += 1;
            } else {
                assert!(found == state(last), "round {round}, sectors {written:b}");
            }
        }
        assert_eq!(whole, 1, "only with all of it there");
        // A sector is written whole, but nothing here has to rely on that.
        let place = changed[0].start;
        for end in (place..place + STATE + 2100).step_by(7) {
            let mut bytes = before.clone();
            bytes[place..end].copy_from_slice(&after[place..end]);
            std::fs::write(&torn, &bytes).unwrap();
            assert!(open(&torn).unwrap() == state(last), "round {round}, up to {end}");
        }
        last = round;
    }
}

#[test]
fn a_file_cut_short_while_it_was_made_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let whole = std::fs::read(new_file(folder.path())).unwrap();
    let path = folder.path().join("cut");
    for length in [0, 1, HEAD, PLACES as usize, PLACES as usize + PLACE, whole.len() - 1] {
        std::fs::write(&path, &whole[..length]).unwrap();
        assert!(why_not(&path).contains("not all of it"), "{length}");
    }
    // Windows may give a file its size before what's in it. The head comes last.
    let mut bytes = whole.clone();
    bytes[..HEAD].fill(0);
    std::fs::write(&path, &bytes).unwrap();
    assert!(why_not(&path).contains("isn't the state of a TPM"));
}

#[test]
fn damaged_and_foreign_files_are_refused_and_stay_as_they_are() {
    let folder = tempfile::tempdir().unwrap();
    let whole = std::fs::read(new_file(folder.path())).unwrap();
    let path = folder.path().join("other");
    let second = PLACES as usize + PLACE;
    let refused = |bytes: &[u8]| {
        std::fs::write(&path, bytes).unwrap();
        let why = why_not(&path);
        assert!(std::fs::read(&path).unwrap() == bytes, "it was written to");
        why
    };
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = whole.clone();
        change(&mut bytes);
        refused(&bytes)
    };
    assert!(refused(&vec![0x5a; whole.len()]).contains("isn't the state of a TPM"));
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
    for at in [0, 8, 11, 12, STATE, STATE + 2099] {
        let why = with(&|bytes| {
            bytes[PLACES as usize + at] ^= 1;
            bytes[second + at] ^= 1;
        });
        assert!(why.contains("neither"), "{at}: {why}");
    }
    // The states of another TPM's file under this one's head, and the two places swapped.
    let other = folder.path().join("another");
    std::fs::create_dir(&other).unwrap();
    let another = std::fs::read(new_file(&other)).unwrap();
    assert!(with(&|bytes| bytes[HEAD..].copy_from_slice(&another[HEAD..])).contains("neither"));
    let swapped = with(&|bytes| {
        let (first, rest) = bytes[PLACES as usize..].split_at_mut(PLACE);
        first.swap_with_slice(rest);
    });
    assert!(swapped.contains("neither"), "{swapped}");
}

#[test]
fn a_state_that_does_not_fit_or_cannot_be_written_changes_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    let (mut file, _) = StateFile::open(&path, Kind::Builtin).unwrap();
    file.save(&vec![7; MAX_STATE + 1]).unwrap_err();
    file.save(&vec![7; MAX_STATE]).unwrap();
    // One that may only be read, as a disk that fails.
    drop(std::mem::replace(&mut file.file, File::open(folder.path().join("tpm.state")).unwrap()));
    file.save(&state(1)).unwrap_err();
    assert!(file.load().unwrap() == vec![7; MAX_STATE]);
}

#[cfg(windows)]
#[test]
fn two_machines_never_have_one_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_file(folder.path());
    let first = StateFile::open(&path, Kind::Builtin).unwrap();
    assert_eq!(open(&path).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
    drop(first);
    open(&path).unwrap();
}
