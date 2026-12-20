// SPDX-License-Identifier: GPL-2.0-or-later
//! Built-in anonymous RAM-backed paravirtual host-swap (`ram-swap` / `pv-hswap`,
//! `serial = "guesthouse-swap"`, 4 KiB logical / 16 KiB physical / 4 KiB discard).
//!
//! Tracks live 4 KiB sub-pages per 16 KiB Apple Silicon host page (matching QEMU patch
//! `0030-block-ram-swap.patch`):
//! - Reads of unwritten sub-pages zero the guest buffer without faulting the backing mmap.
//! - Discards, write-zeroes, and all-zero 4 KiB writes clear sub-page bits and release whole
//!   16 KiB host pages back to macOS via `MADV_FREE_REUSABLE` + `MADV_FREE`.
//! - Rewriting a reusable host page issues `MADV_FREE_REUSE` first for accurate footprint accounting.

use std::io;
use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use crate::layout::HOST_PAGE_SIZE;
use crate::mem::{volatile_copy_from_guest, volatile_copy_to_guest, volatile_zero_guest};
use crate::virtio::blk::BlockBackend;

const SUBPAGE_SIZE: usize = 4096;
const SUBPAGES_PER_HPAGE: usize = HOST_PAGE_SIZE / SUBPAGE_SIZE; // 4 on Apple Silicon 16 KiB
const FULL_SUB_MASK: u8 = (1u8 << SUBPAGES_PER_HPAGE) - 1; // 0x0f
const HPAGE_REUSABLE: u8 = 0x80;
const NUM_STRIPES: usize = 64;

/// Anonymous `mmap`-backed swap storage with 4 KiB sub-page tracking and 16 KiB page reclaim.
pub struct RamSwapBackend {
    ptr: NonNull<u8>,
    size: u64,
    serial: String,
    hpage_state: Box<[AtomicU8]>,
    stripes: Box<[Mutex<()>]>,
    live_hpages: AtomicU64,
}

// SAFETY: `RamSwapBackend` owns its anonymous mmap and serializes per-host-page state &
// sub-page mutations through 64-way striped mutexes.
unsafe impl Send for RamSwapBackend {}
unsafe impl Sync for RamSwapBackend {}

impl RamSwapBackend {
    /// Allocate a lazy-faulted anonymous swap backing store of `size_bytes` (must be a non-zero
    /// multiple of 16 KiB) with serial `"guesthouse-swap"`.
    pub fn new(size_bytes: u64) -> io::Result<Self> {
        Self::with_serial(size_bytes, "guesthouse-swap".to_string())
    }

