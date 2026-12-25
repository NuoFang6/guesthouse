// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Another process's memory in a partition: what a graphics card's driver shows a guest program's process.

use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::System::Hypervisor::*;

use super::api::{CardApi, card_api, check};
use super::partition::WhpPartition;
use crate::error::VmmError;

/// Knows where the guest may still look for memory of a process that has gone.
pub trait LostMemory: Send + Sync {
    /// A processor got to `at`, where nothing is. Says whether it finds memory there now.
    fn fill_in(&self, at: u64) -> bool;

    /// A processor can't go on at `at`, though there should be memory. Says how long it waits before it tries again, or
    /// `None` if that's no use. If it has tried for long enough, it finds other memory there.
    fn replace(&self, at: u64) -> Option<Duration>;
}

/// Nothing in this process ever touches this memory, so what becomes of it is no matter of memory safety here. It's to
/// be unmapped before the other process gives it back.
pub struct WhpForeignMemory {
    partition: Arc<WhpPartition>,
    api: &'static CardApi,
}

impl WhpForeignMemory {
    /// An error if this Windows is too old for it.
    pub fn new(partition: Arc<WhpPartition>) -> Result<Self, VmmError> {
        Ok(Self { partition, api: card_api()? })
    }

    pub fn partition(&self) -> &Arc<WhpPartition> {
        &self.partition
    }

    /// Shows the guest `bytes` at `address` in `process`. What that process may only read, Windows lets the guest
    /// only read too, whatever `writable` says. Nothing else may be at `at`: Windows would replace it
    /// without a word.
    pub fn map(
        &self,
        process: BorrowedHandle<'_>,
        address: u64,
        at: u64,
        bytes: u64,
        writable: bool,
    ) -> Result<(), VmmError> {
        let flags = WHvMapGpaRangeFlagRead | if writable { WHvMapGpaRangeFlagWrite } else { 0 };
        let source = std::ptr::with_exposed_provenance(address as usize);
        let process = process.as_raw_handle().cast();
        // SAFETY: Windows checks the range in the other process, whose handle is open. No memory of this
        // process is passed.
        let result = unsafe { (self.api.map_from)(self.partition.handle, process, source, at, bytes, flags) };
        check("WHvMapGpaRange2", result)?;
        self.fill_in(at, bytes, writable);
        Ok(())
    }

    /// Has all of it there now. Else the guest leaves for the host at each page that it gets to for the first
    /// time. It's no loss but time if it can't be had.
    fn fill_in(&self, at: u64, bytes: u64, writable: bool) {
        let range = WHV_MEMORY_RANGE_ENTRY { GuestAddress: at, SizeInBytes: bytes };
        let how = WHV_ADVISE_GPA_RANGE_POPULATE {
            AccessType: if writable { WHvMemoryAccessWrite } else { WHvMemoryAccessRead },
            ..Default::default()
        };
        // SAFETY: one range, and the advice's own structure with its size.
        let _ = unsafe {
            (self.api.advise)(
                self.partition.handle,
                &raw const range,
                1,
                WHvAdviseGpaRangeCodePopulate,
                (&raw const how).cast(),
                size_of_val(&how) as u32,
            )
        };
    }

    /// Takes away what [`Self::map`] put there.
    pub fn unmap(&self, at: u64, bytes: u64) -> Result<(), VmmError> {
        // SAFETY: numbers only.
        let result = unsafe { (self.partition.api.WHvUnmapGpaRange)(self.partition.handle, at, bytes) };
        check("WHvUnmapGpaRange", result)
    }
}

/// Reads what a processor finds at `at`, which may be another process's memory. This process can't get to that itself.
/// Says whether there is any.
pub(super) fn read_as_guest(partition: &WhpPartition, processor: u32, at: u64, into: &mut [u8]) -> bool {
    /// Windows takes no more at once.
    const MOST: usize = 16;
    if partition.lost_memory.get().is_none() || into.len() > MOST {
        return false;
    }
    let Ok(api) = card_api() else { return false };
    let how = WHV_ACCESS_GPA_CONTROLS {
        Anonymous: WHV_ACCESS_GPA_CONTROLS_0 { CacheType: WHvCacheTypeWriteBack, Reserved: 0 },
    };
    // SAFETY: Windows writes no more than the length it's given, and the processor isn't running meanwhile.
    let result = unsafe {
        (api.read)(partition.handle, processor, at, how, into.as_mut_ptr().cast(), into.len() as u32)
    };
    result >= 0
}

#[cfg(test)]
mod tests;
