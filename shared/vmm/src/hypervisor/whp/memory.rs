// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Guest physical memory of a partition.
//!
//! A guest gets its RAM piece by piece, each when it first gets there. Windows would do that by itself, but page by
//! page, and on a busy PC each page costs the guest a tenth of a millisecond: 8 seconds for 256 MiB. Asked for a
//! whole piece at once, it takes less than that for all 512 pages. So the guest leaves at the first access, finds the
//! piece there, and does its instruction again. What it never gets to takes nothing from the PC.
//! RAM that it gives back is missing again after that, so it gets it as fast the next time.

use std::any::Any;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use windows_sys::Win32::System::Hypervisor::*;

use super::api::check;
use super::partition::WhpPartition;
use crate::arch::x86_64::X86PFlashBacking;
use crate::error::VmmError;
use crate::hypervisor::Stage2Mapper;
use crate::mem::{GuestMemory, GuestSide};
use crate::os::{SUPERPAGE_ALIGN, has_ram_to_spare, host_page_size};

const PIECE: u64 = SUPERPAGE_ALIGN as u64;
const RAM_FLAGS: WHV_MAP_GPA_RANGE_FLAGS =
    WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute | WHvMapGpaRangeFlagWrite;

struct Mapping {
    ipa: u64,
    size: u64,
    /// The address in this process.
    host: usize,
    writable: bool,
    /// For RAM, whether the guest has each piece by now. Of anything else it has all from the start.
    pieces: Option<Vec<bool>>,
    /// Whether the guest may still have some of what counts as missing. Then the memory is kept for good.
    unsure: bool,
    /// What keeps the memory alive, for as long as the guest can reach it.
    _owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl Mapping {
    /// Where the guest's `size` bytes at `gpa` are, if all of them are in here.
    fn host(&self, gpa: u64, size: usize) -> Option<usize> {
        let offset = gpa.checked_sub(self.ipa)?;
        (offset.checked_add(size as u64)? <= self.size).then_some(self.host + offset as usize)
    }

    /// Where a piece is. They begin at multiples of their size, so the first and the last may be shorter.
    fn piece(&self, index: usize) -> Range<u64> {
        let start = (self.ipa / PIECE + index as u64) * PIECE;
        start.max(self.ipa)..(start + PIECE).min(self.ipa + self.size)
    }

    /// What the guest has of it, in as few ranges as that takes.
    fn there(&self) -> Vec<Range<u64>> {
        let all = self.ipa..self.ipa + self.size;
        self.pieces.as_ref().map_or_else(|| vec![all], |pieces| self.ranges(pieces, true))
    }

    /// The pieces that the guest has, or those that it doesn't have.
    fn ranges(&self, pieces: &[bool], there: bool) -> Vec<Range<u64>> {
        let mut ranges: Vec<Range<u64>> = Vec::new();
        for (index, _) in pieces.iter().enumerate().filter(|(_, piece)| **piece == there) {
            let piece = self.piece(index);
            match ranges.last_mut() {
                Some(last) if last.end == piece.start => last.end = piece.end,
                _ => ranges.push(piece),
            }
        }
        ranges
    }

    /// Take all of it from the guest. After an error it still has some.
    fn unmap(&mut self, partition: &WhpPartition) -> Result<(), VmmError> {
        let mut result = Ok(());
        for range in self.there() {
            let unmapped = unmap(partition, &range);
            self.mark(&range, unmapped.is_err());
            result = result.and(unmapped);
        }
        if self.unsure {
            return result.and(Err(VmmError::hypervisor("the guest may still have some of its RAM")));
        }
        result
    }

    /// Take some pieces of RAM from the guest. It gets each again at its next access there.
    fn take(&mut self, partition: &WhpPartition, range: &Range<u64>) -> Result<(), VmmError> {
        for there in self.there() {
            let part = there.start.max(range.start)..there.end.min(range.end);
            if part.is_empty() {
                continue;
            }
            let taken = unmap(partition, &part);
            if taken.is_err() {
                // Some of it may be gone. Windows replaces what is still there.
                let host = self.host + (part.start - self.ipa) as usize;
                self.not_taken(&part, map(partition, host, &part).is_ok());
                return taken;
            }
            self.mark(&part, false);
        }
        Ok(())
    }

    /// Note what became of pieces that Windows didn't take. Unless they are all `back`, the guest may still have some.
    fn not_taken(&mut self, part: &Range<u64>, back: bool) {
        self.mark(part, back);
        self.unsure |= !back;
    }

    /// Note whether the guest has these pieces.
    fn mark(&mut self, range: &Range<u64>, there: bool) {
        let first = self.ipa / PIECE;
        if let Some(pieces) = &mut self.pieces {
            let (start, end) = (range.start / PIECE - first, range.end.div_ceil(PIECE) - first);
            pieces[start as usize..end as usize].fill(there);
        }
    }
}

/// Which of the guest's addresses are taken, and by what. Each is given out once.
#[derive(Default)]
struct Places {
    mapped: Vec<Mapping>,
    /// Where they start and end.
    reserved: Vec<(u64, u64)>,
}

impl Places {
    /// The end of what starts at `at`, if all of that is free.
    fn free_until(&self, at: u64, size: u64) -> Result<u64, VmmError> {
        let page = host_page_size() as u64;
        if size == 0 || !at.is_multiple_of(page) || !size.is_multiple_of(page) {
            return Err(VmmError::bad_argument("empty or unaligned guest memory"));
        }
        let end = at.checked_add(size).ok_or_else(|| VmmError::bad_argument("guest address overflow"))?;
        let mapped = self.mapped.iter().map(|m| (m.ipa, m.ipa + m.size));
        // Windows would replace what is there without a word.
        if mapped.chain(self.reserved.iter().copied()).any(|(start, stop)| at < stop && end > start) {
            return Err(VmmError::Exists);
        }
        Ok(end)
    }
}

/// All mappings of a partition, and what is kept free for others.
#[derive(Default)]
pub(super) struct Mappings {
    places: Mutex<Places>,
    /// How many pieces of RAM the guest was given so far.
    given: AtomicU64,
}

/// What there is to do about an access that the guest left at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Access {
    /// The RAM is there now. The same instruction finds it.
    Again,
    /// Windows refuses the guest its RAM. It can be asked again.
    Failed(VmmError),
    /// There is no RAM. It is to be carried out for the guest.
    ToDo,
}

