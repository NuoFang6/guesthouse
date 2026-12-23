// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the TPM remembers: its seeds and keys that stay, NV indexes, counters, its clock, and how often somebody
//! guessed a password.
//!
//! TCG's code has this as one piece of memory, changes it as it likes, and says when a command is through with
//! that. All of it is written to the state file then, and only after that the answer goes to the guest. So a
//! wrong guess counts even if this process is killed right after it. What can't be noticed is that somebody puts
//! an old copy of the whole file back, or goes back to a snapshot of the machine that has one: the TPM is then
//! again what it was, and with it the count of the guesses.
//!
//! If a save fails, the TPM has failed. It answers nothing but errors until the machine is reset, and then goes on
//! from what is on the disk.

use std::io;
use std::sync::{Mutex, MutexGuard};

use guesthouse_tpm::state::{Found, StateFile};

unsafe extern "C" {
    // From layout.c.
    safe static guesthouse_tpm_nv_size: u32;
    safe static guesthouse_tpm_layout: [u32; 12];
    safe static guesthouse_tpm_orderly_at: u32;
    safe static guesthouse_tpm_clock_at: u32;
}

/// Before the memory in the state file: what TCG's structures in it look like.
const LAYOUT: usize = 12 * 4;
/// Memory that nobody has written to, as in flash.
const ERASED: u8 = 0xff;
/// For how the TPM was left (`SU_DA_USED_VALUE`): not in order, and passwords were tried. The next start counts one
/// more wrong guess.
const DA_USED: u16 = 0xfffe;
/// Milliseconds the clock can be ahead of the one in the state (`NV_CLOCK_UPDATE_INTERVAL`).
const CLOCK_STEP: u64 = 1 << 22;

struct Nv {
    file: StateFile,
    now: Vec<u8>,
    /// What is on the disk for certain.
    saved: Vec<u8>,
    /// Nothing is saved while a new TPM is made. Half of one must never be taken for a TPM.
    held: bool,
    failed: bool,
}

static NV: Mutex<Option<Nv>> = Mutex::new(None);

/// The memory, once it is there. Nothing in here calls back into C, so it is never locked twice.
fn nv() -> MutexGuard<'static, Option<Nv>> {
    NV.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn layout() -> impl Iterator<Item = u8> {
    guesthouse_tpm_layout.iter().flat_map(|number| number.to_le_bytes())
}

/// Takes the state from its file. An empty one is for a TPM that is about to be made.
pub(super) fn open(file: StateFile, Found { state, is_last }: Found) -> io::Result<()> {
    let refuse = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidData, why));
    let mut now = vec![ERASED; guesthouse_tpm_nv_size as usize];
    if !state.is_empty() {
        let Some((made_by, memory)) = state.split_at_checked(LAYOUT) else {
            return refuse("the TPM's state is too short");
        };
        if !made_by.iter().copied().eq(layout()) || memory.len() > now.len() {
            return refuse("another version of the TPM made this state, and this one would read it wrongly");
        }
        now[..memory.len()].copy_from_slice(memory);
        if !is_last {
            doubt(&mut now);
        }
    }
    *nv() = Some(Nv { file, saved: now.clone(), now, held: false, failed: false });
    Ok(())
}

/// A newer state than this may be lost. So the TPM wasn't left as this one says, somebody may have guessed a
/// password wrong, and the clock has shown a time that may be a step after the lost state's, which is up to a step
/// after this one's.
fn doubt(memory: &mut [u8]) {
    let orderly = guesthouse_tpm_orderly_at as usize;
    memory[orderly..orderly + 2].copy_from_slice(&DA_USED.to_ne_bytes());
    let clock = guesthouse_tpm_clock_at as usize;
    let clock = &mut memory[clock..clock + 8];
    let shown = u64::from_ne_bytes(clock.try_into().unwrap());
    clock.copy_from_slice(&shown.saturating_add(CLOCK_STEP).to_ne_bytes());
}

impl Nv {
    fn save(&mut self) -> io::Result<()> {
        if self.held || self.now == self.saved { Ok(()) } else { self.write() }
    }