    /// Allocate a lazy-faulted anonymous swap backing store with an explicit serial string.
    pub fn with_serial(size_bytes: u64, serial: String) -> io::Result<Self> {
        let hpage = HOST_PAGE_SIZE as u64;
        if size_bytes == 0 || !size_bytes.is_multiple_of(hpage) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("ram-swap size {size_bytes} must be a non-zero multiple of {HOST_PAGE_SIZE}"),
            ));
        }
        let map_len = usize::try_from(size_bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ram-swap size overflows usize"))?;

        // SAFETY: private anonymous mmap is zero-filled on demand (0 RSS until written).
        let raw = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(raw.cast::<u8>())
            .ok_or_else(|| io::Error::other("mmap returned null for ram-swap"))?;

        let num_hpages = (size_bytes / hpage) as usize;
        let mut stripes = Vec::with_capacity(NUM_STRIPES);
        for _ in 0..NUM_STRIPES {
            stripes.push(Mutex::new(()));
        }

        let hpage_state: Box<[AtomicU8]> =
            (0..num_hpages).map(|_| AtomicU8::new(0)).collect::<Vec<_>>().into_boxed_slice();

        Ok(Self {
            ptr,
            size: size_bytes,
            serial,
            hpage_state,
            stripes: stripes.into_boxed_slice(),
            live_hpages: AtomicU64::new(0),
        })
    }

    /// Number of 16 KiB host pages currently holding at least one live 4 KiB sub-page.
    pub fn live_host_pages(&self) -> u64 {
        self.live_hpages.load(Ordering::Relaxed)
    }

    /// Currently allocated swap footprint in bytes (`live_host_pages * 16384`).
    pub fn allocated_bytes(&self) -> u64 {
        self.live_host_pages() * (HOST_PAGE_SIZE as u64)
    }

    #[inline]
    fn madvise_reusable(&self, hp: usize) {
        let page_ptr = unsafe { self.ptr.as_ptr().add(hp * HOST_PAGE_SIZE) };
        #[cfg(target_os = "macos")]
        unsafe {
            libc::madvise(page_ptr.cast(), HOST_PAGE_SIZE, libc::MADV_FREE_REUSABLE);
            libc::madvise(page_ptr.cast(), HOST_PAGE_SIZE, libc::MADV_FREE);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = page_ptr;
    }

    #[inline]
    fn madvise_reuse(&self, hp: usize) {
        let page_ptr = unsafe { self.ptr.as_ptr().add(hp * HOST_PAGE_SIZE) };
        #[cfg(target_os = "macos")]
        unsafe {
            libc::madvise(page_ptr.cast(), HOST_PAGE_SIZE, libc::MADV_FREE_REUSE);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = page_ptr;
    }

    fn discard_aligned(&self, offset: u64, bytes: u64) {
        let first_sub = (offset as usize) / SUBPAGE_SIZE;
        let end_sub = ((offset + bytes) as usize) / SUBPAGE_SIZE;
        let first_hp = first_sub / SUBPAGES_PER_HPAGE;
        let last_hp = (end_sub - 1) / SUBPAGES_PER_HPAGE;

        for hp in first_hp..=last_hp {
            let hp_sub_start = hp * SUBPAGES_PER_HPAGE;
            let lo = first_sub.saturating_sub(hp_sub_start);
            let hi = (end_sub - hp_sub_start).min(SUBPAGES_PER_HPAGE);
            let clear_mask = (((1u32 << hi) - (1u32 << lo)) as u8) & FULL_SUB_MASK;

            let _guard = self.stripes[hp & (NUM_STRIPES - 1)].lock().unwrap();
            let state = self.hpage_state[hp].load(Ordering::Relaxed);
            let old_mask = state & FULL_SUB_MASK;
            let new_mask = old_mask & !clear_mask;
            if old_mask != 0 && new_mask == 0 {
                self.live_hpages.fetch_sub(1, Ordering::Relaxed);
                self.madvise_reusable(hp);
                self.hpage_state[hp].store(HPAGE_REUSABLE, Ordering::Relaxed);
            } else if old_mask != 0 {
                self.hpage_state[hp].store(new_mask, Ordering::Relaxed);
            }
        }
    }

    fn zero_partial_subpage(&self, offset: u64, len: usize) {
        let sub_idx = (offset as usize) / SUBPAGE_SIZE;
        let hp = sub_idx / SUBPAGES_PER_HPAGE;
        let sub = sub_idx % SUBPAGES_PER_HPAGE;
        let bit = 1u8 << sub;

        let _guard = self.stripes[hp & (NUM_STRIPES - 1)].lock().unwrap();
        let state = self.hpage_state[hp].load(Ordering::Relaxed);
        if (state & bit) != 0 {
            // SAFETY: `[offset, offset + len)` lies inside `self.ptr..self.ptr + self.size`.
            unsafe {
                core::ptr::write_bytes(self.ptr.as_ptr().add(offset as usize), 0, len);
            }
            // SAFETY: `sub_idx * SUBPAGE_SIZE` is within bounds and locked by stripe.
            let sub_slice = unsafe {
                core::slice::from_raw_parts(self.ptr.as_ptr().add(sub_idx * SUBPAGE_SIZE), SUBPAGE_SIZE)
            };
            if is_all_zero(sub_slice) {
                let new_mask = (state & FULL_SUB_MASK) & !bit;
                if new_mask == 0 {
                    self.live_hpages.fetch_sub(1, Ordering::Relaxed);
                    self.madvise_reusable(hp);
                    self.hpage_state[hp].store(HPAGE_REUSABLE, Ordering::Relaxed);
                } else {
                    self.hpage_state[hp].store(new_mask, Ordering::Relaxed);
                }
            }
        }
    }
}

impl Drop for RamSwapBackend {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `size` originated from `libc::mmap`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.size as usize);
        }
    }
}

