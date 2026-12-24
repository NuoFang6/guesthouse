// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Giving the PC the guest RAM that the guest says is free, while the guest runs.
//!
//! Guest RAM is a section, and Windows never takes back what it has promised for one. But the RAM behind its
//! pages can be had back, see `discard_guest_ram`: Windows may use it for something else without keeping what is in
//! it. The next access finds what was there or zeros.
//! The hypervisor has the guest on the same pages, so it is kept from them meanwhile, see [`GuestSide`].
//! Unmapping them first is what crosvm (BSD licence) does for its balloon on Windows as well.
//!
//! Nothing that somebody uses is given back:
//! - A device reaches guest RAM through [`GuestMemory::checked_offset`], with a [`DmaGuard`] for as long as it
//!   does. The pages are closed there first, as SMRAM is, and then the transfers in flight are waited for.
//! - What is mapped for longer, as a viewer's picture is, is kept with [`GuestMemory::keep`].
//! - RAM that another program has is never given back.

use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use super::*;
use crate::os::SUPERPAGE_ALIGN;

/// Windows notes each piece of the guest's memory that was mapped by itself. Pieces of this size are few, however
/// a guest chooses them, and the hypervisor keeps its large pages for the rest. Linux reports no smaller ones.
const PIECE: u64 = SUPERPAGE_ALIGN as u64;
/// The guest and the devices wait for no more than this at a time.
const MOST_AT_ONCE: u64 = 32 * PIECE;
/// What a guest reports beyond this stays with it. It says so again when the pages were used and are free again.
const MOST_PER_SECOND: u64 = 4 << 30;

/// The hypervisor's side of guest RAM.
pub(crate) trait GuestSide: Send + Sync {
    /// Keep the guest from these whole pieces while `free` runs, and let it go on there after that. After an error
    /// `free` may not have run, and this isn't to be tried again.
    fn without_guest(&self, gpa: u64, len: u64, free: &mut dyn FnMut()) -> Result<(), VmmError>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Range {
    start: u64,
    end: u64,
}

type KeptRanges = Arc<Mutex<Vec<Range>>>;

/// Pages that are not given back for as long as this is there.
pub(crate) struct Kept {
    all: KeptRanges,
    range: Range,
}

impl Drop for Kept {
    fn drop(&mut self) {
        let mut all = lock(&self.all);
        if let Some(at) = all.iter().position(|range| *range == self.range) {
            all.swap_remove(at);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub(super) struct GiveBack {
    /// What devices don't reach now, as `tseg_dma_pages` says it.
    closed_pages: AtomicU64,
    /// Locked while pages are given back, so that nobody begins to keep them then.
    kept: KeptRanges,
    guest: Mutex<Option<Arc<dyn GuestSide>>>,
    /// The second that is counted, and what was given back in it.
    lately: Mutex<Option<(Instant, u64)>>,
    failed: AtomicBool,
    /// How many bytes, since the start.
    so_far: AtomicU64,
}

impl GiveBack {
    #[inline]
    pub(super) fn is_closed(&self, gpa: u64, end: u64) -> bool {
        let pages = self.closed_pages.load(Ordering::Acquire);
        let start = (pages >> 32) << 12;
        let size = (pages & u64::from(u32::MAX)) << 12;
        size != 0 && gpa < start + size && end > start
    }

    /// How much of `wanted` may be given back now.
    fn allowance(&self, wanted: u64, now: Instant) -> u64 {
        let mut lately = lock(&self.lately);
        let (since, so_far) = match *lately {
            Some((since, so_far)) if now.duration_since(since) < Duration::from_secs(1) => (since, so_far),
            _ => (now, 0),
        };
        let allowed = wanted.min(MOST_PER_SECOND - so_far);
        *lately = Some((since, so_far + allowed));
        allowed
    }
}

/// Closed for devices until this is dropped.
struct Closed<'a>(&'a AtomicU64);

impl<'a> Closed<'a> {
    fn new(pages: &'a AtomicU64, range: Range) -> Self {
        pages.store(((range.start >> 12) << 32) | ((range.end - range.start) >> 12), Ordering::SeqCst);
        Self(pages)
    }
}

impl Drop for Closed<'_> {
    fn drop(&mut self) {
        self.0.store(0, Ordering::SeqCst);
    }
}

/// The first pages from `from.start` on that nobody keeps, in whole pieces.
fn first_free(kept: &[Range], from: Range, piece: u64) -> Option<Range> {
    let Range { mut start, end } = from;
    while start < end {
        let Some(in_the_way) = kept.iter().find(|k| k.start < start + piece && k.end > start) else {
            let next = kept.iter().map(|k| k.start / piece * piece).filter(|next| *next > start);
            return Some(Range { start, end: next.fold(end, u64::min) });
        };
        start = in_the_way.end.next_multiple_of(piece);
    }
    None
}

impl GuestMemory {
    /// Whom to ask before pages are given back, once a guest runs on this memory.
    pub(crate) fn set_guest_side(&self, guest: Arc<dyn GuestSide>) {
        *lock(&self.give_back.guest) = Some(guest);
    }

