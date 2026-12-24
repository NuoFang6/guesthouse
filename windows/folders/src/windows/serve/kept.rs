// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What all of a guest's connections have together: how much the server may keep for them, paths and listings, the
//! room that they are about to take of a volume, and who may change a file's length.
//!
//! There are two kinds of locks, and whoever needs both takes them in this order: first that on a file's length, which
//! is held for as long as Windows takes with the file, and then that on the room, which is only held for what is short.

use std::fs::File;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::windows::errno::{self, Refused};
use crate::windows::held;

/// Less than half of what the server's job lets it have, see `start`.
const MOST: usize = 192 << 20;
/// Files share this many locks. Two that have the same one only wait for each other at times.
const LOCKS: usize = 64;

/// What is there for all.
#[derive(Debug)]
pub struct Memory {
    used: AtomicUsize,
    most: usize,
    /// The room of the volume that is promised to those who are about to take it.
    promised: Mutex<u64>,
    lengths: [RwLock<()>; LOCKS],
}

impl Default for Memory {
    fn default() -> Self {
        Memory::of(MOST)
    }
}

impl Memory {
    pub fn of(most: usize) -> Self {
        Memory {
            used: AtomicUsize::new(0),
            most,
            promised: Mutex::new(0),
            lengths: [const { RwLock::new(()) }; LOCKS],
        }
    }

    /// To be held by what makes a file or a folder, which is quick. The opener looks at the room for it.
    pub fn makes(&self) -> MutexGuard<'_, u64> {
        self.promised.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// To be held by what takes `bytes` of the volume that `file` is on at once, if they are there beside all that is
    /// promised. Others wait for that. Were it promised, it would count twice as soon as it's taken.
    pub fn takes(&self, file: &File, bytes: u64) -> Result<MutexGuard<'_, u64>, Refused> {
        let promised = self.makes();
        held::has_room(file, promised.saturating_add(bytes))?;
        Ok(promised)
    }

    /// Promises `bytes` of the volume that `file` is on, if they are there beside all that is promised already. To be
    /// held until they are taken, which can be long: Windows may have much to fill with zeros first. Nobody waits for
    /// that, and nobody else is given the same room meanwhile.
    pub fn room(&self, file: &File, bytes: u64) -> Result<Promise<'_>, Refused> {
        *self.takes(file, bytes)? += bytes;
        Ok(Promise { memory: self, bytes })
    }

    /// The lock on the length of the file with that ID.
    pub fn length(&self, id: u64) -> &RwLock<()> {
        &self.lengths[(id % LOCKS as u64) as usize]
    }

    /// To be held by a write, from the look at the file until it's done, so that the file isn't made shorter under it.
    pub fn writes(&self, id: u64) -> RwLockReadGuard<'_, ()> {
        self.length(id).read().unwrap_or_else(PoisonError::into_inner)
    }

    /// To be held by what sets the file's length, in the same way.
    pub fn resizes(&self, id: u64) -> RwLockWriteGuard<'_, ()> {
        self.length(id).write().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }
}

/// Room that nobody else is given until this is dropped. By then it's taken, and seen to be.
#[derive(Debug)]
pub struct Promise<'a> {
    memory: &'a Memory,
    bytes: u64,
}

impl Drop for Promise<'_> {
    fn drop(&mut self) {
        *self.memory.makes() -= self.bytes;
    }
}

/// One's part of it, which is given back with this.
#[derive(Debug)]
pub struct Kept {
    memory: Arc<Memory>,
    bytes: usize,
}

impl Kept {
    pub fn none(memory: &Arc<Memory>) -> Self {
        Kept { memory: Arc::clone(memory), bytes: 0 }
    }

    pub fn some(memory: &Arc<Memory>, bytes: usize) -> Result<Self, Refused> {
        let mut kept = Kept::none(memory);
        kept.more(bytes)?;
        Ok(kept)
    }

    pub fn more(&mut self, bytes: usize) -> Result<(), Refused> {
        let most = self.memory.most;
        let add = |used: usize| used.checked_add(bytes).filter(|used| *used <= most);
        match self.memory.used.try_update(Ordering::Relaxed, Ordering::Relaxed, add) {
            Ok(_) => {
                self.bytes += bytes;
                Ok(())
            }
            Err(_) => Err(Refused(errno::EMFILE)),
        }
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.memory.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}
