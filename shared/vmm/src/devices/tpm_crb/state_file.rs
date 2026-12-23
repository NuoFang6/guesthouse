// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The file in which a TPM keeps its state from one start of the machine to the next.
//!
//! Somebody's disk is locked with what is in it. So a file that can't be read is refused, and a new TPM never
//! takes the place of an old one by itself: making one is a step of its own, [`StateFile::create`].
//!
//! The file begins with a head that never changes. After it are two places for a state, and a new state goes
//! to the one that doesn't have the last. If the power fails in the middle of that, the last one is still
//! whole. The file is never replaced by another, so whoever has it open keeps other VMs away from it, and the
//! VMM needs no right to make files.
//!
//! That only holds as long as the last one is on the disk, and not just in the host's cache. So a state counts
//! once it was flushed: after a save that failed the next one goes to the same place again, whatever can be
//! read there, and what an earlier VMM left in the cache is flushed when the file is opened.
//!
//! What the file can't show is that all of it is old. If somebody puts back a copy from last week, the TPM is
//! again what it was last week, with the passwords and counters of then.

mod pace;

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::Instant;

use self::pace::Pace;

use super::crypto::Sha256;
use crate::os::{FileExt, sync_file_full};
use crate::storage::open_own;

const MAGIC: &[u8; 16] = b"Guesthouse TPM2\n";
const VERSION: u32 = 1;
/// The magic, the version, the kind, an id of the file's own, and the hash of all that.
const HEAD_FIELDS: usize = 16 + 4 + 4 + 16;
const HEAD: usize = HEAD_FIELDS + HASH;
const HASH: usize = 32;
/// The places begin after a block, so that writing one touches nothing of the head's.
const PLACES: u64 = 4096;
const PLACE: usize = 32 << 10;
/// The state's number and its length come before it, and its hash after those.
const STATE: usize = 8 + 4 + HASH;
/// The most that fits.
pub(super) const MAX_STATE: usize = PLACE - STATE;
const LENGTH: u64 = PLACES + 2 * PLACE as u64;

/// Which TPM made a state, as another can't read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Kind {
    Builtin = 1,
}

/// What the state is written to: the file, or in a test a disk that fails when it is told to.
pub(super) trait Storage: Send {
    fn read(&self, bytes: &mut [u8], offset: u64) -> io::Result<()>;
    fn write(&self, bytes: &[u8], offset: u64) -> io::Result<()>;
    /// Once this returns, everything written before is on the disk and not only in a cache.
    fn flush(&self) -> io::Result<()>;
}

impl Storage for File {
    fn read(&self, bytes: &mut [u8], offset: u64) -> io::Result<()> {
        self.read_exact_at(bytes, offset)
    }

    fn write(&self, bytes: &[u8], offset: u64) -> io::Result<()> {
        self.write_all_at(bytes, offset)
    }

    fn flush(&self) -> io::Result<()> {
        sync_file_full(self)
    }
}

pub(super) struct StateFile {
    storage: Box<dyn Storage>,
    head: [u8; HEAD],
    /// The place that has the last state that was flushed, and that state's number.
    last: usize,
    number: u64,
    pub(super) pace: Pace,
}

/// The state a file was opened with.
#[derive(Debug, PartialEq)]
pub(super) struct Found {
    pub(super) state: Vec<u8>,
    /// Whether it is the last one for certain. If the other place isn't whole, a newer one may have been there.
    pub(super) is_last: bool,
}

/// No TPM saves this often, and the one after it can still be counted.
const LAST_NUMBER: u64 = u64::MAX / 2;

