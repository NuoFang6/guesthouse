// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The built-in TPM with a file for its state: what it remembers, when that is on the disk, and who may read
//! and write its NV indexes.

use std::path::{Path, PathBuf};

use std::sync::Arc;

use guesthouse_tpm::state::disk::{Disk, Fault};
use guesthouse_tpm::state::{Kind, StateFile};

use super::crypto::{hmac_sha256_parts, kdfa_sha256, sha256};
use super::kept::{CLOCK_STEP, Keeper, Kept, Leave};
use super::nv::{self, NvIndex};
use super::proto::*;
use super::storage::push_tpm2b;
use super::tests_builtin::build_linux_null_primary_public_template;
use super::{BuiltinTpm2Backend, TpmBackend, TpmCrb};

const INDEX: u32 = 0x0150_0001;
const OWNER_RW: u32 = 0x0002_0002;
const AUTH_RW: u32 = 0x0004_0004;
const NO_DA: u32 = 1 << 25;

struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Self {
        let folder = Self(tempfile::tempdir().unwrap());
        BuiltinTpm2Backend::make_state(&folder.path()).unwrap();
        folder
    }

    fn path(&self) -> PathBuf {
        self.0.path().join("tpm.state")
    }

    /// The machine starts, after whatever ended it before.
    fn power_on(&self) -> BuiltinTpm2Backend {
        BuiltinTpm2Backend::open(&self.path()).unwrap()
    }

    fn started(&self) -> BuiltinTpm2Backend {
        let tpm = self.power_on();
        startup(&tpm, TPM_SU_CLEAR).unwrap();
        tpm
    }

    /// What is on the disk now, with the TPM still running.
    fn on_disk(&self) -> Kept {
        kept_on(&Disk::of(std::fs::read(self.path()).unwrap()))
    }
}

fn kept_on(disk: &Disk) -> Kept {
    StateFile::over(Box::new(disk.clone()), Kind::Builtin).and_then(Keeper::with).unwrap().kept
}

/// A TPM on a disk that a test can make fail.
fn on(disk: &Disk) -> BuiltinTpm2Backend {
    BuiltinTpm2Backend::over(Box::new(disk.clone())).unwrap()
}

fn new_disk() -> Disk {
    Disk::of(std::fs::read(Folder::new().path()).unwrap())
}

/// The answer after its header, or the code it was refused with.
fn send(tpm: &BuiltinTpm2Backend, tag: u16, cc: u32, body: &[u8]) -> Result<Vec<u8>, u32> {
    let mut command = tag.to_be_bytes().to_vec();
    command.extend_from_slice(&(10 + body.len() as u32).to_be_bytes());
    command.extend_from_slice(&cc.to_be_bytes());
    command.extend_from_slice(body);
    let answer = tpm.execute(&command);
    match u32::from_be_bytes(answer[6..10].try_into().unwrap()) {
        TPM_RC_SUCCESS => Ok(answer[10..].to_vec()),
        rc => Err(rc),
    }
}

fn plain(tpm: &BuiltinTpm2Backend, cc: u32, body: &[u8]) -> Result<Vec<u8>, u32> {
    send(tpm, TPM_ST_NO_SESSIONS, cc, body)
}

/// With `password` for the first of `handles`.
fn with(
    tpm: &BuiltinTpm2Backend,
    cc: u32,
    handles: &[u32],
    password: &[u8],
    params: &[u8],
) -> Result<Vec<u8>, u32> {
    let mut body: Vec<u8> = handles.iter().flat_map(|handle| handle.to_be_bytes()).collect();
    body.extend_from_slice(&(9 + password.len() as u32).to_be_bytes());
    body.extend_from_slice(&TPM_RS_PW.to_be_bytes());
    push_tpm2b(&mut body, &[]);
    body.push(0);
    push_tpm2b(&mut body, password);
    body.extend_from_slice(params);
    send(tpm, TPM_ST_SESSIONS, cc, &body)
}

fn startup(tpm: &BuiltinTpm2Backend, how: u16) -> Result<Vec<u8>, u32> {
    plain(tpm, TPM2_CC_STARTUP, &how.to_be_bytes())
}

fn shutdown(tpm: &BuiltinTpm2Backend, how: u16) {
    plain(tpm, TPM2_CC_SHUTDOWN, &how.to_be_bytes()).unwrap();
}

fn definition(index: u32, attributes: u32, auth: &[u8], size: u16) -> Vec<u8> {
    let mut public = index.to_be_bytes().to_vec();
    public.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
    public.extend_from_slice(&attributes.to_be_bytes());
    push_tpm2b(&mut public, &[]);
    public.extend_from_slice(&size.to_be_bytes());
    let mut params = Vec::new();
    push_tpm2b(&mut params, auth);
    push_tpm2b(&mut params, &public);
    params
}

fn define(tpm: &BuiltinTpm2Backend, index: u32, attributes: u32, auth: &[u8], size: u16) -> Result<(), u32> {
    let params = definition(index, attributes, auth, size);
    with(tpm, TPM2_CC_NV_DEFINE_SPACE, &[TPM_RH_OWNER], &[], &params).map(drop)
}

fn write(tpm: &BuiltinTpm2Backend, by: u32, password: &[u8], data: &[u8], offset: u16) -> Result<(), u32> {
    let mut params = Vec::new();
    push_tpm2b(&mut params, data);
    params.extend_from_slice(&offset.to_be_bytes());
    with(tpm, TPM2_CC_NV_WRITE, &[by, INDEX], password, &params).map(drop)
}

fn read(tpm: &BuiltinTpm2Backend, by: u32, password: &[u8], size: u16, offset: u16) -> Result<Vec<u8>, u32> {
    let params = [size.to_be_bytes(), offset.to_be_bytes()].concat();
    let answer = with(tpm, TPM2_CC_NV_READ, &[by, INDEX], password, &params)?;
    // After the size of the parameters and that of the data.
    Ok(answer[6..6 + usize::from(size)].to_vec())
}

