// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Guest memory for Kosmodrom: a guest physical address turned into a place in this process, through
//! the mappings `guest_ram` made of the files QEMU handed over.
//!
//! Kosmodrom's memory is read and written in place, by the guest and by this process at once (the
//! device page, the kernel block, a context's block, regions). So a [`Window`] hands out no
//! references to plain data: words are atomics, as kosm_protocol.h says which are, and bytes are
//! copied out before anything checks them.

use crate::guest_memory::GuestMemory;
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicU64};

/// Where `length` bytes at guest address `address` lie here, if one range holds them all.
pub fn host_pointer(memory: &GuestMemory, address: u64, length: u64) -> Option<*mut u8> {
    let end = address.checked_add(length)?;
    let range = memory
        .ranges()
        .iter()
        .find(|range| range.guest_address <= address && end <= range.guest_address + range.length)?;
    // SAFETY: the offset lies inside the range, which `GuestMemory` was promised is mapped.
    Some(unsafe { range.host_address.add((address - range.guest_address) as usize) })
}

/// A stretch of guest memory Kosmodrom shares with the guest, held mapped by the memory it came from.
#[derive(Clone)]
pub struct Window {
    base: *mut u8,
    length: usize,
    _memory: GuestMemory,
}

// SAFETY: the pointer is to memory that `_memory` keeps mapped and any thread may touch; this type
// only copies in and out of it and makes atomics of aligned words.
unsafe impl Send for Window {}
// SAFETY: as above.
unsafe impl Sync for Window {}

impl Window {
    /// The guest's bytes at `address`, if they are all guest memory in one range.
    pub fn new(memory: &GuestMemory, address: u64, length: u64) -> Option<Self> {
        let base = host_pointer(memory, address, length)?;
        Some(Self { base, length: usize::try_from(length).ok()?, _memory: memory.clone() })
    }

    /// A place of `bytes` bytes at `offset`, if it lies inside.
    fn at(&self, offset: usize, bytes: usize) -> Option<*mut u8> {
        let end = offset.checked_add(bytes)?;
        // SAFETY: the offset is inside the window, which is mapped.
        (end <= self.length).then(|| unsafe { self.base.add(offset) })
    }

    /// An aligned 32-bit word that the guest may write at the same time.
    pub fn word(&self, offset: usize) -> Option<&AtomicU32> {
        let place = self.at(offset, 4)?;
        // SAFETY: four bytes are mapped there for as long as `self` lives; the place is aligned
        // (windows start on a page, the offset is checked); the other writer is the guest.
        offset.is_multiple_of(4).then(|| unsafe { AtomicU32::from_ptr(place.cast()) })
    }

    /// An aligned 64-bit word that the guest may write at the same time.
    pub fn word64(&self, offset: usize) -> Option<&AtomicU64> {
        let place = self.at(offset, 8)?;
        // SAFETY: as for `word`, with eight bytes.
        offset.is_multiple_of(8).then(|| unsafe { AtomicU64::from_ptr(place.cast()) })
    }

    /// Copies bytes out. `false` if they are not all inside.
    pub fn read(&self, offset: usize, out: &mut [u8]) -> bool {
        let Some(from) = self.at(offset, out.len()) else { return false };
        // SAFETY: all of `out.len()` bytes are mapped there, and `out` is not guest memory.
        unsafe { ptr::copy_nonoverlapping(from, out.as_mut_ptr(), out.len()) };
        true
    }

    /// Copies bytes in. `false` if they are not all inside.
    pub fn write(&self, offset: usize, bytes: &[u8]) -> bool {
        let Some(to) = self.at(offset, bytes.len()) else { return false };
        // SAFETY: all of `bytes.len()` bytes are mapped there, and `bytes` is not guest memory.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        true
    }

    /// Where the window starts here: for the helper's dylib, which reads regions in place.
    #[allow(dead_code)]
    pub fn base(&self) -> *mut u8 {
        self.base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn a_window_lies_in_one_range_and_hands_out_aligned_words_only() {
        let memory = crate::guest_memory::for_test(0x4000_0000, 0x10000);
        assert!(Window::new(&memory, 0x4000_c000, 0x8000).is_none());
        let window = Window::new(&memory, 0x4000_4000, 0x4000).unwrap();
        window.word64(128).unwrap().store(7, Ordering::Release);
        assert_eq!(window.word(128).unwrap().load(Ordering::Acquire), 7);
        assert!(window.word(130).is_none());
        assert!(window.word64(0x4000 - 4).is_none());
        let mut out = [0u8; 4];
        assert!(window.read(128, &mut out));
        assert_eq!(out, [7, 0, 0, 0]);
        assert!(!window.write(0x3fff, &[1, 2]));
    }
}