impl Mappings {
    fn lock(&self) -> MutexGuard<'_, Places> {
        self.places.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// To be asked before a processor runs, for [`Self::access`].
    pub(super) fn given(&self) -> u64 {
        self.given.load(Ordering::SeqCst)
    }

    /// See to it that the guest has its RAM at `gpa`, where a processor left it. `given` is what [`Self::given`] was
    /// before that ran. Each [`Access::Again`] is for a piece that was given to the guest since then, so a processor
    /// stays at one instruction only while the guest gives that piece back over and over. Even then a cancel ends it.
    pub(super) fn access(&self, partition: &WhpPartition, gpa: u64, given: u64) -> Access {
        let piece = {
            let mut places = self.lock();
            let of_ram = |m: &&mut Mapping| m.pieces.is_some() && m.host(gpa, 1).is_some();
            let Some(ram) = places.mapped.iter_mut().find(of_ram) else { return Access::ToDo };
            let index = (gpa / PIECE - ram.ipa / PIECE) as usize;
            let piece = ram.piece(index);
            let host = ram.host + (piece.start - ram.ipa) as usize;
            if ram.pieces.as_ref().is_some_and(|pieces| pieces[index]) {
                // Another processor was here first.
                return if self.given() == given { Access::ToDo } else { Access::Again };
            }
            if let Err(err) = map(partition, host, &piece) {
                return Access::Failed(err);
            }
            ram.mark(&piece, true);
            self.given.fetch_add(1, Ordering::SeqCst);
            piece
        };
        // The others can go on meanwhile.
        populate(partition, &piece);
        Access::Again
    }