/// The name of the key made from a hierarchy's seed: the same one as long as the seed is the same.
fn key_of(tpm: &BuiltinTpm2Backend, hierarchy: u32) -> Vec<u8> {
    let mut params = Vec::new();
    push_tpm2b(&mut params, &[0; 4]);
    push_tpm2b(&mut params, &build_linux_null_primary_public_template());
    params.extend_from_slice(&[0; 6]);
    let answer = with(tpm, TPM2_CC_CREATE_PRIMARY, &[hierarchy], &[], &params).unwrap();
    let handle = answer[..4].to_vec();
    let public = usize::from(u16::from_be_bytes([answer[8], answer[9]]));
    plain(tpm, TPM2_CC_FLUSH_CONTEXT, &handle).unwrap();
    answer[10..10 + public].to_vec()
}

fn extend(tpm: &BuiltinTpm2Backend, pcr: u32) {
    let params = [&1u32.to_be_bytes()[..], &TPM_ALG_SHA256.to_be_bytes(), &[7; 32]].concat();
    with(tpm, TPM2_CC_PCR_EXTEND, &[pcr], &[], &params).unwrap();
}

fn pcrs(tpm: &BuiltinTpm2Backend) -> Vec<u8> {
    plain(tpm, TPM2_CC_PCR_READ, &[0, 0, 0, 1, 0, 11, 3, 0xff, 0xff, 0xff]).unwrap()
}

/// A new session of this kind: its handle, and the TPM's nonce.
fn session(tpm: &BuiltinTpm2Backend, kind: u8) -> (Vec<u8>, Vec<u8>) {
    bound_session(tpm, kind, TPM_RH_NULL).unwrap()
}

fn bound_session(tpm: &BuiltinTpm2Backend, kind: u8, bind: u32) -> Result<(Vec<u8>, Vec<u8>), u32> {
    let mut start = [TPM_RH_NULL.to_be_bytes(), bind.to_be_bytes()].concat();
    push_tpm2b(&mut start, &[1; 16]);
    push_tpm2b(&mut start, &[]);
    start.push(kind);
    start.extend_from_slice(&TPM_ALG_NULL.to_be_bytes());
    start.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
    let answer = plain(tpm, TPM2_CC_START_AUTH_SESSION, &start)?;
    Ok((answer[..4].to_vec(), answer[6..].to_vec()))
}

/// A write to the index that is proven with `key` in a session, as it goes over the wire.
fn signed_write(tpm: &BuiltinTpm2Backend, session: &[u8], nonce: &[u8], key: &[u8], data: &[u8]) -> Vec<u8> {
    let public = plain(tpm, TPM2_CC_NV_READ_PUBLIC, &INDEX.to_be_bytes()).unwrap();
    let name = &public[2 + 14 + 2..];
    let mut params = Vec::new();
    push_tpm2b(&mut params, data);
    params.extend_from_slice(&[0, 0]);
    let command = [&TPM2_CC_NV_WRITE.to_be_bytes()[..], name, name, &params].concat();
    let mut proof = session.to_vec();
    push_tpm2b(&mut proof, &[1; 16]);
    proof.push(TPMA_SESSION_CONTINUESESSION);
    push_tpm2b(&mut proof, &hmac_sha256_parts(key, &[&sha256(&command), &[1; 16], nonce, &[1]]));
    let mut body = [INDEX.to_be_bytes(), INDEX.to_be_bytes()].concat();
    body.extend_from_slice(&(proof.len() as u32).to_be_bytes());
    body.extend_from_slice(&proof);
    body.extend_from_slice(&params);
    body
}

fn send_write(tpm: &BuiltinTpm2Backend, body: &[u8]) -> Result<(), u32> {
    send(tpm, TPM_ST_SESSIONS, TPM2_CC_NV_WRITE, body).map(drop)
}

#[derive(Debug, PartialEq)]
struct Clock {
    clock: u64,
    resets: u32,
    restarts: u32,
    safe: bool,
}

fn clock(tpm: &BuiltinTpm2Backend) -> Clock {
    let answer = plain(tpm, TPM2_CC_READ_CLOCK, &[]).unwrap();
    Clock {
        clock: u64::from_be_bytes(answer[8..16].try_into().unwrap()),
        resets: u32::from_be_bytes(answer[16..20].try_into().unwrap()),
        restarts: u32::from_be_bytes(answer[20..24].try_into().unwrap()),
        safe: answer[24] == 1,
    }
}

#[test]
fn a_tpm_is_the_same_one_after_a_new_start_of_the_vmm() {
    let folder = Folder::new();
    let hierarchies = [TPM_RH_OWNER, TPM_RH_ENDORSEMENT, TPM_RH_PLATFORM];
    let tpm = folder.started();
    let keys = hierarchies.map(|hierarchy| key_of(&tpm, hierarchy));
    let null = key_of(&tpm, TPM_RH_NULL);
    define(&tpm, INDEX, OWNER_RW, &[], 8).unwrap();
    write(&tpm, TPM_RH_OWNER, &[], b"remember", 0).unwrap();
    // Killed: nothing tells the TPM.
    drop(tpm);

    let tpm = folder.started();
    assert!(keys == hierarchies.map(|hierarchy| key_of(&tpm, hierarchy)));
    assert!(null != key_of(&tpm, TPM_RH_NULL), "this one is new at each start");
    assert_eq!(read(&tpm, TPM_RH_OWNER, &[], 8, 0).unwrap(), b"remember");
    drop(tpm);

    // Another file is another TPM, and so is one without a file.
    let other = Folder::new();
    assert!(keys[0] != key_of(&other.started(), TPM_RH_OWNER));
    assert!(keys[0] != key_of(&BuiltinTpm2Backend::new(), TPM_RH_OWNER));
}

#[test]
fn each_change_is_on_the_disk_before_its_answer() {
    let folder = Folder::new();
    let tpm = folder.started();
    assert_eq!(folder.on_disk().reset_count, 1);
    define(&tpm, INDEX, OWNER_RW, &[], 4).unwrap();
    assert!(folder.on_disk().nv[&INDEX].data == [0xff; 4]);
    write(&tpm, TPM_RH_OWNER, &[], b"ab", 1).unwrap();
    assert!(folder.on_disk().nv[&INDEX].data == [0xff, b'a', b'b', 0xff]);
    shutdown(&tpm, TPM_SU_CLEAR);
    assert!(folder.on_disk().leave == Leave::Clear);
    with(&tpm, TPM2_CC_NV_UNDEFINE_SPACE, &[TPM_RH_OWNER, INDEX], &[], &[]).unwrap();
    let kept = folder.on_disk();
    assert!(kept.nv.is_empty() && kept.leave == Leave::None);
    // What changes nothing that lasts doesn't write.
    let before = std::fs::read(folder.path()).unwrap();
    extend(&tpm, 7);
    key_of(&tpm, TPM_RH_OWNER);
    clock(&tpm);
    assert!(std::fs::read(folder.path()).unwrap() == before);
}