    fn write(&mut self) -> io::Result<()> {
        let written = self.now.iter().rposition(|byte| *byte != ERASED).map_or(0, |last| last + 1);
        let state: Vec<u8> = layout().chain(self.now[..written].iter().copied()).collect();
        self.failed = true;
        self.file.save(&state)?;
        self.failed = false;
        self.saved.copy_from_slice(&self.now);
        Ok(())
    }
}

/// The memory of a new TPM is about to be filled.
pub(super) fn hold() {
    if let Some(nv) = &mut *nv() {
        nv.held = true;
    }
}

/// It is filled. After this the file has no place any more that is empty: if one of them is damaged later, the other
/// must not look like the file of a TPM that is still to be made.
pub(super) fn finish() -> io::Result<()> {
    let mut nv = nv();
    let Some(nv) = &mut *nv else { return Ok(()) };
    nv.held = false;
    nv.write()?;
    nv.write()
}

pub(super) fn commit() -> io::Result<()> {
    nv().as_mut().map_or(Ok(()), Nv::save)
}

pub(super) fn failed() -> bool {
    nv().as_ref().is_none_or(|nv| nv.failed)
}

/// Forgets what couldn't be saved.
pub(super) fn back_to_saved() {
    if let Some(nv) = &mut *nv() {
        nv.now.copy_from_slice(&nv.saved);
        nv.failed = false;
    }
}

/// The part of the memory that TCG's code asks for, for `with`. False if there is no such part.
fn part<T>(start: u32, size: u32, with: impl FnOnce(&mut [u8]) -> T) -> Option<T> {
    let end = start.checked_add(size)? as usize;
    nv().as_mut()?.now.get_mut(start as usize..end).map(with)
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NVEnable(_what: *mut u8, _size: usize) -> i32 {
    // It is there from the start, or the process isn't.
    if nv().is_some() { 0 } else { -1 }
}

/// 0 if it can be written, 1 if not.
#[unsafe(no_mangle)]
extern "C" fn _plat__GetNvReadyState() -> i32 {
    failed().into()
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvMemoryRead(start: u32, size: u32, into: *mut u8) -> i32 {
    part(start, size, |part| {
        // SAFETY: the caller has `size` bytes there, which is how long the part is.
        unsafe { into.copy_from_nonoverlapping(part.as_ptr(), part.len()) }
    })
    .is_some()
    .into()
}

/// 1 if it is something else than what is there, 0 if it isn't, and -1 if there is no such part.
#[unsafe(no_mangle)]
extern "C" fn _plat__NvGetChangedStatus(start: u32, size: u32, new: *const u8) -> i32 {
    part(start, size, |part| {
        // SAFETY: the caller has `size` bytes there, which is how long the part is.
        let new = unsafe { std::slice::from_raw_parts(new, part.len()) };
        i32::from(part != new)
    })
    .unwrap_or(-1)
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvMemoryWrite(start: u32, size: u32, new: *const u8) -> i32 {
    part(start, size, |part| {
        // SAFETY: the caller has `size` bytes there, which is how long the part is.
        unsafe { part.as_mut_ptr().copy_from_nonoverlapping(new, part.len()) }
    })
    .is_some()
    .into()
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvMemoryClear(start: u32, size: u32) -> i32 {
    part(start, size, |part| part.fill(ERASED)).is_some().into()
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvMemoryMove(from: u32, to: u32, size: u32) -> i32 {
    let (from, to, size) = (from as usize, to as usize, size as usize);
    let mut nv = nv();
    let Some(nv) = &mut *nv else { return 0 };
    let fits = |start: usize| start.checked_add(size).is_some_and(|end| end <= nv.now.len());
    if !fits(from) || !fits(to) {
        return 0;
    }
    nv.now.copy_within(from..from + size, to);
    1
}

/// The command is through. 0 if what it changed is on the disk.
#[unsafe(no_mangle)]
extern "C" fn _plat__NvCommit() -> i32 {
    match commit() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("guesthouse-tpm: the TPM's state can't be saved: {error}");
            1
        }
    }
}
