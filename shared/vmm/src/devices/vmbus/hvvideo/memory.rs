// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The video memory. It is ours, and the guest says where in its addresses it wants to have it.

use std::any::Any;
use std::io;
use std::ops::Range;
use std::sync::Arc;

use crate::error::VmmError;
use crate::hypervisor::Stage2Mapper;
use crate::layout::{IPA_LIMIT, host_page_size};
use crate::mem::GuestMemory;

/// Enough for 7680x4320 pixels, and as much as a viewer has room for.
pub(super) const SIZE: usize = 128 << 20;

/// What the picture's place is reckoned from, wherever the guest has the memory. No guest's RAM is there, so nobody
/// takes a picture in one for a picture in the other.
pub(super) const BASE: u64 = IPA_LIMIT - SIZE as u64;

pub(super) struct VideoMemory {
    memory: Arc<GuestMemory>,
    mapper: Arc<dyn Stage2Mapper>,
    /// The bus's own parts of the guest's addresses, and all that the guest may choose from.
    windows: Vec<Range<u64>>,
    at: Option<u64>,
    /// The guest had it at some time since it was last all zeros.
    was_there: bool,
}

impl VideoMemory {
    pub(super) fn new(
        ram: &GuestMemory,
        mapper: Arc<dyn Stage2Mapper>,
        windows: Vec<Range<u64>>,
    ) -> io::Result<Self> {
        if ram.end_ipa() > BASE {
            return Err(io::Error::other(
                "the guest has too much RAM to have a screen on the VMBus beside it",
            ));
        }
        if !windows.iter().any(|window| window.end.saturating_sub(window.start) >= SIZE as u64) {
            return Err(io::Error::other("the VMBus has no room for the video memory"));
        }
        Ok(Self {
            memory: Arc::new(GuestMemory::new_shm(BASE, SIZE)?),
            mapper,
            windows,
            at: None,
            was_there: false,
        })
    }

    pub(super) fn memory(&self) -> &Arc<GuestMemory> {
        &self.memory
    }

    pub(super) fn is_there(&self) -> bool {
        self.at.is_some()
    }

    /// Have it at `to` and nowhere else, or nowhere. After an error it is where it was, or nowhere.
    pub(super) fn put(&mut self, to: Option<u64>) -> Result<(), VmmError> {
        if to == self.at {
            return Ok(());
        }
        if let Some(to) = to {
            let end = to.checked_add(SIZE as u64);
            let is_inside = end
                .is_some_and(|end| self.windows.iter().any(|window| to >= window.start && end <= window.end));
            if !is_inside || !to.is_multiple_of(host_page_size() as u64) {
                return Err(VmmError::bad_argument("a place for the video memory that isn't on the VMBus"));
            }
        }
        if let Some(at) = self.at {
            self.mapper.unmap(at, SIZE)?;
            self.at = None;
        }
        if let Some(to) = to {
            let owner: Arc<dyn Any + Send + Sync> = self.memory.clone();
            // SAFETY: all of the memory, which starts at a page, is that long and stays for as long as its owner.
            // Nobody here refers to it but by copies that allow for the guest.
            unsafe { self.mapper.map_shared_slice(self.memory.host_ptr(), to, SIZE, true, owner) }?;
            (self.at, self.was_there) = (Some(to), true);
        }
        Ok(())
    }

    /// Make it all zeros, as it is for the first system. No processor may run.
    pub(super) fn clear(&mut self) {
        // Memory that nobody touched takes no room on the PC, and would from then on.
        if std::mem::take(&mut self.was_there) {
            let zeros = vec![0; 1 << 20];
            for at in (0..SIZE).step_by(zeros.len()) {
                let _ = self.memory.write_bytes(BASE + at as u64, &zeros);
            }
        }
    }
}

impl Drop for VideoMemory {
    fn drop(&mut self) {
        if let Err(e) = self.put(None) {
            // A guest may still reach it.
            eprintln!("guesthouse-vmm: take the video memory from the guest: {e}");
            std::mem::forget(Arc::clone(&self.memory));
        }
    }
}

#[cfg(all(test, windows))]
mod tests;
