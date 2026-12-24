// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How much a guest may have the server keep: paths and listings, of all its connections together.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::windows::errno::{self, Refused};

/// Less than half of what the server's job lets it have, see `start`.
const MOST: usize = 192 << 20;

/// What is there for all.
#[derive(Debug)]
pub struct Memory {
    used: AtomicUsize,
    most: usize,
}

impl Default for Memory {
    fn default() -> Self {
        Memory::of(MOST)
    }
}

impl Memory {
    pub fn of(most: usize) -> Self {
        Memory { used: AtomicUsize::new(0), most }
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
        match self.memory.used.fetch_update(Ordering::Relaxed, Ordering::Relaxed, add) {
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
