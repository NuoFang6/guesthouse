// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What stays when the TPM's process ends, however it ends.

use guesthouse_tpm::state::disk::Fault;

use super::*;

const INDEX: u32 = 0x0150_0001;
const SECRET: &[u8] = b"the key of the guest's disk";

/// A key that stays, for each new start to find.
const KEPT: u32 = 0x8100_0001;

fn keep(tpm: &mut Engine, object: u32) -> Result<(), u32> {
    tpm.ask(0x120, &[OWNER, object], &[ANYBODY], bytes().u32(KEPT)).map(drop)
}

/// As BitLocker does it: a key that only comes out while a PCR is as it was.
#[test]
fn a_sealed_secret_comes_out_after_a_restart_with_the_same_pcrs_only() {
    let disk = nothing();
    let mut tpm = started(&disk);
    let parent = tpm.storage_key();
    keep(&mut tpm, parent).unwrap();
    tpm.extend(7, &[1; 32]).unwrap();
    let trial = tpm.policy(false);
    tpm.policy_pcr(trial, 7).unwrap();
    let policy = tpm.policy_digest(trial);
    let sealed = tpm.seal(KEPT, SECRET, b"", &policy);

    let open = |tpm: &mut Engine| {
        let object = tpm.load(KEPT, &sealed)?;
        let session = tpm.policy(true);
        tpm.policy_pcr(session, 7)?;
        let secret = tpm.unseal(object, By::Policy(session));
        tpm.flush(object);
        tpm.flush(session);
        secret
    };
    assert_eq!(open(&mut tpm).unwrap(), SECRET);
    // Without its policy it doesn't come out at all.
    let object = tpm.load(KEPT, &sealed).unwrap();
    assert!(tpm.unseal(object, ANYBODY).is_err());
    drop(tpm);
    for orderly in [false, true] {
        let mut tpm = started(&disk);
        // The firmware measured nothing yet.
        assert_eq!(open(&mut tpm).map_err(plain), Err(POLICY_FAIL));
        tpm.extend(7, &[1; 32]).unwrap();
        assert_eq!(open(&mut tpm).unwrap(), SECRET);
        // And then something else, which can't be taken back.
        tpm.extend(7, &[2; 32]).unwrap();
        assert_eq!(open(&mut tpm).map_err(plain), Err(POLICY_FAIL));
        if orderly {
            tpm.shutdown(CLEAR).unwrap();
        }
    }
    // Another machine's TPM can't do anything with it.
    let mut other = started(&nothing());
    let parent = other.storage_key();
    assert!(other.load(parent, &sealed).is_err());
}

/// Each wrong guess is on the disk before its answer, so ending the process doesn't give new ones. It costs one
/// more instead, as in every TPM that loses its power after somebody showed it a password.
#[test]
fn guesses_are_counted_over_every_kind_of_end() {
    let mut disk = nothing();
    let mut tpm = started(&disk);
    let parent = tpm.storage_key();
    keep(&mut tpm, parent).unwrap();
    let sealed = tpm.seal(KEPT, SECRET, b"right", b"");
    // More than there are at first, so that there is something to count.
    tpm.ask(0x13a, &[LOCKOUT], &[ANYBODY], bytes().u32(9).u32(1000).u32(1000)).unwrap();
    let guess = |tpm: &mut Engine, password: &[u8]| {
        let object = tpm.load(KEPT, &sealed).unwrap();
        let secret = tpm.unseal(object, By::Password(password)).map_err(plain);
        tpm.flush(object);
        secret
    };
    let mut before = 0;
    for ends in ["killed", "shut down", "power cut", "goes on"].iter().cycle() {
        assert_eq!(tpm.property(0x20e), Some(before), "{ends}");
        let answer = guess(&mut tpm, b"wrong");
        if before == 9 {
            assert_eq!(answer, Err(LOCKED_OUT));
            break;
        }
        assert_eq!(answer, Err(AUTH_FAIL));
        assert_eq!(tpm.property(0x20e), Some(before + 1));
        before += 1;
        match *ends {
            "goes on" => continue,
            "shut down" => tpm.shutdown(CLEAR).unwrap(),
            "power cut" => disk = disk.power_cuts().next().unwrap(),
            _ => {}
        }
        drop(tpm);
        tpm = started(&disk);
        if *ends != "shut down" && before < 9 {
            before += 1;
        }
    }
    for _ in 0..2 {
        drop(tpm);
        tpm = started(&disk);
        assert_eq!(guess(&mut tpm, b"right"), Err(LOCKED_OUT));
    }
    // The owner can end that.
    tpm.ask(0x139, &[LOCKOUT], &[ANYBODY], bytes()).unwrap();
    assert_eq!(guess(&mut tpm, b"right").unwrap(), SECRET);
}

