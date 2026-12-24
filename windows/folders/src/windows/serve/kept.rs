// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What all of a guest's connections have together: how much the server may keep for them, paths and listings, and
//! that one at a time takes more of a volume.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::windows::errno::{self, Refused};

/// Less than half of what the server's job lets it have, see `start`.
const MOST: usize = 192 << 20;

/// What is there for all.
#[derive(Debug)]
pub struct Memory {
    used: AtomicUsize,
    most: usize,
    grows: Mutex<()>,
}

impl Default for Memory {
    fn default() -> Self {
        Memory::of(MOST)
    }
}

impl Memory {
    pub fn of(most: usize) -> Self {
        Memory { used: AtomicUsize::new(0), most, grows: Mutex::new(()) }
    }

    /// To be held from the look at how much room there is until what takes it is done. Two at once would each see the
    /// room that only one can have.
    pub fn grow(&self) -> MutexGuard<'_, ()> {
        self.grows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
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
