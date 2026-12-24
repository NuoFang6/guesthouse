// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The file in which a TPM keeps its state from one start of the machine to the next.
//!
//! Somebody's disk is locked with what is in it. So a file that can't be read is refused, and a new TPM never
//! takes the place of an old one by itself: making one is a step of its own, [`make`].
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

use std::fs::File;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use self::pace::Pace;

const MAGIC: &[u8; 16] = b"Guesthouse TPM2\n";
const VERSION: u32 = 1;
/// The magic, the version, the kind, an id of the file's own, and the hash of all that.
const HEAD_FIELDS: usize = 16 + 4 + 4 + 16;
const HEAD: usize = HEAD_FIELDS + HASH;
const HASH: usize = 32;
/// The places begin after a block, so that writing one touches nothing of the head's.
const PLACES: u64 = 4096;
/// The state's number and its length come before it, and its hash after those.
const STATE: usize = 8 + 4 + HASH;

/// Which TPM made a state, as another can't read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    Builtin = 1,
    /// TCG's reference TPM.
    Full = 2,
}

impl Kind {
    /// How long each of the two places is.
    const fn place(self) -> usize {
        match self {
            Self::Builtin => 32 << 10,
            Self::Full => 68 << 10,
        }
    }

    /// The most that fits.
    pub const fn most(self) -> usize {
        self.place() - STATE
    }

    /// How long the file is, always.
    pub const fn length(self) -> u64 {
        PLACES + 2 * self.place() as u64
    }

    /// How often a guest that never stops can have the state written, see [`Pace`]. Either makes about 11 GB a day.
    const fn each(self) -> Duration {
        match self {
            Self::Builtin => Duration::from_millis(250),
            Self::Full => Duration::from_millis(500),
        }
    }
}

/// What the state is written to: the file, or in a test a disk that fails when it is told to.
pub trait Storage: Send {
    fn read(&self, bytes: &mut [u8], offset: u64) -> io::Result<()>;
    fn write(&self, bytes: &[u8], offset: u64) -> io::Result<()>;
    /// Once this returns, everything written before is on the disk and not only in a cache.
    fn flush(&self) -> io::Result<()>;
}

#[cfg(unix)]
impl Storage for File {
    fn read(&self, bytes: &mut [u8], offset: u64) -> io::Result<()> {
        std::os::unix::fs::FileExt::read_exact_at(self, bytes, offset)
    }

    fn write(&self, bytes: &[u8], offset: u64) -> io::Result<()> {
        std::os::unix::fs::FileExt::write_all_at(self, bytes, offset)
    }

    /// On macOS too this goes through the disk's own cache (`F_FULLFSYNC`).
    fn flush(&self) -> io::Result<()> {
        self.sync_all()
    }
}

#[cfg(windows)]
impl Storage for File {
    fn read(&self, bytes: &mut [u8], offset: u64) -> io::Result<()> {
        let mut done = 0;
        while done < bytes.len() {
            match std::os::windows::fs::FileExt::seek_read(self, &mut bytes[done..], offset + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                more => done += more,
            }
        }
        Ok(())
    }

    fn write(&self, bytes: &[u8], offset: u64) -> io::Result<()> {
        let mut done = 0;
        while done < bytes.len() {
            match std::os::windows::fs::FileExt::seek_write(self, &bytes[done..], offset + done as u64)? {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                more => done += more,
            }
        }
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        self.sync_all()
    }
}

pub struct StateFile {
    storage: Box<dyn Storage>,
    kind: Kind,
    head: [u8; HEAD],
    /// The place that has the last state that was flushed, and that state's number.
    last: usize,
    number: u64,
    pace: Pace,
}

/// The state a file was opened with.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub state: Vec<u8>,
    /// Whether it is the last one for certain. If the other place isn't whole, a newer one may have been there.
    pub is_last: bool,
}

/// No TPM saves this often, and the one after it can still be counted.
const LAST_NUMBER: u64 = u64::MAX / 2;