    /// Give the guest all RAM that it doesn't have yet, for when it isn't known what it needs. Its pages come one by one
    /// then, so that this takes nothing from the PC.
    pub(super) fn give_all(&self, partition: &WhpPartition) -> Result<(), VmmError> {
        for ram in self.lock().mapped.iter_mut() {
            let missing = ram.pieces.as_ref().map(|pieces| ram.ranges(pieces, false));
            for range in missing.iter().flatten() {
                map(partition, ram.host + (range.start - ram.ipa) as usize, range)?;
                ram.mark(range, true);
                self.given.fetch_add(1, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    /// Read what the guest finds at `gpa`. `false` when that isn't mapped.
    pub(super) fn read(&self, gpa: u64, data: &mut [u8]) -> bool {
        let places = self.lock();
        let Some(host) = places.mapped.iter().find_map(|m| m.host(gpa, data.len())) else { return false };
        for (i, byte) in data.iter_mut().enumerate() {
            // SAFETY: within a mapping, which stays while the table is locked. The guest may write to it at
            // the same time, hence volatile.
            *byte = unsafe { ((host + i) as *const u8).read_volatile() };
        }
        true
    }

    /// Write for the guest at `gpa`. `false` when that isn't mapped, or for reading only.
    pub(super) fn write(&self, gpa: u64, data: &[u8]) -> bool {
        let places = self.lock();
        let place = places.mapped.iter().filter(|m| m.writable).find_map(|m| m.host(gpa, data.len()));
        let Some(host) = place else { return false };
        for (i, byte) in data.iter().enumerate() {
            // SAFETY: as in `read`, and the guest may write here.
            unsafe { ((host + i) as *mut u8).write_volatile(*byte) };
        }
        true
    }
}

/// A part of the guest's addresses for memory that doesn't come by a [`WhpStage2Mapper`]. Until this is dropped,
/// nobody else gets any of it. Whoever has it takes out all that is mapped there before that.
pub struct WhpReservation {
    partition: Arc<WhpPartition>,
    place: (u64, u64),
}

impl WhpReservation {
    /// [`VmmError::Exists`] if something is there already, or another has it.
    pub fn new(partition: Arc<WhpPartition>, at: u64, size: u64) -> Result<Self, VmmError> {
        let mut places = partition.mappings.lock();
        let place = (at, places.free_until(at, size)?);
        places.reserved.push(place);
        drop(places);
        Ok(Self { partition, place })
    }
}

impl Drop for WhpReservation {
    fn drop(&mut self) {
        // No two are the same.
        self.partition.mappings.lock().reserved.retain(|place| *place != self.place);
    }
}

/// Give the guest a piece of its RAM, which is at `host` in this process.
fn map(partition: &WhpPartition, host: usize, piece: &Range<u64>) -> Result<(), VmmError> {
    let size = piece.end - piece.start;
    // SAFETY: the table has it as a part of the guest's RAM, whose owner it keeps until it is unmapped here or
    // the partition is gone.
    let result = unsafe {
        (partition.api.WHvMapGpaRange)(partition.handle, host as *const _, piece.start, size, RAM_FLAGS)
    };
    check("WHvMapGpaRange", result)
}

/// Take what was mapped from the guest.
fn unmap(partition: &WhpPartition, range: &Range<u64>) -> Result<(), VmmError> {
    let size = range.end - range.start;
    // SAFETY: this only takes something from the partition.
    let result = unsafe { (partition.api.WHvUnmapGpaRange)(partition.handle, range.start, size) };
    check("WHvUnmapGpaRange", result)
}

/// Have Windows put all pages of a piece in place now. If it doesn't, or if the PC has little RAM left, each page comes
/// when the guest gets to it. Windows clears a page that nobody had yet, as it does then.
fn populate(partition: &WhpPartition, piece: &Range<u64>) {
    if !has_ram_to_spare() {
        return;
    }
    let range = WHV_MEMORY_RANGE_ENTRY { GuestAddress: piece.start, SizeInBytes: piece.end - piece.start };
    let how = WHV_ADVISE_GPA_RANGE_POPULATE { AccessType: WHvMemoryAccessWrite, ..Default::default() };
    // SAFETY: one range, and the structure that goes with this advice, of the size said. Windows only reads both.
    let _ = unsafe {
        (partition.api.WHvAdviseGpaRange)(
            partition.handle,
            &raw const range,
            1,
            WHvAdviseGpaRangeCodePopulate,
            (&raw const how).cast(),
            size_of_val(&how) as u32,
        )
    };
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

    /// Have the guest find all of its RAM, each piece at the first access there.
    pub fn map_guest_memory(&self, mem: &Arc<GuestMemory>) -> Result<(), VmmError> {
        for span in mem.ram_spans() {
            let owner = Arc::clone(mem) as Arc<dyn Any + Send + Sync>;
            let pieces = (span.gpa + span.size as u64).div_ceil(PIECE) - span.gpa / PIECE;
            let pieces = Some(vec![false; pieces as usize]);
            self.insert(span.host_ptr, span.gpa, span.size, true, pieces, Some(owner))?;
        }
        // No reference that counts, as the partition's table has one to the memory.
        mem.set_guest_side(Arc::new(Ram(Arc::downgrade(&self.partition))));
        Ok(())
    }

    /// Map a firmware image read-only, and keep it.
    pub fn map_rom(&self, rom: Arc<X86PFlashBacking>, ipa: u64) -> Result<(), VmmError> {
        let bytes = (*rom).as_ref();
        self.insert(bytes.as_ptr().cast_mut(), ipa, bytes.len(), false, None, Some(Arc::clone(&rom) as _))
    }

    fn insert(
        &self,
        host_ptr: *mut u8,
        ipa: u64,
        size: usize,
        writable: bool,
        pieces: Option<Vec<bool>>,
        owner: Option<Arc<dyn Any + Send + Sync>>,
    ) -> Result<(), VmmError> {
        if host_ptr.is_null() || !(host_ptr as usize).is_multiple_of(host_page_size()) {
            return Err(VmmError::bad_argument("null or unaligned memory to map"));
        }
        let size = size as u64;
        let mut places = self.partition.mappings.lock();
        places.free_until(ipa, size)?;
        if pieces.is_none() {
            let flags = if writable { RAM_FLAGS } else { RAM_FLAGS & !WHvMapGpaRangeFlagWrite };
            // SAFETY: the caller vouches for the range, which `owner` or the caller keeps mapped until
            // it is unmapped here or the partition is gone.
            let result = unsafe {
                (self.partition.api.WHvMapGpaRange)(self.partition.handle, host_ptr.cast(), ipa, size, flags)
            };
            check("WHvMapGpaRange", result)?;
        }
        places.mapped.push(Mapping {
            ipa,
            size,
            host: host_ptr as usize,
            writable,
            pieces,
            unsure: false,
            _owner: owner,
        });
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
        // Held to the end, so a processor that leaves the guest for this waits in `Mappings::access`.
        let mut places = partition.mappings.lock();
        let of_ram = |m: &&mut Mapping| m.pieces.is_some() && m.host(gpa, size).is_some();
        let ram = places.mapped.iter_mut().find(of_ram).ok_or_else(gone)?;
        let range = gpa..gpa + len;
        if !range.start.is_multiple_of(PIECE) || !range.end.is_multiple_of(PIECE) {
            return Err(VmmError::bad_argument("only whole pieces of RAM can be given back"));
        }
        let taken = ram.take(&partition, &range);
        if taken.is_ok() {
            free();
        } else {
            // A processor may have left the guest for what was gone for a moment. It is to try again.
            partition.mappings.given.fetch_add(1, Ordering::SeqCst);
        }
        taken
    }
}

impl Stage2Mapper for WhpStage2Mapper {
    fn map(&self, host_ptr: *mut u8, ipa: u64, size: usize, writable: bool) -> Result<(), VmmError> {
        self.insert(host_ptr, ipa, size, writable, None, None)
    }

    unsafe fn map_shared_slice(
        &self,
        host_ptr: *mut u8,
        ipa: u64,
        size: usize,
        writable: bool,
        owner: Arc<dyn Any + Send + Sync>,
    ) -> Result<(), VmmError> {
        self.insert(host_ptr, ipa, size, writable, None, Some(owner))
    }

    fn unmap(&self, ipa: u64, size: usize) -> Result<(), VmmError> {
        let mut places = self.partition.mappings.lock();
        let at = places
            .mapped
            .iter()
            .position(|m| m.ipa == ipa && m.size == size as u64)
            .ok_or_else(|| VmmError::bad_argument("unknown guest memory mapping"))?;
        // On failure the guest may still reach the memory, so its owner stays.
        places.mapped[at].unmap(&self.partition)?;
        places.mapped.swap_remove(at);
        Ok(())
    }
}

impl Drop for WhpStage2Mapper {
    fn drop(&mut self) {
        for mut m in self.partition.mappings.lock().mapped.drain(..) {
            if let Err(err) = m.unmap(&self.partition) {
                eprintln!("guesthouse-vmm: unmap guest memory at 0x{:x}: {err}", m.ipa);
                // A processor may still run on it. Better kept for good than pulled from under it.
                std::mem::forget(m);
            }
        }
    }
}

#[cfg(test)]
mod tests;