#[test]
fn a_change_that_cannot_be_saved_is_not_promised() {
    for fault in [Fault::Write(0), Fault::Write(1), Fault::Write(99), Fault::Flush] {
        let disk = new_disk();
        let tpm = on(&disk);
        startup(&tpm, TPM_SU_CLEAR).unwrap();
        define(&tpm, INDEX, OWNER_RW, &[], 1000).unwrap();
        write(&tpm, TPM_RH_OWNER, &[], &[1; 1000], 0).unwrap();
        disk.fail(fault);
        assert_eq!(write(&tpm, TPM_RH_OWNER, &[], &[2; 1000], 0), Err(TPM_RC_FAILURE));
        // Nothing more comes from it, or a guest might build on what isn't there after the next start.
        assert_eq!(read(&tpm, TPM_RH_OWNER, &[], 8, 0), Err(TPM_RC_FAILURE));
        assert_eq!(plain(&tpm, TPM2_CC_GET_RANDOM, &[0, 8]), Err(TPM_RC_FAILURE));
        let shown = tpm.with_keeper(|keeper| keeper.clock());

        // The guest restarts, and the disk works again. All of the new state may be in the host's cache, but
        // the TPM goes on from what is on the disk, and at no moment is that lost.
        disk.fail(None);
        tpm.reset().unwrap();
        disk.fail(Fault::Flush);
        assert_eq!(startup(&tpm, TPM_SU_CLEAR), Err(TPM_RC_FAILURE));
        for cut in disk.power_cuts() {
            assert!(kept_on(&cut).nv[&INDEX].data == [1; 1000], "{fault:?}");
        }
        disk.fail(None);
        tpm.reset().unwrap();
        startup(&tpm, TPM_SU_CLEAR).unwrap();
        assert_eq!(read(&tpm, TPM_RH_OWNER, &[], 1000, 0).unwrap(), [1; 1000], "{fault:?}");
        assert!(clock(&tpm).clock >= shown, "the clock never goes back");
        assert!(disk.power_cuts().all(|cut| kept_on(&cut).nv[&INDEX].data == [1; 1000]));
    }
}

#[test]
fn a_machine_that_ends_says_whether_its_tpm_is_saved() {
    let disk = new_disk();
    let tpm = Arc::new(on(&disk));
    let crb = TpmCrb::new(tpm.clone());
    startup(&tpm, TPM_SU_CLEAR).unwrap();
    assert!(crb.shutdown());
    tpm.reset().unwrap();
    disk.fail(Fault::Flush);
    startup(&tpm, TPM_SU_CLEAR).unwrap_err();
    assert!(!crb.shutdown());
    assert!(TpmCrb::new(Arc::new(BuiltinTpm2Backend::new())).shutdown(), "nothing to save");
}

#[test]
fn it_starts_once_and_first_of_all() {
    let folder = Folder::new();
    let tpm = folder.power_on();
    assert_eq!(plain(&tpm, TPM2_CC_GET_RANDOM, &[0, 8]), Err(TPM_RC_INITIALIZE));
    assert_eq!(startup(&tpm, 2), Err(0x1c4));
    startup(&tpm, TPM_SU_CLEAR).unwrap();
    assert_eq!(startup(&tpm, TPM_SU_CLEAR), Err(TPM_RC_INITIALIZE));
    // It is still there after a shutdown, as the guest may change its mind.
    shutdown(&tpm, TPM_SU_CLEAR);
    plain(&tpm, TPM2_CC_GET_RANDOM, &[0, 8]).unwrap();
    assert_eq!(startup(&tpm, TPM_SU_CLEAR), Err(TPM_RC_INITIALIZE));
    tpm.reset().unwrap();
    assert_eq!(plain(&tpm, TPM2_CC_GET_RANDOM, &[0, 8]), Err(TPM_RC_INITIALIZE));
    startup(&tpm, TPM_SU_CLEAR).unwrap();
}

/// The same for a guest's restart, which only resets the TPM, and for a new process.
#[test]
fn a_restart_counts_and_forgets_the_measurements() {
    for new_process in [false, true] {
        let folder = Folder::new();
        let mut tpm = folder.started();
        let fresh = pcrs(&tpm);
        define(&tpm, INDEX, OWNER_RW, &[], 8).unwrap();
        write(&tpm, TPM_RH_OWNER, &[], b"remember", 0).unwrap();
        let mut last = 0;
        for resets in 1..=3 {
            let now = clock(&tpm);
            assert_eq!((now.resets, now.restarts), (resets, 0));
            assert!(now.clock >= last, "the clock never goes back");
            last = now.clock;
            extend(&tpm, 0);
            assert!(pcrs(&tpm) != fresh);
            shutdown(&tpm, TPM_SU_CLEAR);
            if new_process {
                drop(tpm);
                tpm = folder.power_on();
            } else {
                tpm.reset().unwrap();
            }
            // Nothing to go back to: a guest can't keep the measurements of its last start like this.
            assert_eq!(startup(&tpm, TPM_SU_STATE), Err(0x1c4));
            startup(&tpm, TPM_SU_CLEAR).unwrap();
            assert!(pcrs(&tpm) == fresh);
            assert_eq!(read(&tpm, TPM_RH_OWNER, &[], 8, 0).unwrap(), b"remember");
        }
    }
}