#[test]
fn a_cleared_tpm_has_nothing_of_its_owner_left() {
    let disk = nothing();
    let mut tpm = started(&disk);
    let parent = tpm.storage_key();
    keep(&mut tpm, parent).unwrap();
    let sealed = tpm.seal(KEPT, SECRET, b"", b"");
    tpm.nv_define(INDEX, ORDINARY, 8).unwrap();
    tpm.nv_write(INDEX, b"12345678").unwrap();
    let (key, endorsement) = tpm.primary(ENDORSEMENT, &endorsement_template()).unwrap();
    tpm.flush(key);
    tpm.ask(0x129, &[OWNER], &[ANYBODY], bytes().sized(b"mine")).unwrap();
    assert!(tpm.clear(OWNER).is_err());
    tpm.clear(LOCKOUT).unwrap();
    for _ in 0..2 {
        assert_eq!(tpm.handles(0x8100_0000), []);
        assert_eq!(tpm.handles(0x0100_0000), []);
        // Its password is gone too, and what was sealed under the old seed stays shut.
        let parent = tpm.storage_key();
        assert!(tpm.load(parent, &sealed).is_err());
        tpm.flush(parent);
        // It is still the same TPM.
        let (key, same) = tpm.primary(ENDORSEMENT, &endorsement_template()).unwrap();
        tpm.flush(key);
        assert!(same == endorsement);
        drop(tpm);
        tpm = started(&disk);
    }
}

#[test]
fn indexes_and_counters_are_there_after_the_process_was_killed() {
    let disk = nothing();
    let mut tpm = started(&disk);
    tpm.nv_define(INDEX, ORDINARY, 2048).unwrap();
    tpm.nv_write(INDEX, &[7; 1024]).unwrap();
    tpm.nv_define(INDEX + 1, COUNTER, 8).unwrap();
    let counter = |tpm: &mut Engine| Answer(&tpm.nv_read(INDEX + 1, 8).unwrap()).u64();
    tpm.nv_increment(INDEX + 1).unwrap();
    let mut last = counter(&mut tpm);
    for _ in 0..3 {
        drop(tpm);
        tpm = started(&disk);
        assert_eq!(tpm.nv_read(INDEX, 1024).unwrap(), [7; 1024]);
        assert_eq!(counter(&mut tpm), last);
        tpm.nv_increment(INDEX + 1).unwrap();
        last += 1;
        assert_eq!(counter(&mut tpm), last);
    }
    tpm.ask(0x122, &[OWNER, INDEX], &[ANYBODY], bytes()).unwrap();
    drop(tpm);
    assert_eq!(started(&disk).handles(0x0100_0000), [INDEX + 1]);
}

/// A guest is never told that something is saved when it isn't.
#[test]
fn a_save_that_fails_stops_the_tpm_until_the_machine_is_reset() {
    let disk = nothing();
    let mut tpm = started(&disk);
    tpm.nv_define(INDEX, ORDINARY, 8).unwrap();
    tpm.nv_write(INDEX, b"the last").unwrap();
    for fault in [Fault::Write(0), Fault::Write(9), Fault::Flush] {
        disk.fail(fault);
        assert_eq!(tpm.nv_write(INDEX, b"not this"), Err(FAILURE), "{fault:?}");
        assert!(!tpm.saved());
        // Not even what would need no disk, and also not once there is room again.
        disk.fail(None);
        assert_eq!(tpm.ask(0x17b, &[], &[], bytes().u16(8)), Err(FAILURE));
        tpm.reset();
        assert!(tpm.saved());
        tpm.startup(CLEAR).unwrap();
        assert_eq!(tpm.nv_read(INDEX, 8).unwrap(), b"the last");
        tpm.nv_write(INDEX, b"the next").unwrap();
        tpm.nv_write(INDEX, b"the last").unwrap();
        for cut in disk.power_cuts() {
            drop(tpm);
            tpm = started(&cut);
            assert_eq!(tpm.nv_read(INDEX, 8).unwrap(), b"the last");
        }
        drop(tpm);
        tpm = started(&disk);
    }
}

#[test]
fn a_new_tpm_that_cannot_be_saved_is_none() {
    // Two saves, of two steps each.
    for steps in 0..4 {
        let disk = nothing();
        let (file, found) = StateFile::over(Box::new(disk.clone()), Kind::Full).unwrap();
        disk.fail(Fault::After(steps));
        assert!(Engine::start(file, found).is_err());
        disk.fail(None);
        // The next start makes one, unless Windows brought the first to the disk after all.
        for cut in disk.power_cuts().take(4) {
            started(&cut).storage_key();
        }
    }
}

