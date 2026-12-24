// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Guest physical memory of a partition.

use std::any::Any;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use windows_sys::Win32::System::Hypervisor::*;

use super::api::check;
use super::partition::WhpPartition;
use crate::arch::x86_64::X86PFlashBacking;
use crate::error::VmmError;
use crate::hypervisor::Stage2Mapper;
use crate::mem::{GuestMemory, GuestSide};
use crate::os::host_page_size;

const RAM_FLAGS: WHV_MAP_GPA_RANGE_FLAGS =
    WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute | WHvMapGpaRangeFlagWrite;
/// How often to try to map pages again that were given back, in case Windows is short of memory.
const TRIES: u32 = 10;
const BETWEEN_TRIES: Duration = Duration::from_millis(10);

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
pub(super) struct Mappings {
    table: Mutex<Vec<Mapping>>,
    /// Goes up when RAM is taken from the guest to be given back, and again when the guest has it again. So it is
    /// odd in between.
    taken: AtomicU64,
    /// The guest didn't get some of its RAM again.
    lost: AtomicBool,
}

/// What there is to do about an access that the guest left at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    /// The RAM there was being given back, and the guest has it again. The same instruction finds it.
    Again,
    /// The RAM there is lost, and the guest can't go on.
    Lost,
    /// It is to be carried out for the guest.
    ToDo,
}

impl Mappings {
    fn lock(&self) -> MutexGuard<'_, Vec<Mapping>> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// To be asked before the guest runs, for [`Self::access`].
    pub(super) fn taken(&self) -> u64 {
        self.taken.load(Ordering::SeqCst)
    }

    /// Why the guest left at `gpa`, if `taken` was the number before it ran. Waits for RAM that is just being given
    /// back. Each [`Access::Again`] is for a time that this was done, so no guest stays at one instruction for good.
    pub(super) fn access(&self, gpa: u64, taken: u64) -> Access {
        let lost = self.lost.load(Ordering::SeqCst);
        if !lost && taken.is_multiple_of(2) && self.taken() == taken {
            return Access::ToDo;
        }
        let table = self.lock();
        if !table.iter().any(|m| m.writable && m.host(gpa, 1).is_some()) {
            return Access::ToDo;
        }
        if self.lost.load(Ordering::SeqCst) { Access::Lost } else { Access::Again }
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
        // No reference that counts, as the partition's table has one to the memory.
        mem.set_guest_side(Arc::new(Ram(Arc::downgrade(&self.partition))));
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
        let flags = if writable { RAM_FLAGS } else { RAM_FLAGS & !WHvMapGpaRangeFlagWrite };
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

/// The guest's RAM, for who gives some of it back.
struct Ram(Weak<WhpPartition>);

impl GuestSide for Ram {
    fn without_guest(&self, gpa: u64, len: u64, free: &mut dyn FnMut()) -> Result<(), VmmError> {
        let gone = || VmmError::bad_argument("the guest has no such RAM");
        let partition = self.0.upgrade().ok_or_else(gone)?;
        let size = usize::try_from(len).map_err(|_| gone())?;
        let (api, mappings) = (partition.api, &partition.mappings);
        // Held to the end, so a processor that leaves the guest for this waits in `Mappings::access`.
        let table = mappings.lock();
        let host = table.iter().filter(|m| m.writable).find_map(|m| m.host(gpa, size)).ok_or_else(gone)?;
        mappings.taken.fetch_add(1, Ordering::SeqCst);
        // SAFETY: a part of a range that is mapped in this partition.
        let result = unsafe { (api.WHvUnmapGpaRange)(partition.handle, gpa, len) };
        let unmapped = check("WHvUnmapGpaRange", result);
        if unmapped.is_ok() {
            free();
        }
        // Also after an error, as some of it may be gone. Windows replaces what is still there.
        let map = || {
            let host = host as *const c_void;
            // SAFETY: the same memory as before, which the table's entry stands for.
            let result = unsafe { (api.WHvMapGpaRange)(partition.handle, host, gpa, len, RAM_FLAGS) };
            check("WHvMapGpaRange", result)
        };
        let mut mapped = map();
        for _ in 1..TRIES {
            if mapped.is_ok() {
                break;
            }
            std::thread::sleep(BETWEEN_TRIES);
            mapped = map();
        }
        if mapped.is_err() {
            mappings.lost.store(true, Ordering::SeqCst);
        }
        mappings.taken.fetch_add(1, Ordering::SeqCst);
        drop(table);
        unmapped.and(mapped)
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

#[cfg(test)]
mod tests;