#[test]
fn a_sleeping_guest_finds_its_measurements_and_contexts_again() {
    let folder = Folder::new();
    let tpm = folder.started();
    for pcr in [0, 7, 15, 16, 23] {
        extend(&tpm, pcr);
    }
    let null = key_of(&tpm, TPM_RH_NULL);
    let asleep = pcrs(&tpm);
    shutdown(&tpm, TPM_SU_STATE);
    // Only looking doesn't spoil it.
    assert!(pcrs(&tpm) == asleep);
    drop(tpm);

    let tpm = folder.power_on();
    startup(&tpm, TPM_SU_STATE).unwrap();
    assert!(null == key_of(&tpm, TPM_RH_NULL));
    let now = clock(&tpm);
    assert_eq!((now.resets, now.restarts, now.safe), (1, 1, true));
    // The counter, the selection and the number of digests come before them, and each has its size.
    let digest = |all: &[u8], pcr: usize| all[4 + 10 + 4 + pcr * 34 + 2..][..32].to_vec();
    let awake = pcrs(&tpm);
    assert!(awake[..4] == asleep[..4], "the counter of changes goes on");
    for pcr in 0..16 {
        assert!(digest(&awake, pcr) == digest(&asleep, pcr), "PCR {pcr}");
    }
    for pcr in 16..24 {
        assert!(digest(&awake, pcr) == [0; 32], "PCR {pcr}");
    }
    // That state was good for one start.
    drop(tpm);
    assert_eq!(startup(&folder.power_on(), TPM_SU_STATE), Err(0x1c4));
}

#[test]
fn a_saved_state_is_void_once_something_changes() {
    let folder = Folder::new();
    let tpm = folder.started();
    shutdown(&tpm, TPM_SU_STATE);
    // Measured after that, which a start from the saved state would hide.
    extend(&tpm, 7);
    drop(tpm);
    let tpm = folder.power_on();
    assert_eq!(startup(&tpm, TPM_SU_STATE), Err(0x1c4));
    startup(&tpm, TPM_SU_CLEAR).unwrap();
}

#[test]
fn a_hibernated_guest_restarts_with_its_contexts_and_new_measurements() {
    let folder = Folder::new();
    let tpm = folder.started();
    let (fresh, null) = (pcrs(&tpm), key_of(&tpm, TPM_RH_NULL));
    extend(&tpm, 0);
    shutdown(&tpm, TPM_SU_STATE);
    drop(tpm);
    let tpm = folder.started();
    assert!(null == key_of(&tpm, TPM_RH_NULL));
    let now = clock(&tpm);
    assert_eq!((now.resets, now.restarts), (1, 1));
    assert!(pcrs(&tpm)[14..] == fresh[14..], "all but the counter of changes");
}

#[test]
fn the_clock_goes_on_and_says_when_it_may_repeat_itself() {
    let folder = Folder::new();
    let tpm = folder.started();
    assert!(clock(&tpm).safe, "a new one has shown nothing yet");
    drop(tpm);
    let tpm = folder.started();
    assert!(!clock(&tpm).safe);
    tpm.with_keeper(|keeper| keeper.turn_clock(CLOCK_STEP));
    let before = clock(&tpm);
    assert!(before.safe && before.clock >= CLOCK_STEP);
    // Reading it was enough to save it, once in a step.
    assert!(folder.on_disk().clock >= CLOCK_STEP);
    tpm.with_keeper(|keeper| keeper.turn_clock(CLOCK_STEP / 2));
    let lost = clock(&tpm).clock;
    drop(tpm);
    // Killed. It goes back to what is in the file, says so, and stops saying so only when it is past
    // everything it can have shown before.
    let tpm = folder.started();
    let now = clock(&tpm);
    assert!(now.clock < lost && now.clock >= before.clock && !now.safe, "{now:?}");
    tpm.with_keeper(|keeper| keeper.turn_clock(CLOCK_STEP / 2));
    assert!(!clock(&tpm).safe);
    tpm.with_keeper(|keeper| keeper.turn_clock(CLOCK_STEP / 2));
    let now = clock(&tpm);
    assert!(now.safe && now.clock > lost, "{now:?}");
    shutdown(&tpm, TPM_SU_CLEAR);
    drop(tpm);
    let after = clock(&folder.started());
    assert!(after.safe && after.clock >= now.clock, "{after:?}");
}

/// After a shutdown the guest can still read the clock, and the next start says that it is safe.
#[test]
fn a_time_shown_after_the_shutdown_is_never_shown_again() {
    for how in [TPM_SU_CLEAR, TPM_SU_STATE] {
        let folder = Folder::new();
        let tpm = folder.started();
        shutdown(&tpm, how);
        tpm.with_keeper(|keeper| keeper.turn_clock(CLOCK_STEP / 2));
        let shown = clock(&tpm);
        drop(tpm);
        let tpm = folder.power_on();
        // Reading it was no change either.
        startup(&tpm, how).unwrap();
        let now = clock(&tpm);
        assert!(now.safe && now.clock >= shown.clock, "{now:?} after {shown:?}");
    }
}

#[test]
fn the_clock_loses_nothing_when_much_is_saved() {
    let tpm = Folder::new().started();
    let start = std::time::Instant::now();
    let before = clock(&tpm).clock;
    while start.elapsed().as_millis() < 100 {
        tpm.with_keeper(Keeper::set_clock);
    }
    let passed = clock(&tpm).clock - before;
    assert!(passed >= 99, "{passed} ms of 100");
}

/// The newest state goes bad after the guest was told of it. What the older one says of the guest's leave and of
/// the clock was true then. Saves that fail after that change nothing about it.
#[test]
fn after_a_loss_the_older_state_is_not_taken_for_an_orderly_end() {
    let folder = Folder::new();
    let tpm = folder.started();
    shutdown(&tpm, TPM_SU_STATE);
    // Measured after that, which a start from the saved state would hide. The last state says so.
    extend(&tpm, 7);
    drop(tpm);
    let mut bytes = std::fs::read(folder.path()).unwrap();
    let number = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let newest = if number(4096) > number(36864) { 4096 } else { 36864 };
    bytes[newest + 100] ^= 1;
    for failed_saves in 0..3 {
        let disk = Disk::of(bytes.clone());
        let tpm = on(&disk);
        for _ in 0..failed_saves {
            disk.fail(Fault::Flush);
            assert_eq!(startup(&tpm, TPM_SU_CLEAR), Err(TPM_RC_FAILURE));
            disk.fail(None);
            tpm.reset().unwrap();
        }
        assert_eq!(startup(&tpm, TPM_SU_STATE), Err(0x1c4), "{failed_saves}");
        startup(&tpm, TPM_SU_CLEAR).unwrap();
        assert!(!clock(&tpm).safe, "{failed_saves}");
        // Nobody knows how far the clock had got, so waiting doesn't help.
        tpm.with_keeper(|keeper| keeper.turn_clock(CLOCK_STEP * 3));
        assert!(!clock(&tpm).safe, "{failed_saves}");
        shutdown(&tpm, TPM_SU_CLEAR);
        tpm.reset().unwrap();
        startup(&tpm, TPM_SU_CLEAR).unwrap();
        assert!(!clock(&tpm).safe, "{failed_saves}");
    }
}