fn refuse(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// Random bytes, so that no two files have the same head.
pub type Id = [u8; 16];

fn head(kind: Kind, id: &Id) -> [u8; HEAD] {
    let mut head = [0; HEAD];
    head[..16].copy_from_slice(MAGIC);
    head[16..20].copy_from_slice(&VERSION.to_le_bytes());
    head[20..24].copy_from_slice(&(kind as u32).to_le_bytes());
    head[24..HEAD_FIELDS].copy_from_slice(id);
    let hash = Sha256::digest(&head[..HEAD_FIELDS]);
    head[HEAD_FIELDS..].copy_from_slice(&hash);
    head
}

/// The number of the [`Kind`] that made the state with this head.
fn made_by(head: &[u8; HEAD]) -> io::Result<u32> {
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
    if head[HEAD_FIELDS..] != Sha256::digest(&head[..HEAD_FIELDS])[..] {
        return Err(refuse("it is damaged at its beginning"));
    }
    Ok(number(20))
}

fn check_head(head: &[u8; HEAD], kind: Kind) -> io::Result<()> {
    let made_by = made_by(head)?;
    if made_by != kind as u32 {
        let made_by = match made_by {
            1 => "the small one that is built in",
            2 => "the full one",
            _ => "one that this Guesthouse doesn't know",
        };
        return Err(refuse(format!("another kind of TPM made it, {made_by}, and this one can't read it")));
    }
    Ok(())
}

/// The hash names the file and the place too, so that nothing passes for a state anywhere else.
fn hash(head: &[u8; HEAD], place: usize, numbers: &[u8], state: &[u8]) -> [u8; HASH] {
    let mut hash = Sha256::new();
    hash.update(head);
    hash.update([place as u8]);
    hash.update(numbers);
    hash.update(state);
    hash.finalize().into()
}

fn offset(kind: Kind, place: usize) -> u64 {
    PLACES + (place * kind.place()) as u64
}

/// All of a place, with zeros after the state, so that nothing of an older one is left there.
fn fill(kind: Kind, head: &[u8; HEAD], place: usize, number: u64, state: &[u8]) -> io::Result<Vec<u8>> {
    if state.len() > kind.most() {
        return Err(refuse(format!("a state of {} bytes, and {} fit", state.len(), kind.most())));
    }
    let mut bytes = Vec::with_capacity(kind.place());
    bytes.extend_from_slice(&number.to_le_bytes());
    bytes.extend_from_slice(&(state.len() as u32).to_le_bytes());
    let hash = hash(head, place, &bytes, state);
    bytes.extend_from_slice(&hash);
    bytes.extend_from_slice(state);
    bytes.resize(kind.place(), 0);
    Ok(bytes)
}

/// Fills a new file, which is empty and which nobody else can open yet, for a new TPM with `state`. If this fails,
/// what is there is refused later, so its maker should remove it.
pub fn write_new(storage: &dyn Storage, kind: Kind, id: &Id, state: &[u8]) -> io::Result<()> {
    let head = head(kind, id);
    // Both places, so that one that isn't whole always means that something went wrong.
    storage.write(&fill(kind, &head, 0, 1, state)?, offset(kind, 0))?;
    storage.write(&fill(kind, &head, 1, 2, state)?, offset(kind, 1))?;
    storage.flush()?;
    // Last, so that a file that was never finished doesn't look like one that was.
    storage.write(&head, 0)?;
    storage.flush()
}

/// Makes the file at `path` for a new TPM with `state`, which for a new full one is empty. `create` makes the file, for
/// its owner alone, and leaves one that is there as it is. The `id` is random.
pub fn make(
    path: &Path,
    kind: Kind,
    id: &Id,
    state: &[u8],
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> io::Result<()> {
    let file = create(path)?;
    let written = write_new(&file, kind, id, state);
    drop(file);
    if written.is_err() {
        // It was made just now, by this call, and nothing has used it.
        let _ = std::fs::remove_file(path);
    }
    written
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

impl Found {
    /// What to tell the user if this may not be all there was.
    pub fn doubt(&self) -> Option<&'static str> {
        (!self.is_last).then_some(
            "one of the two states in the TPM's file isn't whole. A save was cut short, or the file was damaged \
             after it. The TPM goes on from the other state. If that is the older one, what the guest changed in \
             the TPM after it is lost",
        )
    }
}

/// Which TPM made the state in `file`, for whoever has to start that one.
pub fn kind(file: &File) -> io::Result<Kind> {
    let mut head = [0; HEAD];
    file.read(&mut head, 0).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => {
            refuse("it isn't the state of a TPM that Guesthouse made: it is too short")
        }
        _ => error,
    })?;
    // The number of one that this Guesthouse doesn't know is refused as the full TPM's.
    let kind = if made_by(&head)? == Kind::Builtin as u32 { Kind::Builtin } else { Kind::Full };
    id(file, kind).map(|_| kind)
}