    /// Have these pages stay as they are, for who reaches them past [`Self::checked_offset`] or for longer than a
    /// transfer. `None` if they aren't all guest RAM.
    pub(crate) fn keep(&self, gpa: u64, len: usize) -> Option<Kept> {
        let all = Arc::clone(&self.give_back.kept);
        // Waits for what is being given back, which is closed until then.
        let mut ranges = lock(&all);
        self.checked_offset(gpa, len)?;
        let range = Range { start: gpa, end: gpa + len as u64 };
        ranges.push(range);
        drop(ranges);
        Some(Kept { all, range })
    }

    /// Give back the whole pieces in `[gpa, gpa + len)` that nobody uses, and return how many bytes that were. What
    /// is in them after that is not defined. `None` if the range is not all guest RAM.
    ///
    /// The caller must not hold a [`DmaGuard`], as this waits for all of them.
    pub fn discard_range(&self, gpa: u64, len: usize) -> Option<usize> {
        self.discard_range_until(gpa, len, || false)
    }

    /// As [`Self::discard_range`], and leaves the rest alone once `stopped` says so.
    pub(crate) fn discard_range_until(
        &self,
        gpa: u64,
        len: usize,
        stopped: impl Fn() -> bool,
    ) -> Option<usize> {
        self.checked_offset(gpa, len)?;
        let GiveBack { kept, guest, failed, .. } = &self.give_back;
        if self.is_shared_with_external_worker() || failed.load(Ordering::Acquire) {
            return Some(0);
        }
        let guest = lock(guest).clone();
        // Without a guest there is nobody to take it from.
        let piece = if guest.is_some() { PIECE } else { host_page_size() as u64 };
        let start = gpa.checked_next_multiple_of(piece)?;
        let end = (gpa + len as u64) / piece * piece;
        if end <= start {
            return Some(0);
        }
        let end = match guest {
            Some(_) => start + self.give_back.allowance(end - start, Instant::now()),
            None => end,
        };

        let (mut at, mut freed) = (start, 0);
        while at < end && !stopped() {
            let kept = lock(kept);
            let part = Range { start: at, end: end.min(at + MOST_AT_ONCE) };
            let Some(free) = first_free(&kept, part, piece) else {
                at = part.end;
                continue;
            };
            match self.give_back_now(free, guest.as_deref()) {
                Ok(()) => freed += free.end - free.start,
                Err(err) => {
                    eprintln!("guesthouse-vmm: the guest keeps its free memory from now on: {err}");
                    failed.store(true, Ordering::Release);
                    break;
                }
            }
            at = free.end;
        }
        self.give_back.so_far.fetch_add(freed, Ordering::Relaxed);
        Some(freed as usize)
    }

    #[cfg(test)]
    pub(crate) fn given_back(&self) -> u64 {
        self.give_back.so_far.load(Ordering::Relaxed)
    }

    fn give_back_now(&self, range: Range, guest: Option<&dyn GuestSide>) -> Result<(), VmmError> {
        let len = (range.end - range.start) as usize;
        let offset = self.checked_offset(range.start, len).ok_or(VmmError::Denied)?;
        let _closed = Closed::new(&self.give_back.closed_pages, range);
        self.drain_inflight_dma();
        let mut result = Ok(());
        let mut free = || {
            // SAFETY: whole pages of our own mapping, just found to be in it. No device reaches them now, and who
            // else reads guest RAM expects any bytes there.
            result = unsafe { crate::os::discard_guest_ram(self.ptr.as_ptr().add(offset), len) };
        };
        match guest {
            Some(guest) => guest.without_guest(range.start, len as u64, &mut free)?,
            None => free(),
        }
        result.map_err(|e| VmmError::hypervisor(format!("take pages back from the VMM: {e}")))
    }
}

#[cfg(test)]
mod tests;