#[test]
fn a_command_with_too_much_in_it_changes_nothing() {
    let folder = Folder::new();
    let tpm = folder.started();
    let extra = [definition(INDEX, OWNER_RW, &[], 8), vec![0]].concat();
    assert_eq!(with(&tpm, TPM2_CC_NV_DEFINE_SPACE, &[TPM_RH_OWNER], &[], &extra), Err(0x2d5));
    assert!(folder.on_disk().nv.is_empty());
    define(&tpm, INDEX, OWNER_RW, &[], 8).unwrap();
    write(&tpm, TPM_RH_OWNER, &[], b"precious", 0).unwrap();
    let undefine = [TPM_RH_OWNER, INDEX];
    assert_eq!(with(&tpm, TPM2_CC_NV_UNDEFINE_SPACE, &undefine, &[], &[0]), Err(TPM_RC_SIZE));
    let long = [&[0, 8][..], b"12345678", &[0, 0, 0]].concat();
    assert_eq!(with(&tpm, TPM2_CC_NV_WRITE, &undefine, &[], &long), Err(0x1d5));
    assert_eq!(read(&tpm, TPM_RH_OWNER, &[], 8, 0).unwrap(), b"precious");
}

/// Somebody without the password has seen a command go by, and the context of the session it was proven in.
#[test]
fn an_old_context_of_a_session_does_not_bring_an_old_command_back() {
    let folder = Folder::new();
    let tpm = folder.started();
    define(&tpm, INDEX, AUTH_RW | NO_DA, b"secret", 8).unwrap();
    write(&tpm, INDEX, b"secret", b"start...", 0).unwrap();
    let (session, nonce) = session(&tpm, TPM_SE_HMAC);
    let save = || plain(&tpm, TPM2_CC_CONTEXT_SAVE, &session).unwrap();
    let load = |context: &[u8]| plain(&tpm, TPM2_CC_CONTEXT_LOAD, context).map(drop);
    let first = save();
    load(&first).unwrap();
    assert_eq!(load(&first), Err(0x1cb), "it is loaded already");
    let old = signed_write(&tpm, &session, &nonce, b"secret", b"old data");
    send_write(&tpm, &old).unwrap();
    write(&tpm, INDEX, b"secret", b"new data", 0).unwrap();
    assert_eq!(send_write(&tpm, &old), Err(0x9a2));
    // Not while it is loaded, nor saved again, nor flushed. Only its last context is good, and only once.
    assert_eq!(load(&first), Err(0x1cb));
    let second = save();
    assert_eq!(load(&first), Err(0x1cb));
    load(&second).unwrap();
    let third = save();
    assert_eq!(load(&second), Err(0x1cb));
    plain(&tpm, TPM2_CC_FLUSH_CONTEXT, &session).unwrap();
    assert_eq!(load(&third), Err(0x1cb));
    assert_eq!(send_write(&tpm, &old), Err(TPM_RC_REFERENCE_S0));
    assert_eq!(read(&tpm, INDEX, b"secret", 8, 0).unwrap(), b"new data");
}

#[test]
fn a_saved_session_keeps_its_number_and_sleeps_with_the_guest() {
    let folder = Folder::new();
    let tpm = folder.started();
    let list = |tpm: &BuiltinTpm2Backend, from: u32| {
        let ask = [TPM_CAP_HANDLES.to_be_bytes(), from.to_be_bytes(), 100u32.to_be_bytes()].concat();
        plain(tpm, TPM2_CC_GET_CAPABILITY, &ask).unwrap()[9..].to_vec()
    };
    let (saved, _) = session(&tpm, TPM_SE_HMAC);
    let context = plain(&tpm, TPM2_CC_CONTEXT_SAVE, &saved).unwrap();
    let (loaded, _) = session(&tpm, TPM_SE_HMAC);
    assert!(saved != loaded, "or loading the context would replace another session");
    assert_eq!((list(&tpm, 0x0200_0000), list(&tpm, 0x0300_0000)), (loaded, saved.clone()));
    // Both count for the limit.
    for _ in 2..TPM_MAX_ACTIVE_SESSIONS {
        session(&tpm, TPM_SE_POLICY);
    }
    assert_eq!(bound_session(&tpm, TPM_SE_HMAC, TPM_RH_NULL), Err(TPM_RC_SESSION_MEMORY));
    shutdown(&tpm, TPM_SU_STATE);
    drop(tpm);

    let tpm = folder.power_on();
    startup(&tpm, TPM_SU_STATE).unwrap();
    assert_eq!((list(&tpm, 0x0200_0000), list(&tpm, 0x0300_0000)), (vec![], saved));
    plain(&tpm, TPM2_CC_CONTEXT_LOAD, &context).unwrap();
    // A start from the beginning forgets them.
    let (other, _) = session(&tpm, TPM_SE_HMAC);
    let context = plain(&tpm, TPM2_CC_CONTEXT_SAVE, &other).unwrap();
    tpm.reset().unwrap();
    startup(&tpm, TPM_SU_CLEAR).unwrap();
    assert!(list(&tpm, 0x0300_0000).is_empty());
    assert_eq!(plain(&tpm, TPM2_CC_CONTEXT_LOAD, &context), Err(TPM_RC_INTEGRITY));
}