impl BlockBackend for RamSwapBackend {
    fn capacity_bytes(&self) -> u64 {
        self.size
    }

    fn logical_block_size(&self) -> u32 {
        4096
    }

    fn physical_block_size(&self) -> u32 {
        HOST_PAGE_SIZE as u32
    }

    fn discard_granularity(&self) -> u32 {
        4096
    }

    fn writeback(&self) -> bool {
        false
    }

    fn read_only(&self) -> bool {
        false
    }

    fn serial(&self) -> &str {
        &self.serial
    }

    unsafe fn readv(&self, offset: u64, slices: &mut [(*mut u8, usize)]) -> io::Result<()> {
        let total = slices
            .iter()
            .try_fold(0u64, |acc, &(_, l)| acc.checked_add(l as u64))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "ram-swap read length overflow"))?;
        if offset.checked_add(total).is_none_or(|end| end > self.size) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "ram-swap read OOB"));
        }

        let mut cur = offset as usize;
        for &mut (mut dst_ptr, mut rem) in slices.iter_mut() {
            while rem > 0 {
                let sub_off = cur & (SUBPAGE_SIZE - 1);
                let chunk = rem.min(SUBPAGE_SIZE - sub_off);
                let sub_idx = cur / SUBPAGE_SIZE;
                let hp = sub_idx / SUBPAGES_PER_HPAGE;
                let sub = sub_idx % SUBPAGES_PER_HPAGE;
                let bit = 1u8 << sub;

                let _guard = self.stripes[hp & (NUM_STRIPES - 1)].lock().unwrap();
                let live = (self.hpage_state[hp].load(Ordering::Relaxed) & bit) != 0;
                if live {
                    // SAFETY: stripe lock held; `cur + chunk <= self.size`; `dst_ptr` valid for `chunk` bytes.
                    unsafe {
                        let src_slice = core::slice::from_raw_parts(self.ptr.as_ptr().add(cur), chunk);
                        volatile_copy_to_guest(src_slice, dst_ptr);
                    }
                } else {
                    // Unwritten sub-page: zero guest memory directly without faulting host mmap!
                    // SAFETY: `dst_ptr` valid for `chunk` writable bytes.
                    unsafe {
                        volatile_zero_guest(dst_ptr, chunk);
                    }
                }
                drop(_guard);

                cur += chunk;
                dst_ptr = unsafe { dst_ptr.add(chunk) };
                rem -= chunk;
            }
        }
        Ok(())
    }

    unsafe fn writev(&self, offset: u64, slices: &[(*const u8, usize)]) -> io::Result<()> {
        let total = slices
            .iter()
            .try_fold(0u64, |acc, &(_, l)| acc.checked_add(l as u64))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "ram-swap write length overflow"))?;
        if offset.checked_add(total).is_none_or(|end| end > self.size) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "ram-swap write OOB"));
        }

        let mut tmp = [0u8; SUBPAGE_SIZE];
        let mut cur = offset as usize;
        let mut rem_total = total as usize;
        let mut slice_idx = 0usize;
        let mut slice_off = 0usize;

        while rem_total > 0 {
            let sub_off = cur & (SUBPAGE_SIZE - 1);
            let chunk = rem_total.min(SUBPAGE_SIZE - sub_off);

            // Gather `chunk` bytes across scatter/gather guest slices into `tmp`.
            let mut copied = 0usize;
            while copied < chunk {
                let (src_ptr, slen) = slices[slice_idx];
                let avail = slen - slice_off;
                if avail == 0 {
                    slice_idx += 1;
                    slice_off = 0;
                    continue;
                }
                let take = avail.min(chunk - copied);
                // SAFETY: caller guarantees `src_ptr` is readable for `slen` bytes.
                unsafe {
                    volatile_copy_from_guest(src_ptr.add(slice_off), &mut tmp[copied..copied + take]);
                }
                copied += take;
                slice_off += take;
            }

            let sub_idx = cur / SUBPAGE_SIZE;
            let hp = sub_idx / SUBPAGES_PER_HPAGE;
            let sub = sub_idx % SUBPAGES_PER_HPAGE;
            let bit = 1u8 << sub;
            let chunk_zero = is_all_zero(&tmp[..chunk]);

            let _guard = self.stripes[hp & (NUM_STRIPES - 1)].lock().unwrap();
            let mut state = self.hpage_state[hp].load(Ordering::Relaxed);
            let old_mask = state & FULL_SUB_MASK;

            if sub_off == 0 && chunk == SUBPAGE_SIZE {
                if chunk_zero {
                    let new_mask = old_mask & !bit;
                    if old_mask != 0 && new_mask == 0 {
                        self.live_hpages.fetch_sub(1, Ordering::Relaxed);
                        self.madvise_reusable(hp);
                        self.hpage_state[hp].store(HPAGE_REUSABLE, Ordering::Relaxed);
                    } else if old_mask != 0 {
                        self.hpage_state[hp].store(new_mask, Ordering::Relaxed);
                    }
                } else {
                    if (state & HPAGE_REUSABLE) != 0 {
                        self.madvise_reuse(hp);
                        state &= !HPAGE_REUSABLE;
                    }
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            tmp.as_ptr(),
                            self.ptr.as_ptr().add(cur),
                            SUBPAGE_SIZE,
                        );
                    }
                    if old_mask == 0 {
                        self.live_hpages.fetch_add(1, Ordering::Relaxed);
                    }
                    self.hpage_state[hp].store(state | bit, Ordering::Relaxed);
                }
            } else if (old_mask & bit) != 0 {
                unsafe {
                    core::ptr::copy_nonoverlapping(tmp.as_ptr(), self.ptr.as_ptr().add(cur), chunk);
                }
                if chunk_zero {
                    let sub_slice = unsafe {
                        core::slice::from_raw_parts(
                            self.ptr.as_ptr().add(sub_idx * SUBPAGE_SIZE),
                            SUBPAGE_SIZE,
                        )
                    };
                    if is_all_zero(sub_slice) {
                        let new_mask = old_mask & !bit;
                        if new_mask == 0 {
                            self.live_hpages.fetch_sub(1, Ordering::Relaxed);
                            self.madvise_reusable(hp);
                            self.hpage_state[hp].store(HPAGE_REUSABLE, Ordering::Relaxed);
                        } else {
                            self.hpage_state[hp].store(new_mask, Ordering::Relaxed);
                        }
                    }
                }
            } else if !chunk_zero {
                if (state & HPAGE_REUSABLE) != 0 {
                    self.madvise_reuse(hp);
                    state &= !HPAGE_REUSABLE;
                }
                unsafe {
                    let sub_base = self.ptr.as_ptr().add(sub_idx * SUBPAGE_SIZE);
                    core::ptr::write_bytes(sub_base, 0, SUBPAGE_SIZE);
                    core::ptr::copy_nonoverlapping(tmp.as_ptr(), self.ptr.as_ptr().add(cur), chunk);
                }
                if old_mask == 0 {
                    self.live_hpages.fetch_add(1, Ordering::Relaxed);
                }
                self.hpage_state[hp].store(state | bit, Ordering::Relaxed);
            }
            drop(_guard);

            cur += chunk;
            rem_total -= chunk;
        }
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        Ok(())
    }

    fn discard(&self, offset: u64, len: u64) -> io::Result<()> {
        if offset.checked_add(len).is_none_or(|end| end > self.size) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "ram-swap discard OOB"));
        }
        let start = offset.next_multiple_of(SUBPAGE_SIZE as u64);
        let end = (offset + len) & !((SUBPAGE_SIZE as u64) - 1);
        if start < end {
            self.discard_aligned(start, end - start);
        }
        Ok(())
    }

    fn write_zeroes(&self, offset: u64, len: u64, _unmap: bool) -> io::Result<()> {
        if offset.checked_add(len).is_none_or(|end| end > self.size) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "ram-swap write_zeroes OOB"));
        }
        let mut cur = offset;
        let end = offset + len;
        if cur < end && !(cur as usize).is_multiple_of(SUBPAGE_SIZE) {
            let sub_off = (cur as usize) & (SUBPAGE_SIZE - 1);
            let chunk = ((end - cur) as usize).min(SUBPAGE_SIZE - sub_off);
            self.zero_partial_subpage(cur, chunk);
            cur += chunk as u64;
        }
        let aligned_end = end & !((SUBPAGE_SIZE as u64) - 1);
        if cur < aligned_end {
            self.discard_aligned(cur, aligned_end - cur);
            cur = aligned_end;
        }
        if cur < end {
            self.zero_partial_subpage(cur, (end - cur) as usize);
        }
        Ok(())
    }
}