/// What the maker of the state in `file` called it, if `kind` can read it. Whether the state itself is whole shows
/// when it's opened.
pub fn id(file: &File, kind: Kind) -> io::Result<Id> {
    let about = file.metadata()?;
    let mut head = [0; HEAD];
    // First, as a state of the other TPM has another length, and should be called what it is.
    if about.is_file() && about.len() >= HEAD as u64 {
        file.read(&mut head, 0)?;
        check_head(&head, kind)?;
    }
    // One that is longer has all of it, see [`StateFile::open`].
    if !about.is_file() || about.len() < kind.length() {
        return Err(refuse(format!(
            "it isn't the state of a TPM that Guesthouse made, or not all of it: it has {} bytes, not {}",
            about.len(),
            kind.length()
        )));
    }
    let mut id = [0; 16];
    id.copy_from_slice(&head[24..HEAD_FIELDS]);
    Ok(id)
}

impl StateFile {
    /// The state in `file`, which has to be open for this process alone to write to.
    ///
    /// A file that has become longer is cut back. A guest that has taken over its TPM's process can write behind the
    /// places, up to a full disk, and nothing of a state is ever there.
    pub fn open(file: File, kind: Kind) -> io::Result<(Self, Found)> {
        id(&file, kind)?;
        if file.metadata()?.len() > kind.length() {
            file.set_len(kind.length())?;
        }
        Self::over(Box::new(file), kind)
    }

    pub fn over(storage: Box<dyn Storage>, kind: Kind) -> io::Result<(Self, Found)> {
        let mut head = [0; HEAD];
        storage.read(&mut head, 0)?;
        check_head(&head, kind)?;
        let mut places = [vec![0; kind.place()], vec![0; kind.place()]];
        for (place, bytes) in places.iter_mut().enumerate() {
            storage.read(bytes, offset(kind, place))?;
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
        storage.write(&places[last], offset(kind, last)).and_then(|()| storage.flush()).map_err(|error| {
            let why = format!("what was written to it before can't be brought to the disk: {error}");
            io::Error::new(error.kind(), why)
        })?;
        let pace = Pace::new(Instant::now(), kind.each());
        Ok((Self { storage, kind, head, last, number, pace }, Found { state, is_last }))
    }

    /// Puts `state` on the disk. The one before it stays there until this has worked and is called again. It
    /// takes its time if it is called too often, see [`Pace`].
    pub fn save(&mut self, state: &[u8]) -> io::Result<()> {
        let (place, number) = (1 - self.last, self.number + 1);
        let bytes = fill(self.kind, &self.head, place, number, state)?;
        std::thread::sleep(self.pace.next(Instant::now()));
        self.storage.write(&bytes, offset(self.kind, place))?;
        self.storage.flush()?;
        (self.last, self.number) = (place, number);
        Ok(())
    }

    /// As after a guest that has saved a lot.
    #[cfg(any(test, feature = "testing"))]
    pub fn use_up(&mut self) {
        self.pace.use_up();
    }
}

#[cfg(any(test, feature = "testing"))]
pub mod disk;
#[cfg(test)]
mod tests;