#[test]
fn a_session_bound_to_an_index_has_its_password_in_the_key() {
    let folder = Folder::new();
    let tpm = folder.started();
    define(&tpm, INDEX, AUTH_RW | NO_DA, b"secret", 8).unwrap();
    write(&tpm, INDEX, b"secret", b"start...", 0).unwrap();
    let bound = |password: &[u8]| {
        let (session, nonce) = bound_session(&tpm, TPM_SE_HMAC, INDEX).unwrap();
        let key = kdfa_sha256(password, b"ATH", &nonce, &[1; 16], 256);
        (session, nonce, key)
    };
    let (session, nonce, key) = bound(b"secret");
    send_write(&tpm, &signed_write(&tpm, &session, &nonce, &key, b"bound...")).unwrap();
    assert_eq!(read(&tpm, INDEX, b"secret", 8, 0).unwrap(), b"bound...");
    let (session, nonce, key) = bound(b"");
    assert_eq!(send_write(&tpm, &signed_write(&tpm, &session, &nonce, &key, b"stranger")), Err(0x9a2));

    // The owner makes the index anew, with another password. Its name is the same.
    let (session, nonce, key) = bound(b"secret");
    with(&tpm, TPM2_CC_NV_UNDEFINE_SPACE, &[TPM_RH_OWNER, INDEX], &[], &[]).unwrap();
    assert_eq!(bound_session(&tpm, TPM_SE_HMAC, INDEX), Err(0x28b));
    define(&tpm, INDEX, AUTH_RW | NO_DA, b"another", 8).unwrap();
    write(&tpm, INDEX, b"another", b"start...", 0).unwrap();
    assert_eq!(send_write(&tpm, &signed_write(&tpm, &session, &nonce, &key, b"stranger")), Err(0x9a2));
    let both = [&key[..], b"another"].concat();
    send_write(&tpm, &signed_write(&tpm, &session, &nonce, &both, b"new user")).unwrap();
}

#[test]
fn a_context_shows_nothing_of_the_key_in_it() {
    let folder = Folder::new();
    let tpm = folder.started();
    let mut params = Vec::new();
    push_tpm2b(&mut params, &[0; 4]);
    push_tpm2b(&mut params, &build_linux_null_primary_public_template());
    params.extend_from_slice(&[0; 6]);
    let answer = with(&tpm, TPM2_CC_CREATE_PRIMARY, &[TPM_RH_OWNER], &[], &params).unwrap();
    let name = plain(&tpm, TPM2_CC_READ_PUBLIC, &answer[..4]).unwrap();
    let context = plain(&tpm, TPM2_CC_CONTEXT_SAVE, &answer[..4]).unwrap();
    // Not even its public part can be seen, which stands right after the private one.
    let public = &name[name.len() - 40..name.len() - 8];
    let parts = |bytes: &[u8]| bytes.windows(8).any(|part| name.windows(8).any(|other| part == other));
    assert!(parts(public) && !parts(&context[18 + 32..]));
    let again = plain(&tpm, TPM2_CC_CONTEXT_SAVE, &answer[..4]).unwrap();
    assert!(context[18 + 32..][..64] != again[18 + 32..][..64], "each has its own beginning");
    let loaded = plain(&tpm, TPM2_CC_CONTEXT_LOAD, &context).unwrap();
    assert_eq!(plain(&tpm, TPM2_CC_READ_PUBLIC, &loaded[..4]).unwrap(), name);
    for at in [18, 18 + 32, context.len() - 1] {
        let mut changed = context.clone();
        changed[at] ^= 1;
        assert_eq!(plain(&tpm, TPM2_CC_CONTEXT_LOAD, &changed), Err(TPM_RC_INTEGRITY), "{at}");
    }
}

/// What came with the file must not reach a TPM without one, on Linux and macOS above all.
#[test]
fn without_a_file_sessions_and_contexts_are_as_they_were() {
    let tpm = BuiltinTpm2Backend::new();
    startup(&tpm, TPM_SU_CLEAR).unwrap();
    let (first, nonce) = session(&tpm, TPM_SE_HMAC);
    let context = plain(&tpm, TPM2_CC_CONTEXT_SAVE, &first).unwrap();
    assert!(context.windows(32).any(|part| part == nonce), "not encrypted");
    assert_eq!(session(&tpm, TPM_SE_HMAC).0, first, "the number is free again");
    for _ in 0..2 {
        assert_eq!(plain(&tpm, TPM2_CC_CONTEXT_LOAD, &context).unwrap(), first);
    }
}

#[test]
fn an_index_opens_only_to_whom_its_attributes_name() {
    let folder = Folder::new();
    let tpm = folder.started();
    define(&tpm, INDEX, AUTH_RW | NO_DA, b"secret\0", 8).unwrap();
    assert_eq!(read(&tpm, INDEX, b"secret", 8, 0), Err(TPM_RC_NV_UNINITIALIZED));
    for wrong in [&b""[..], b"secre", b"Secret", b"secret!"] {
        assert_eq!(write(&tpm, INDEX, wrong, b"12345678", 0), Err(0x9a2), "{wrong:?}");
        assert_eq!(read(&tpm, INDEX, wrong, 8, 0), Err(0x9a2), "{wrong:?}");
    }
    write(&tpm, INDEX, b"secret", b"12345678", 0).unwrap();
    // Zeros at the end of a password don't count.
    assert_eq!(read(&tpm, INDEX, b"secret\0\0", 8, 0).unwrap(), b"12345678");
    for by in [TPM_RH_OWNER, TPM_RH_PLATFORM, TPM_RH_NULL, TPM_RH_ENDORSEMENT, INDEX + 1] {
        assert_eq!(read(&tpm, by, &[], 8, 0), Err(TPM_RC_NV_AUTHORIZATION), "{by:x}");
        assert_eq!(write(&tpm, by, &[], b"x", 0), Err(TPM_RC_NV_AUTHORIZATION), "{by:x}");
    }
    // The other way round: the owner's, and its own password is good for nothing.
    with(&tpm, TPM2_CC_NV_UNDEFINE_SPACE, &[TPM_RH_OWNER, INDEX], &[], &[]).unwrap();
    define(&tpm, INDEX, OWNER_RW, &[], 8).unwrap();
    assert_eq!(write(&tpm, INDEX, &[], b"x", 0), Err(TPM_RC_NV_AUTHORIZATION));
    write(&tpm, TPM_RH_OWNER, &[], b"x", 0).unwrap();
    assert_eq!(read(&tpm, INDEX, &[], 8, 0), Err(TPM_RC_NV_AUTHORIZATION));
}

