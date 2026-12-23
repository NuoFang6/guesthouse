// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Guest physical memory of a partition.

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};

use windows_sys::Win32::System::Hypervisor::*;

use super::api::check;
use super::partition::WhpPartition;
use crate::arch::x86_64::X86PFlashBacking;
use crate::error::VmmError;
use crate::hypervisor::Stage2Mapper;
use crate::mem::GuestMemory;
use crate::os::host_page_size;

struct Mapping {
    ipa: u64,
    size: u64,
    /// The address in this process.
    host: usize,
    writable: bool,
    /// What keeps the memory alive, for as long as the guest can reach it.
    _owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl Mapping {
    /// Where the guest's `size` bytes at `gpa` are, if all of them are in here.
    fn host(&self, gpa: u64, size: usize) -> Option<usize> {
        let offset = gpa.checked_sub(self.ipa)?;
        (offset.checked_add(size as u64)? <= self.size).then_some(self.host + offset as usize)
    }
}

/// All mappings of a partition.
#[derive(Default)]
pub(super) struct Mappings(Mutex<Vec<Mapping>>);

impl Mappings {
    fn lock(&self) -> MutexGuard<'_, Vec<Mapping>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Read what the guest finds at `gpa`. `false` when that isn't mapped.
    pub(super) fn read(&self, gpa: u64, data: &mut [u8]) -> bool {
        let mappings = self.lock();
        let Some(host) = mappings.iter().find_map(|m| m.host(gpa, data.len())) else { return false };
        for (i, byte) in data.iter_mut().enumerate() {
            // SAFETY: within a mapping, which stays while the table is locked. The guest may write to it at
            // the same time, hence volatile.
            *byte = unsafe { ((host + i) as *const u8).read_volatile() };
        }
        true
    }

    /// Write for the guest at `gpa`. `false` when that isn't mapped, or for reading only.
    pub(super) fn write(&self, gpa: u64, data: &[u8]) -> bool {
        let mappings = self.lock();
        let place = mappings.iter().filter(|m| m.writable).find_map(|m| m.host(gpa, data.len()));
        let Some(host) = place else { return false };
        for (i, byte) in data.iter().enumerate() {
            // SAFETY: as in `read`, and the guest may write here.
            unsafe { ((host + i) as *mut u8).write_volatile(*byte) };
        }
        true
    }
}

/// Maps this process's memory into a partition, and out again when it is dropped.
///
/// A mapping made with [`Stage2Mapper::map_shared_slice`] or [`Self::map_guest_memory`] keeps its
/// memory alive. The hypervisor calls run under the table's lock, so the two always agree.
pub struct WhpStage2Mapper {
    partition: Arc<WhpPartition>,
}

impl WhpStage2Mapper {
    pub fn new(partition: Arc<WhpPartition>) -> Self {
        Self { partition }
    }

    /// Map all of the guest's RAM.
    pub fn map_guest_memory(&self, mem: &Arc<GuestMemory>) -> Result<(), VmmError> {
        for span in mem.ram_spans() {
            let owner = Arc::clone(mem) as Arc<dyn Any + Send + Sync>;
            self.insert(span.host_ptr, span.gpa, span.size, true, Some(owner))?;
        }
        Ok(())
    }

    /// Map a firmware image read-only, and keep it.
    pub fn map_rom(&self, rom: Arc<X86PFlashBacking>, ipa: u64) -> Result<(), VmmError> {
        let bytes = (*rom).as_ref();
        self.insert(bytes.as_ptr().cast_mut(), ipa, bytes.len(), false, Some(Arc::clone(&rom) as _))
    }

    fn insert(
        &self,
        host_ptr: *mut u8,
        ipa: u64,
        size: usize,
        writable: bool,
        owner: Option<Arc<dyn Any + Send + Sync>>,
    ) -> Result<(), VmmError> {
        let page = host_page_size();
        if host_ptr.is_null()
            || size == 0
            || !(host_ptr as usize).is_multiple_of(page)
            || !ipa.is_multiple_of(page as u64)
            || !size.is_multiple_of(page)
        {
            return Err(VmmError::bad_argument("null, empty or unaligned guest memory mapping"));
        }
        let size = size as u64;
        let end = ipa.checked_add(size).ok_or_else(|| VmmError::bad_argument("guest address overflow"))?;
        let mut mappings = self.partition.mappings.lock();
        // Windows would replace what is there without a word.
        if mappings.iter().any(|m| ipa < m.ipa + m.size && end > m.ipa) {
            return Err(VmmError::Exists);
        }
        let mut flags = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute;
        if writable {
            flags |= WHvMapGpaRangeFlagWrite;
        }
        // SAFETY: the caller vouches for the range, which `owner` or the caller keeps mapped until
        // it is unmapped here or the partition is gone.
        let result = unsafe {
            (self.partition.api.WHvMapGpaRange)(self.partition.handle, host_ptr.cast(), ipa, size, flags)
        };
        check("WHvMapGpaRange", result)?;
        mappings.push(Mapping { ipa, size, host: host_ptr as usize, writable, _owner: owner });
        Ok(())
    }
}

impl Stage2Mapper for WhpStage2Mapper {
    fn map(&self, host_ptr: *mut u8, ipa: u64, size: usize, writable: bool) -> Result<(), VmmError> {
        self.insert(host_ptr, ipa, size, writable, None)
    }

    unsafe fn map_shared_slice(
        &self,
        host_ptr: *mut u8,
        ipa: u64,
        size: usize,
        writable: bool,
        owner: Arc<dyn Any + Send + Sync>,
    ) -> Result<(), VmmError> {
        self.insert(host_ptr, ipa, size, writable, Some(owner))
    }

    fn unmap(&self, ipa: u64, size: usize) -> Result<(), VmmError> {
        let mut mappings = self.partition.mappings.lock();
        let at = mappings
            .iter()
            .position(|m| m.ipa == ipa && m.size == size as u64)
            .ok_or_else(|| VmmError::bad_argument("unknown guest memory mapping"))?;
        // SAFETY: exactly this range was mapped above, in this partition.
        let result =
            unsafe { (self.partition.api.WHvUnmapGpaRange)(self.partition.handle, ipa, size as u64) };
        // On failure the guest may still reach the memory, so its owner stays.
        check("WHvUnmapGpaRange", result)?;
        mappings.swap_remove(at);
        Ok(())
    }
}

impl Drop for WhpStage2Mapper {
    fn drop(&mut self) {
        for m in self.partition.mappings.lock().drain(..) {
            // SAFETY: exactly this range was mapped, in this partition.
            let result =
                unsafe { (self.partition.api.WHvUnmapGpaRange)(self.partition.handle, m.ipa, m.size) };
            if let Err(err) = check("WHvUnmapGpaRange", result) {
                eprintln!("guesthouse-vmm: unmap guest memory at 0x{:x}: {err}", m.ipa);
                // A processor may still run on it. Better kept for good than pulled from under it.
                std::mem::forget(m);
            }
        }
    }
}