/// A TPM that was there once is never replaced by a new one, whichever half of its file is damaged.
#[test]
fn a_damaged_file_gives_the_same_tpm_or_none() {
    let disk = nothing();
    let mut tpm = start(&disk);
    let bytes = disk.cached();
    tpm.startup(CLEAR).unwrap();
    let (_, identity) = tpm.primary(ENDORSEMENT, &endorsement_template()).unwrap();
    drop(tpm);
    let places = [4096, 4096 + (68 << 10)];
    for at in places {
        let mut bytes = bytes.clone();
        bytes[at + 100] ^= 1;
        let mut tpm = started(&Disk::of(bytes));
        assert!(tpm.primary(ENDORSEMENT, &endorsement_template()).unwrap().1 == identity, "{at}");
    }
    let mut both = bytes.clone();
    places.iter().for_each(|at| both[at + 100] ^= 1);
    assert!(refused(&Disk::of(both)).contains("neither"));
}

/// Only what TCG's code changes is written. A guest that only looks keeps the disk quiet.
#[test]
fn looking_writes_nothing() {
    let disk = nothing();
    let mut tpm = started(&disk);
    tpm.pcr(0);
    let before = disk.cached();
    for n in 0..20 {
        tpm.pcr(n);
        tpm.extend(16, &[n as u8; 32]).unwrap();
        tpm.clock();
        tpm.ask(0x17b, &[], &[], bytes().u16(8)).unwrap();
        tpm.property(0x100);
    }
    assert!(disk.cached() == before);
}

fn refused(disk: &Disk) -> String {
    let before = disk.cached();
    let why = match StateFile::over(Box::new(disk.clone()), Kind::Full) {
        Ok((file, found)) => Engine::start(file, found).err().expect("refused").to_string(),
        Err(error) => error.to_string(),
    };
    assert!(disk.cached() == before, "it was written to");
    why
}

#[test]
fn a_state_from_another_version_is_refused() {
    let disk = nothing();
    drop(started(&disk));
    let (_, found) = StateFile::over(Box::new(disk.clone()), Kind::Full).unwrap();
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut state = found.state.clone();
        change(&mut state);
        refused(&Disk::new(Kind::Full, &state))
    };
    for number in 0..12 {
        assert!(with(&|state| state[number * 4] ^= 1).contains("another version"), "{number}");
    }
    assert!(with(&|state| state.truncate(40)).contains("too short"));
    assert!(with(&|state| state.resize(48 + 65537, 0)).contains("another version"));
    // The built-in TPM's.
    assert!(refused(&Disk::of(Disk::new(Kind::Builtin, b"").cached())).contains("another kind"));
}

/// The clock goes on after an orderly end. After any other it may show a time again that it has shown, and says so.
#[test]
fn the_clock_says_when_it_may_be_behind() {
    let disk = nothing();
    let mut tpm = started(&disk);
    let first = tpm.clock();
    assert!(first.time < 60_000 && first.safe, "{first:?}");
    tpm.shutdown(CLEAR).unwrap();
    drop(tpm);
    let mut tpm = started(&disk);
    let second = tpm.clock();
    assert!(second.safe && second.clock >= first.clock && second.resets == first.resets + 1, "{second:?}");
    drop(tpm);
    // Killed. The clock in the state is no further behind than this.
    const BEHIND: u64 = 1 << 22;
    let mut tpm = started(&disk);
    let third = tpm.clock();
    assert!(!third.safe && third.clock + BEHIND > second.clock, "{third:?}");
    tpm.shutdown(CLEAR).unwrap();
    drop(tpm);
    // One of the two states is lost, and nobody knows which was the last. An older one may be further behind, so
    // the clock is put forward.
    let mut bytes = disk.cached();
    let place = bytes.len() - (68 << 10);
    for at in [4096, place] {
        let mut bytes = std::mem::replace(&mut bytes, disk.cached());
        bytes[at + 100] ^= 1;
        let mut tpm = started(&Disk::of(bytes));
        let after = tpm.clock();
        assert!(!after.safe && after.clock > third.clock, "{after:?}");
    }
}

/// The guest sleeps, and the machine is started again for it.
#[test]
fn a_guest_that_slept_finds_its_pcrs_and_sessions() {
    let disk = nothing();
    let mut tpm = started(&disk);
    tpm.extend(4, &[1; 32]).unwrap();
    let pcr = tpm.pcr(4);
    tpm.shutdown(STATE).unwrap();
    drop(tpm);
    let mut tpm = start(&disk);
    tpm.startup(STATE).unwrap();
    assert_eq!(tpm.pcr(4), pcr);
    // Something happened after it: there is nothing to come back to.
    tpm.shutdown(STATE).unwrap();
    tpm.extend(4, &[1; 32]).unwrap();
    drop(tpm);
    let mut tpm = start(&disk);
    assert!(tpm.startup(STATE).is_err());
    tpm.startup(CLEAR).unwrap();
    assert_eq!(tpm.pcr(4), [0; 32]);
}