#[test]
fn an_index_never_opens_without_proof_or_with_a_policy_session() {
    let folder = Folder::new();
    let tpm = folder.started();
    define(&tpm, INDEX, OWNER_RW, &[], 8).unwrap();
    write(&tpm, TPM_RH_OWNER, &[], b"12345678", 0).unwrap();
    let handles = [TPM_RH_OWNER.to_be_bytes(), INDEX.to_be_bytes()].concat();
    let read_all = [&handles[..], &[0, 8, 0, 0]].concat();
    assert_eq!(plain(&tpm, TPM2_CC_NV_READ, &read_all), Err(TPM_RC_AUTH_MISSING));
    let remove = [&TPM_RH_OWNER.to_be_bytes()[..], &INDEX.to_be_bytes()].concat();
    assert_eq!(plain(&tpm, TPM2_CC_NV_UNDEFINE_SPACE, &remove), Err(TPM_RC_AUTH_MISSING));
    for kind in [TPM_SE_POLICY, TPM_SE_TRIAL] {
        let (session, _) = session(&tpm, kind);
        let proof = [&session[..], &[0, 0, 1, 0, 0]].concat();
        let body = [&handles[..], &9u32.to_be_bytes(), &proof, &[0, 8, 0, 0]].concat();
        assert_eq!(send(&tpm, TPM_ST_SESSIONS, TPM2_CC_NV_READ, &body), Err(TPM_RC_AUTH_UNAVAILABLE));
    }
}

#[test]
fn a_session_opens_an_index_only_with_its_password_and_for_what_was_signed() {
    let folder = Folder::new();
    let tpm = folder.started();
    define(&tpm, INDEX, AUTH_RW | NO_DA, b"secret", 8).unwrap();
    write(&tpm, INDEX, b"secret", b"12345678", 0).unwrap();
    let public = plain(&tpm, TPM2_CC_NV_READ_PUBLIC, &INDEX.to_be_bytes()).unwrap();
    let name = &public[2 + 14 + 2..];
    assert_eq!(name.len(), 34);
    let signed = [0, 8, 0, 0];
    let ask = |password: &[u8], params: &[u8]| {
        let (session, nonce) = session(&tpm, TPM_SE_HMAC);
        let command = [&TPM2_CC_NV_READ.to_be_bytes()[..], name, name, &signed].concat();
        let hmac = hmac_sha256_parts(password, &[&sha256(&command), &[1; 16], &nonce, &[0]]);
        let mut proof = session;
        push_tpm2b(&mut proof, &[1; 16]);
        proof.push(0);
        push_tpm2b(&mut proof, &hmac);
        let mut body = [INDEX.to_be_bytes(), INDEX.to_be_bytes()].concat();
        body.extend_from_slice(&(proof.len() as u32).to_be_bytes());
        body.extend_from_slice(&proof);
        body.extend_from_slice(params);
        send(&tpm, TPM_ST_SESSIONS, TPM2_CC_NV_READ, &body).map(|answer| answer[6..14].to_vec())
    };
    assert_eq!(ask(b"secret", &signed).unwrap(), b"12345678");
    assert_eq!(ask(b"Secret", &signed), Err(0x9a2));
    assert_eq!(ask(b"", &signed), Err(0x9a2));
    assert_eq!(ask(b"secret", &[0, 7, 0, 1]), Err(0x9a2), "something else than what was signed");
}

#[test]
fn what_it_cannot_enforce_is_refused_when_it_is_asked_for() {
    let folder = Folder::new();
    let tpm = folder.started();
    const ATTRIBUTES: u32 = 0x2c2;
    const SIZE: u32 = 0x2d5;
    // Each of the policies, kinds, locks and the like.
    let known = OWNER_RW | AUTH_RW | NO_DA | 0x0001_0001;
    for bit in (0..32).map(|n| 1 << n).filter(|bit| bit & (known | 1 << 30) == 0) {
        assert_eq!(define(&tpm, INDEX, OWNER_RW | bit, &[], 8), Err(ATTRIBUTES), "{bit:x}");
    }
    assert_eq!(define(&tpm, INDEX, AUTH_RW, b"guess me", 8), Err(ATTRIBUTES));
    for one_way in [0x2, 0x2_0000] {
        assert_eq!(define(&tpm, INDEX, one_way, &[], 8), Err(ATTRIBUTES));
    }
    assert_eq!(define(&tpm, INDEX, OWNER_RW | 1 << 30, &[], 8), Err(0x182), "the platform's");
    assert_eq!(define(&tpm, INDEX, OWNER_RW, &[], nv::MAX_INDEX as u16 + 1), Err(SIZE));
    assert_eq!(define(&tpm, 0x8101_0001, OWNER_RW, &[], 8), Err(0x2cb));
    let mut policy = definition(INDEX, OWNER_RW, &[], 8);
    // An empty password, the size of the public area, and 10 bytes of that come first.
    policy.splice(14..16, [&[0, 32][..], &[1; 32]].concat());
    policy[3] += 32;
    assert_eq!(with(&tpm, TPM2_CC_NV_DEFINE_SPACE, &[TPM_RH_OWNER], &[], &policy), Err(SIZE));
    assert!(folder.on_disk().nv.is_empty());

    define(&tpm, INDEX, OWNER_RW, &[], 8).unwrap();
    assert_eq!(define(&tpm, INDEX, OWNER_RW, &[], 8), Err(TPM_RC_NV_DEFINED));
    assert_eq!(write(&tpm, TPM_RH_OWNER, &[], b"123", 6), Err(TPM_RC_NV_RANGE));
    write(&tpm, TPM_RH_OWNER, &[], b"12", 6).unwrap();
    assert_eq!(read(&tpm, TPM_RH_OWNER, &[], 3, 6), Err(TPM_RC_NV_RANGE));
    assert_eq!(read(&tpm, TPM_RH_OWNER, &[], 8, u16::MAX), Err(TPM_RC_NV_RANGE));
}

#[test]
fn a_full_tpm_says_so_and_still_fits_into_its_file() {
    let folder = Folder::new();
    let tpm = folder.started();
    let size = nv::MAX_INDEX as u16;
    let whole = (nv::MAX_DATA / nv::MAX_INDEX) as u32;
    for n in 0..whole {
        define(&tpm, INDEX + n, AUTH_RW | NO_DA, &[1; 32], size).unwrap();
    }
    assert_eq!(define(&tpm, INDEX + whole, OWNER_RW, &[], 1), Err(TPM_RC_NV_SPACE));
    for n in whole..nv::MAX_INDEXES as u32 {
        define(&tpm, INDEX + n, AUTH_RW | NO_DA, &[1; 32], 0).unwrap();
    }
    assert_eq!(define(&tpm, INDEX - 1, OWNER_RW, &[], 0), Err(TPM_RC_NV_SPACE));
    for _ in 0..TPM_MAX_ACTIVE_SESSIONS {
        let (session, _) = session(&tpm, TPM_SE_HMAC);
        plain(&tpm, TPM2_CC_CONTEXT_SAVE, &session).unwrap();
    }
    shutdown(&tpm, TPM_SU_STATE);
    let length = folder.on_disk().encode().len();
    assert!(length <= Kind::Builtin.most(), "{length}");
}

