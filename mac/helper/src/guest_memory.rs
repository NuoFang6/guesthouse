// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's memory, as ranges of this process's own.
//!
//! Kosmodrom's library reads and writes them in place while the guest runs; this keeps them mapped
//! for as long as anything holds them, and says where a guest address lies here.

use std::any::Any;
use std::sync::Arc;

/// The device's page: 16 KiB, as on a Mac with Apple silicon. Every range starts and ends on one.
pub const PAGE_BYTES: u64 = 1 << 14;

/// Why a range of guest memory can't be used as it was given.
type Error = String;

/// One stretch of guest memory, and where it lies here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub guest_address: u64,
    pub length: u64,
    pub host_address: *mut u8,
}

struct Ranges {
    ranges: Vec<Range>,
    /// What keeps the ranges mapped. It goes when the last holder of this memory does.
    _owner: Box<dyn Any + Send + Sync>,
}

// SAFETY: the pointers are to memory that `_owner` keeps mapped and that any thread may touch, and
// this type only ever copies in and out of it.
unsafe impl Send for Ranges {}
// SAFETY: as above. Two threads writing the same place is no more than the guest does itself.
unsafe impl Sync for Ranges {}

/// All of a guest's memory that the device may be told of.
#[derive(Clone)]
pub struct GuestMemory {
    shared: Arc<Ranges>,
}

fn on_a_page(value: u64) -> bool {
    value.is_multiple_of(PAGE_BYTES)
}

impl GuestMemory {
    /// Guest memory that is mapped in this process already.
    ///
    /// Each range has to start and end on one of the device's pages, in the guest and here, and no
    /// two may share a guest address.
    ///
    /// # Safety
    ///
    /// Every range must be mapped at `host_address`, readable and writable, for as long as `owner`
    /// lives, and nothing in this process may hold a reference into it.
    pub unsafe fn from_ranges(ranges: Vec<Range>, owner: Box<dyn Any + Send + Sync>) -> Result<Self, Error> {
        for (index, range) in ranges.iter().enumerate() {
            let Some(end) = range.guest_address.checked_add(range.length) else {
                return Err(format!(
                    "the range at {:#x} runs past the end of all addresses",
                    range.guest_address
                ));
            };
            if range.length == 0
                || !on_a_page(range.guest_address)
                || !on_a_page(range.length)
                || !on_a_page(range.host_address as u64)
                || range.host_address.is_null()
                || (range.host_address as u64).checked_add(range.length).is_none()
            {
                return Err(format!(
                    "the range at {:#x} doesn't lie on the device's pages",
                    range.guest_address
                ));
            }
            let overlaps = |other: &Range| {
                range.guest_address < other.guest_address + other.length && other.guest_address < end
            };
            if ranges[..index].iter().any(overlaps) {
                return Err(format!("two ranges hold the address {:#x}", range.guest_address));
            }
        }
        Ok(Self { shared: Arc::new(Ranges { ranges, _owner: owner }) })
    }

    pub fn ranges(&self) -> &[Range] {
        &self.shared.ranges
    }
}

/// Zeroed memory of this process's own as one range at a guest address, for tests.
#[cfg(any(test, feature = "test-memory"))]
pub fn for_test(guest_address: u64, length: u64) -> GuestMemory {
    use std::alloc::{Layout, alloc_zeroed, dealloc};
    struct Owned(*mut u8, Layout);
    // SAFETY: the allocation is this value's alone, and only freed by its drop.
    unsafe impl Send for Owned {}
    // SAFETY: as above.
    unsafe impl Sync for Owned {}
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: allocated with this layout, freed once.
            unsafe { dealloc(self.0, self.1) };
        }
    }
    let layout = Layout::from_size_align(length as usize, PAGE_BYTES as usize).expect("a layout");
    // SAFETY: the layout has a size.
    let start = unsafe { alloc_zeroed(layout) };
    assert!(!start.is_null());
    let range = Range { guest_address, length, host_address: start };
    // SAFETY: the allocation is `length` bytes, lives as long as the owner, and nothing holds a
    // reference into it.
    unsafe { GuestMemory::from_ranges(vec![range], Box::new(Owned(start, layout))) }.expect("memory")
}