fn refuse(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

fn head(kind: Kind) -> io::Result<[u8; HEAD]> {
    let mut head = [0; HEAD];
    head[..16].copy_from_slice(MAGIC);
    head[16..20].copy_from_slice(&VERSION.to_le_bytes());
    head[20..24].copy_from_slice(&(kind as u32).to_le_bytes());
    crate::os::get_random_bytes(&mut head[24..HEAD_FIELDS])?;
    let hash = super::crypto::sha256(&head[..HEAD_FIELDS]);
    head[HEAD_FIELDS..].copy_from_slice(&hash);
    Ok(head)
}

fn check_head(head: &[u8; HEAD], kind: Kind) -> io::Result<()> {
    let number = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    if head[..16] != MAGIC[..] {
        return Err(refuse("it isn't the state of a TPM that Guesthouse made, or its beginning is lost"));
    }
    // Before the hash, which a later version may have elsewhere.
    if number(16) != VERSION {
        return Err(refuse(format!(
            "it has format {}, and this Guesthouse knows format {VERSION}. Use the one that made it",
            number(16)
        )));
    }
    if head[HEAD_FIELDS..] != super::crypto::sha256(&head[..HEAD_FIELDS]) {
        return Err(refuse("it is damaged at its beginning"));
    }
    if number(20) != kind as u32 {
        return Err(refuse("another kind of TPM made it, and this one can't read it"));
    }
    Ok(())
}

/// The hash names the file and the place too, so that nothing passes for a state anywhere else.
fn hash(head: &[u8; HEAD], place: usize, numbers: &[u8], state: &[u8]) -> [u8; HASH] {
    let mut hash = Sha256::new();
    hash.update(head);
    hash.update(&[place as u8]);
    hash.update(numbers);
    hash.update(state);
    hash.finalize()
}

fn offset(place: usize) -> u64 {
    PLACES + (place * PLACE) as u64
}

/// All of a place, with zeros after the state, so that nothing of an older one is left there.
fn fill(head: &[u8; HEAD], place: usize, number: u64, state: &[u8]) -> io::Result<Vec<u8>> {
    if state.len() > MAX_STATE {
        return Err(refuse(format!("a state of {} bytes, and {MAX_STATE} fit", state.len())));
    }
    let mut bytes = Vec::with_capacity(PLACE);
    bytes.extend_from_slice(&number.to_le_bytes());
    bytes.extend_from_slice(&(state.len() as u32).to_le_bytes());
    let hash = hash(head, place, &bytes, state);
    bytes.extend_from_slice(&hash);
    bytes.extend_from_slice(state);
    bytes.resize(PLACE, 0);
    Ok(bytes)
}

fn write_new(storage: &dyn Storage, kind: Kind, state: &[u8]) -> io::Result<()> {
    let head = head(kind)?;
    // Both places, so that one that isn't whole always means that something went wrong.
    storage.write(&fill(&head, 0, 1, state)?, offset(0))?;
    storage.write(&fill(&head, 1, 2, state)?, offset(1))?;
    storage.flush()?;
    // Last, so that a file that was never finished doesn't look like one that was.
    storage.write(&head, 0)?;
    storage.flush()
}

/// The state in a place and its number, if it is whole.
fn read(head: &[u8; HEAD], place: usize, bytes: &[u8]) -> Option<(u64, Vec<u8>)> {
    let (numbers, rest) = bytes.split_at_checked(12)?;
    let (expected, rest) = rest.split_at_checked(HASH)?;
    let number = u64::from_le_bytes(numbers[..8].try_into().ok()?);
    let length = u32::from_le_bytes(numbers[8..].try_into().ok()?);
    let state = rest.get(..length as usize)?;
    (hash(head, place, numbers, state) == expected).then(|| (number, state.to_vec()))
}

impl StateFile {
    /// Makes the file at `path` for a new TPM with `state`. One that is there already is left alone.
    pub(super) fn create(path: &Path, kind: Kind, state: &[u8]) -> io::Result<()> {
        let file = crate::os::create_secret(path)?;
        let written = write_new(&file, kind, state);
        drop(file);
        if written.is_err() {
            // It was made just now, by this call, and nothing has used it.
            let _ = std::fs::remove_file(path);
        }
        written
    }

    /// Opens the file and returns the last state in it. Nobody else can write to it until it is closed.
    pub(super) fn open(path: &Path, kind: Kind) -> io::Result<(Self, Found)> {
        let file = open_own(OpenOptions::new().read(true).write(true), path)?;
        #[cfg(windows)]
        crate::os::keep_for_us(&file, path)?;
        let about = file.metadata()?;
        if !about.is_file() || about.len() != LENGTH {
            return Err(refuse(format!(
                "it isn't the state of a TPM that Guesthouse made, or not all of it: it has {} bytes, not {LENGTH}",
                about.len()
            )));
        }
        let (this, found) = Self::over(Box::new(file), kind)?;
        if !found.is_last {
            eprintln!(
                "guesthouse-vmm: one of the two states in the TPM's file isn't whole. A save was cut short, or \
                 the file was damaged after it. The TPM goes on from the other state. If that is the older \
                 one, what the guest changed in the TPM after it is lost"
            );
        }
        Ok((this, found))
    }

    pub(super) fn over(storage: Box<dyn Storage>, kind: Kind) -> io::Result<(Self, Found)> {
        let mut head = [0; HEAD];
        storage.read(&mut head, 0)?;
        check_head(&head, kind)?;
        let mut places = [vec![0; PLACE], vec![0; PLACE]];
        for (place, bytes) in places.iter_mut().enumerate() {
            storage.read(bytes, offset(place))?;
        }
        let found = [0, 1].map(|place| read(&head, place, &places[place]));
        let is_last = found.iter().all(Option::is_some);
        let whole = found.into_iter().enumerate().filter_map(|(place, found)| Some((place, found?)));
        let Some((last, (number, state))) = whole.max_by_key(|(_, (number, _))| *number) else {
            return Err(refuse("it is damaged: neither of the two states in it is whole"));
        };
        if number > LAST_NUMBER {
            return Err(refuse("the number of its last state makes no sense"));
        }
        // The last VMM may have written this and not flushed it, or the flush failed. It was read from the cache
        // then, and the first save would go over the only state on the disk. A flush alone isn't enough: Linux
        // takes what it couldn't write for written. So the same bytes are written again, which can't harm them.
        storage.write(&places[last], offset(last)).and_then(|()| storage.flush()).map_err(|error| {
            let why = format!("what was written to it before can't be brought to the disk: {error}");
            io::Error::new(error.kind(), why)
        })?;
        Ok((Self { storage, head, last, number, pace: Pace::new(Instant::now()) }, Found { state, is_last }))
    }

    /// Puts `state` on the disk. The one before it stays there until this has worked and is called again. It
    /// takes its time if it is called too often, see [`Pace`].
    pub(super) fn save(&mut self, state: &[u8]) -> io::Result<()> {
        let (place, number) = (1 - self.last, self.number + 1);
        let bytes = fill(&self.head, place, number, state)?;
        std::thread::sleep(self.pace.next(Instant::now()));
        self.storage.write(&bytes, offset(place))?;
        self.storage.flush()?;
        (self.last, self.number) = (place, number);
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod disk;
#[cfg(test)]
mod tests;