#[test]
fn it_lists_what_it_has() {
    let folder = Folder::new();
    let tpm = folder.started();
    let list = |tpm: &BuiltinTpm2Backend, what: u32, from: u32| {
        let ask = [what.to_be_bytes(), from.to_be_bytes(), 100u32.to_be_bytes()].concat();
        let answer = plain(tpm, TPM2_CC_GET_CAPABILITY, &ask).unwrap();
        answer[9..].chunks(4).map(|n| u32::from_be_bytes(n.try_into().unwrap())).collect::<Vec<_>>()
    };
    let commands = list(&tpm, TPM_CAP_COMMANDS, 0);
    assert!(commands.is_sorted_by_key(|attributes| attributes & 0xffff));
    for command in nv::COMMANDS {
        assert!(commands.contains(command));
    }
    let count = |tpm: &BuiltinTpm2Backend| list(tpm, TPM_CAP_TPM_PROPERTIES, 0x129)[1] as usize;
    assert_eq!(count(&tpm), commands.len());
    assert!(list(&tpm, TPM_CAP_HANDLES, 0x0100_0000).is_empty());
    define(&tpm, INDEX, OWNER_RW, &[], 8).unwrap();
    assert_eq!(list(&tpm, TPM_CAP_HANDLES, 0x0100_0000), [INDEX]);
    assert_eq!(list(&tpm, TPM_CAP_TPM_PROPERTIES, 0x202)[..2], [0x202, 1]);
    // Without a file it has none of this, as ever.
    let plain_one = BuiltinTpm2Backend::new();
    startup(&plain_one, TPM_SU_CLEAR).unwrap();
    assert_eq!(list(&plain_one, TPM_CAP_COMMANDS, 0).len(), commands.len() - nv::COMMANDS.len());
    assert_eq!(count(&plain_one), commands.len() - nv::COMMANDS.len());
    assert_eq!(define(&plain_one, INDEX, OWNER_RW, &[], 8), Err(TPM_RC_COMMAND_CODE));
}

#[test]
fn a_state_reads_back_as_it_was_and_no_part_of_it_is_taken_for_all() {
    let folder = Folder::new();
    let tpm = folder.started();
    define(&tpm, INDEX, AUTH_RW | NO_DA, b"secret", 8).unwrap();
    write(&tpm, INDEX, b"secret", b"12345678", 0).unwrap();
    extend(&tpm, 3);
    shutdown(&tpm, TPM_SU_STATE);
    let kept = folder.on_disk();
    assert!(matches!(kept.leave, Leave::State(_)));
    let bytes = kept.encode();
    assert!(Kept::decode(&bytes).unwrap() == kept);
    for length in 0..bytes.len() {
        assert!(Kept::decode(&bytes[..length]).is_err(), "{length}");
    }
    assert!(Kept::decode(&[&bytes[..], &[0]].concat()).is_err());
}

/// Whatever [`define`] refuses isn't taken from a file either, where somebody can have put it by hand.
#[test]
fn a_state_beyond_the_limits_is_refused() {
    let tpm = Folder::new().started();
    shutdown(&tpm, TPM_SU_STATE);
    let kept = tpm.with_keeper(|keeper| keeper.kept.clone());
    let with = |change: &dyn Fn(&mut Kept)| {
        let mut strange = kept.clone();
        change(&mut strange);
        Kept::decode(&strange.encode()).is_ok()
    };
    let index = |attributes: u32, auth: usize, data: usize| {
        let index = NvIndex { attributes, auth: vec![1; auth], data: vec![0; data] };
        with(&|kept| drop(kept.nv.insert(INDEX, index.clone())))
    };
    assert!(index(OWNER_RW | NO_DA, 32, nv::MAX_INDEX) && index(OWNER_RW | 1 << 29, 0, 0));
    assert!(!index(OWNER_RW | NO_DA, 33, 8) && !index(OWNER_RW, 0, nv::MAX_INDEX + 1));
    assert!(!index(OWNER_RW, 1, 8) && !index(OWNER_RW | 1 << 13, 0, 8) && !index(0, 0, 8));
    let many = |from: u32, count: usize, size: usize| {
        let index = NvIndex { attributes: OWNER_RW, auth: vec![], data: vec![0; size] };
        with(&|kept| kept.nv.extend((from..).take(count).map(|number| (number, index.clone()))))
    };
    let whole = nv::MAX_DATA / nv::MAX_INDEX;
    assert!(many(INDEX, nv::MAX_INDEXES, 0) && many(INDEX, whole, nv::MAX_INDEX));
    assert!(!many(INDEX, nv::MAX_INDEXES + 1, 0) && !many(INDEX, whole + 1, nv::MAX_INDEX));
    assert!(!many(0x8100_0001, 1, 0));
    let sessions = |from: u32, count: usize, number: u64| {
        with(&|kept| {
            let Leave::State(asleep) = &mut kept.leave else { panic!("it sleeps") };
            asleep.context_counter = 5;
            asleep.saved_sessions = (from..).take(count).map(|session| (session, number)).collect();
        })
    };
    assert!(sessions(0x0200_0000, TPM_MAX_ACTIVE_SESSIONS, 5) && sessions(0x0300_0000, 1, 1));
    assert!(!sessions(0x0200_0000, TPM_MAX_ACTIVE_SESSIONS + 1, 5));
    assert!(!sessions(0x0200_0000, 1, 6) && !sessions(0x8000_0000, 1, 5));
}

#[test]
fn a_file_that_is_no_state_never_becomes_a_new_tpm() {
    let folder = Folder::new();
    let open = |path: &Path| BuiltinTpm2Backend::open(path).err().expect("refused").to_string();
    let bad = folder.0.path().join("bad");
    drop(crate::os::create_secret(&bad).unwrap());
    assert!(open(&bad).contains("not all of it"));
    assert_eq!(std::fs::read(&bad).unwrap(), b"");
    let missing = folder.0.path().join("missing");
    open(&missing);
    assert!(!missing.exists());
    assert!(BuiltinTpm2Backend::make_state(&folder.path()).is_err());
}