#[inline]
fn is_all_zero(buf: &[u8]) -> bool {
    let (prefix, words, suffix) = unsafe { buf.align_to::<u64>() };
    prefix.iter().all(|&b| b == 0) && words.iter().all(|&w| w == 0) && suffix.iter().all(|&b| b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_swap_subpage_rw_and_16k_host_page_reclaim() {
        let swap = RamSwapBackend::new(64 * 1024).unwrap(); // 4 × 16 KiB host pages
        assert_eq!(swap.serial(), "guesthouse-swap");
        assert_eq!(swap.logical_block_size(), 4096);
        assert_eq!(swap.physical_block_size(), 16384);
        assert_eq!(swap.discard_granularity(), 4096);
        assert_eq!(swap.live_host_pages(), 0);

        // Reading unwritten sub-pages returns zeroes without allocating a host page.
        let mut buf = vec![0xaa; 4096];
        let mut rd = [(buf.as_mut_ptr(), buf.len())];
        unsafe { swap.readv(0, &mut rd) }.unwrap();
        assert!(buf.iter().all(|&b| b == 0));
        assert_eq!(swap.live_host_pages(), 0);

        // Write two 4 KiB sub-pages inside host page 0 (offsets 0 and 8192).
        let p0 = vec![0x11u8; 4096];
        let p2 = vec![0x22u8; 4096];
        unsafe {
            swap.writev(0, &[(p0.as_ptr(), p0.len())]).unwrap();
            swap.writev(8192, &[(p2.as_ptr(), p2.len())]).unwrap();
        }
        assert_eq!(swap.live_host_pages(), 1);
        assert_eq!(swap.allocated_bytes(), 16384);

        // Discard sub-page 0: host page 0 must remain live because sub-page 2 is still live!
        swap.discard(0, 4096).unwrap();
        assert_eq!(swap.live_host_pages(), 1);

        // Sub-page 0 reads as 0; sub-page 2 retains 0x22.
        let mut r0 = vec![0xffu8; 4096];
        let mut r2 = vec![0x00u8; 4096];
        unsafe {
            swap.readv(0, &mut [(r0.as_mut_ptr(), r0.len())]).unwrap();
            swap.readv(8192, &mut [(r2.as_mut_ptr(), r2.len())]).unwrap();
        }
        assert!(r0.iter().all(|&b| b == 0));
        assert!(r2.iter().all(|&b| b == 0x22));

        // Discard sub-page 2: live mask drops to 0 -> whole 16 KiB host page reclaimed!
        swap.discard(8192, 4096).unwrap();
        assert_eq!(swap.live_host_pages(), 0);
        assert_eq!(swap.allocated_bytes(), 0);

        // Writing back to the reclaimed host page triggers MADV_FREE_REUSE cleanly.
        let p1 = vec![0x33u8; 4096];
        unsafe { swap.writev(4096, &[(p1.as_ptr(), p1.len())]).unwrap() };
        assert_eq!(swap.live_host_pages(), 1);
        let mut r1 = vec![0u8; 4096];
        unsafe { swap.readv(4096, &mut [(r1.as_mut_ptr(), r1.len())]).unwrap() };
        assert_eq!(r1, p1);

        // Writing all zeroes to sub-page 1 also reclaims host page 0.
        let z = vec![0u8; 4096];
        unsafe { swap.writev(4096, &[(z.as_ptr(), z.len())]).unwrap() };
        assert_eq!(swap.live_host_pages(), 0);
    }

    #[test]
    fn ram_swap_rejects_overflowing_slice_sums() {
        let swap = RamSwapBackend::new(64 * 1024).unwrap();
        let mut dummy = [0u8; 8];
        let mut rd = [(dummy.as_mut_ptr(), usize::MAX), (dummy.as_mut_ptr(), 16)];
        let err = unsafe { swap.readv(0, &mut rd) }.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let wr = [(dummy.as_ptr(), usize::MAX), (dummy.as_ptr(), 16)];
        let err = unsafe { swap.writev(0, &wr) }.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
