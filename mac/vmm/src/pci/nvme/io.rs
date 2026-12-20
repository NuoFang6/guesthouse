// SPDX-License-Identifier: GPL-2.0-or-later
//! NVMe PRP1/PRP2/chained-PRP-list walker, per-I/O-SQ worker thread, and NVM I/O command execution.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::queues::{CompletionQueue, CqePayload, IrqCoordinator, PostCqeOutcome, SqWake};
use super::regs::*;
use crate::mem::GuestMemory;
use crate::virtio::blk::BlockBackend;

// ---------------------------------------------------------------------------
// PRP1 / PRP2 / Chained PRP List Walker (Zero-Copy Coalesced Host Slices)
// ---------------------------------------------------------------------------

/// Push `[gpa, gpa + len)` onto `slices`, coalescing adjacent contiguous guest RAM runs.
fn push_coalesced_slice(
    mem: &GuestMemory,
    slices: &mut Vec<(*mut u8, usize)>,
    gpa: u64,
    len: usize,
) -> Result<(), u16> {
    if len == 0 {
        return Ok(());
    }
    let Some((ptr, resolved_len)) = mem.resolve_slices(gpa, len) else {
        return Err(NVME_DATA_TRAS_ERROR | NVME_DNR);
    };
    if let Some((last_ptr, last_len)) = slices.last_mut() {
        // SAFETY: `last_ptr` and `ptr` both lie within the single contiguous `GuestMemory` mmap,
        // and `last_ptr + last_len` was bounds-checked against `mem.size()`.
        let last_end = unsafe { (*last_ptr).add(*last_len) };
        if last_end == ptr {
            *last_len += resolved_len;
            return Ok(());
        }
    }
    slices.push((ptr, resolved_len));
    Ok(())
}

/// Reusable per-I/O-worker PRP scratch buffers eliminating per-command heap allocations.
pub(super) struct IoScratch {
    slices: Vec<(*mut u8, usize)>,
    const_slices: Vec<(*const u8, usize)>,
    raw_list: Vec<u8>,
}

impl IoScratch {
    pub(super) fn new() -> Self {
        Self {
            slices: Vec::with_capacity(64),
            const_slices: Vec::with_capacity(64),
            raw_list: Vec::with_capacity(4096),
        }
    }
}

/// Walk NVMe PRP1 / PRP2 / chained PRP lists for `total_len` bytes using controller `page_size`,
/// populating `slices` with validated, coalesced zero-copy host RAM slices while reusing `raw_list`.
fn walk_prp_into(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    total_len: usize,
    slices: &mut Vec<(*mut u8, usize)>,
    raw_list: &mut Vec<u8>,
) -> Result<(), u16> {
    slices.clear();
    if total_len == 0 {
        return Ok(());
    }
    if total_len > NVME_MAX_TRANSFER_BYTES {
        return Err(NVME_INVALID_FIELD | NVME_DNR);
    }

    let page_mask = page_size - 1;
    let first_off = prp1 & page_mask;
    let first_len = ((page_size - first_off) as usize).min(total_len);

    push_coalesced_slice(mem, slices, prp1, first_len)?;
    let mut remaining = total_len - first_len;
    if remaining == 0 {
        return Ok(());
    }

    if remaining <= page_size as usize {
        if (prp2 & page_mask) != 0 {
            return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
        }
        push_coalesced_slice(mem, slices, prp2, remaining)?;
        return Ok(());
    }

    // `prp2` points to a PRP list in guest RAM (may start at an 8-byte aligned offset in a page).
    if (prp2 & 0x7) != 0 {
        return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
    }

    let mut list_gpa = prp2;
    let max_chain_pages = (NVME_MAX_TRANSFER_BYTES as u64 / page_size) + 4;
    let mut chain_pages = 0u64;

    while remaining > 0 {
        chain_pages += 1;
        if chain_pages > max_chain_pages {
            return Err(NVME_DATA_TRAS_ERROR | NVME_DNR);
        }

        let off_in_page = list_gpa & page_mask;
        let avail_entries = ((page_size - off_in_page) / 8) as usize;
        if avail_entries == 0 {
            return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
        }

        let pages_needed = (remaining as u64).div_ceil(page_size) as usize;
        let to_read = avail_entries.min(pages_needed);
        let read_bytes = to_read * 8;
        raw_list.resize(read_bytes, 0);
        if mem.read_bytes(list_gpa, raw_list).is_none() {
            return Err(NVME_DATA_TRAS_ERROR | NVME_DNR);
        }

        let mut chained = false;
        for i in 0..to_read {
            let entry = u64::from_le_bytes(raw_list[i * 8..(i + 1) * 8].try_into().unwrap());
            // The final 8-byte slot of a PRP list page chains to the next PRP list page whenever
            // more than one page of data remains.
            if i == avail_entries - 1 && remaining > page_size as usize {
                if (entry & page_mask) != 0 {
                    return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
                }
                list_gpa = entry;
                chained = true;
                break;
            }
            if (entry & page_mask) != 0 {
                return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
            }
            let chunk = remaining.min(page_size as usize);
            push_coalesced_slice(mem, slices, entry, chunk)?;
            remaining -= chunk;
            if remaining == 0 {
                break;
            }
        }

        if remaining > 0 && !chained {
            return Err(NVME_DATA_TRAS_ERROR | NVME_DNR);
        }
    }

    Ok(())
}

/// Walk NVMe PRP1 / PRP2 / chained PRP lists for `total_len` bytes using controller `page_size`,
/// returning validated, coalesced zero-copy host RAM slices.
fn walk_prp(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    total_len: usize,
) -> Result<Vec<(*mut u8, usize)>, u16> {
    let est_pages = (total_len / page_size as usize).saturating_add(2);
    let mut slices = Vec::with_capacity(est_pages.min(64));
    let mut raw_list = Vec::new();
    walk_prp_into(mem, page_size, prp1, prp2, total_len, &mut slices, &mut raw_list)?;
    Ok(slices)
}

/// Copy host bytes into concurrently guest-accessible RAM using aligned volatile writes.
///
/// # Safety
/// `dst` must be valid for `src.len()` writable bytes inside `GuestMemory`.
unsafe fn volatile_copy_to_guest(src: &[u8], dst: *mut u8) {
    let mut i = 0usize;
    let len = src.len();
    while i < len && !dst.wrapping_add(i).addr().is_multiple_of(8) {
        // SAFETY: `i < len`, `dst + i` is within bounds.
        unsafe { core::ptr::write_volatile(dst.add(i), src[i]) };
        i += 1;
    }
    while i + 8 <= len {
        let word = u64::from_ne_bytes(src[i..i + 8].try_into().unwrap());
        // SAFETY: `dst + i` is 8-byte aligned and `i + 8 <= len`.
        unsafe { core::ptr::write_volatile(dst.add(i).cast::<u64>(), word) };
        i += 8;
    }
    while i < len {
        // SAFETY: `i < len`, `dst + i` is within bounds.
        unsafe { core::ptr::write_volatile(dst.add(i), src[i]) };
        i += 1;
    }
}

/// Zero concurrently guest-accessible RAM using aligned volatile writes.
///
/// # Safety
/// `dst` must be valid for `len` writable bytes inside `GuestMemory`.
unsafe fn volatile_zero_guest(dst: *mut u8, len: usize) {
    let mut i = 0usize;
    while i < len && !dst.wrapping_add(i).addr().is_multiple_of(8) {
        // SAFETY: `i < len`, `dst + i` is within bounds.
        unsafe { core::ptr::write_volatile(dst.add(i), 0) };
        i += 1;
    }
    while i + 8 <= len {
        // SAFETY: `dst + i` is 8-byte aligned and `i + 8 <= len`.
        unsafe { core::ptr::write_volatile(dst.add(i).cast::<u64>(), 0u64) };
        i += 8;
    }
    while i < len {
        // SAFETY: `i < len`, `dst + i` is within bounds.
        unsafe { core::ptr::write_volatile(dst.add(i), 0) };
        i += 1;
    }
}

/// Copy concurrently guest-accessible RAM into a private host buffer using aligned volatile reads.
///
/// # Safety
/// `src` must be valid for `dst.len()` readable bytes inside `GuestMemory`.
unsafe fn volatile_copy_from_guest(src: *const u8, dst: &mut [u8]) {
    let mut i = 0usize;
    let len = dst.len();
    while i < len && !src.wrapping_add(i).addr().is_multiple_of(8) {
        // SAFETY: `i < len`, `src + i` is within bounds.
        dst[i] = unsafe { core::ptr::read_volatile(src.add(i)) };
        i += 1;
    }
    while i + 8 <= len {
        // SAFETY: `src + i` is 8-byte aligned and `i + 8 <= len`.
        let word = unsafe { core::ptr::read_volatile(src.add(i).cast::<u64>()) };
        dst[i..i + 8].copy_from_slice(&word.to_ne_bytes());
        i += 8;
    }
    while i < len {
        // SAFETY: `i < len`, `src + i` is within bounds.
        dst[i] = unsafe { core::ptr::read_volatile(src.add(i)) };
        i += 1;
    }
}

pub(super) fn prp_copy_to_guest(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    src: &[u8],
) -> Result<(), u16> {
    let slices = walk_prp(mem, page_size, prp1, prp2, src.len())?;
    let mut off = 0usize;
    for (dst, len) in slices {
        // SAFETY: `walk_prp` validated every `(dst, len)` slice against `GuestMemory`, and `src`
        // is host stack/heap memory of total length `sum(len)`.
        unsafe {
            volatile_copy_to_guest(&src[off..off + len], dst);
        }
        off += len;
    }
    Ok(())
}

/// Copy `src` starting at log-page byte offset `lpo` into guest PRP buffers covering `total_len`
/// bytes, zero-filling all bytes beyond `src` without allocating a `total_len` host staging Vec.
pub(super) fn prp_copy_sparse_to_guest(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    total_len: usize,
    src: &[u8],
    lpo: u64,
) -> Result<(), u16> {
    let slices = walk_prp(mem, page_size, prp1, prp2, total_len)?;
    let mut pos = 0usize;
    for (dst, len) in slices {
        let mut written = 0usize;
        if let Some(src_off) = usize::try_from(lpo).ok().and_then(|base| base.checked_add(pos))
            && src_off < src.len()
        {
            let copy_len = (src.len() - src_off).min(len);
            // SAFETY: `walk_prp` validated `(dst, len)` against `GuestMemory`.
            unsafe {
                volatile_copy_to_guest(&src[src_off..src_off + copy_len], dst);
            }
            written = copy_len;
        }
        if written < len {
            // SAFETY: `walk_prp` validated `(dst, len)` against `GuestMemory` and `written < len`.
            unsafe {
                volatile_zero_guest(dst.add(written), len - written);
            }
        }
        pos += len;
    }
    Ok(())
}

fn prp_copy_from_guest(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    dst: &mut [u8],
) -> Result<(), u16> {
    let slices = walk_prp(mem, page_size, prp1, prp2, dst.len())?;
    let mut off = 0usize;
    for (src, len) in slices {
        // SAFETY: `walk_prp` validated every `(src, len)` slice against `GuestMemory`, and `dst`
        // is host memory of total length `sum(len)`.
        unsafe {
            volatile_copy_from_guest(src.cast_const(), &mut dst[off..off + len]);
        }
        off += len;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-I/O-SQ Dedicated Worker Thread & NVM I/O Command Execution
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) fn io_sq_worker(
    sqid: u16,
    base_gpa: u64,
    size: u16,
    page_size: u64,
    wake: Arc<SqWake>,
    cq: Arc<CompletionQueue>,
    backend: Arc<dyn BlockBackend>,
    mem: Arc<GuestMemory>,
    irq: Arc<IrqCoordinator>,
    rd_bytes: Arc<AtomicU64>,
    wr_bytes: Arc<AtomicU64>,
) {
    let mut head = 0u16;
    let mut scratch = IoScratch::new();

    while let Some(mut tail) = wake.wait_for_work(head) {
        let mut posted_any = false;
        let mut batch = 0u32;

        while head != tail {
            if wake.is_stopped() {
                break;
            }
            let Some(cmd) = read_nvme_cmd(&mem, base_gpa, head) else {
                break;
            };
            head = (head + 1) % size;

            let (dw0, status) =
                execute_io_cmd(&cmd, page_size, backend.as_ref(), &mem, &rd_bytes, &wr_bytes, &mut scratch);

            let nearly_full = match cq.post_cqe_io_no_irq(
                &mem,
                CqePayload { sq_head: head, sq_id: sqid, cid: cmd.cid, dw0, status },
                &irq,
                &wake.stop,
            ) {
                PostCqeOutcome::Closed => break,
                PostCqeOutcome::Posted { nearly_full } => nearly_full,
            };
            posted_any = true;
            batch += 1;

            tail = wake.tail.load(Ordering::Acquire);
            if batch >= 32 || nearly_full {
                cq.notify_irq(&irq);
                posted_any = false;
                batch = 0;
            }
        }

        if posted_any {
            cq.notify_irq(&irq);
        }
    }
}

pub(super) fn execute_io_cmd(
    cmd: &NvmeCmd,
    page_size: u64,
    backend: &dyn BlockBackend,
    mem: &GuestMemory,
    rd_bytes: &AtomicU64,
    wr_bytes: &AtomicU64,
    scratch: &mut IoScratch,
) -> (u32, u16) {
    match cmd.opcode {
        IO_FLUSH => {
            if cmd.nsid != NVME_NSID_PRIMARY && cmd.nsid != NVME_NSID_BROADCAST {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            match backend.flush() {
                Ok(()) => (0, NVME_SUCCESS),
                Err(_) => (0, NVME_WRITE_FAULT | NVME_DNR),
            }
        }
        IO_READ => {
            if cmd.nsid != NVME_NSID_PRIMARY {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            let (offset, byte_len) = match decode_lba_range(cmd, backend.capacity_bytes()) {
                Ok(v) => v,
                Err(st) => return (0, st),
            };
            if let Err(st) = walk_prp_into(
                mem,
                page_size,
                cmd.prp1,
                cmd.prp2,
                byte_len,
                &mut scratch.slices,
                &mut scratch.raw_list,
            ) {
                return (0, st);
            }
            // SAFETY: every `(ptr, len)` slice was bounds-checked against `GuestMemory`.
            match unsafe { backend.readv(offset, &mut scratch.slices) } {
                Ok(()) => {
                    rd_bytes.fetch_add(byte_len as u64, Ordering::Relaxed);
                    (0, NVME_SUCCESS)
                }
                Err(_) => (0, NVME_UNRECOVERED_READ | NVME_DNR),
            }
        }
        IO_WRITE => {
            if cmd.nsid != NVME_NSID_PRIMARY {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            if backend.read_only() {
                return (0, NVME_WRITE_TO_RO | NVME_DNR);
            }
            let (offset, byte_len) = match decode_lba_range(cmd, backend.capacity_bytes()) {
                Ok(v) => v,
                Err(st) => return (0, st),
            };
            if let Err(st) = walk_prp_into(
                mem,
                page_size,
                cmd.prp1,
                cmd.prp2,
                byte_len,
                &mut scratch.slices,
                &mut scratch.raw_list,
            ) {
                return (0, st);
            }
            scratch.const_slices.clear();
            scratch.const_slices.extend(scratch.slices.iter().map(|&(p, l)| (p.cast_const(), l)));
            // SAFETY: every `(ptr, len)` slice was bounds-checked against `GuestMemory`.
            match unsafe { backend.writev(offset, &scratch.const_slices) } {
                Ok(()) => {
                    let fua = (cmd.dw12 & (1 << 30)) != 0;
                    if fua && backend.flush().is_err() {
                        return (0, NVME_WRITE_FAULT | NVME_DNR);
                    }
                    wr_bytes.fetch_add(byte_len as u64, Ordering::Relaxed);
                    (0, NVME_SUCCESS)
                }
                Err(_) => (0, NVME_WRITE_FAULT | NVME_DNR),
            }
        }
        IO_WRITE_ZEROES => {
            if cmd.nsid != NVME_NSID_PRIMARY {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            if backend.read_only() {
                return (0, NVME_WRITE_TO_RO | NVME_DNR);
            }
            let (offset, byte_len) = match decode_lba_range(cmd, backend.capacity_bytes()) {
                Ok(v) => v,
                Err(st) => return (0, st),
            };
            let deac = (cmd.dw12 & (1 << 25)) != 0;
            let fua = (cmd.dw12 & (1 << 30)) != 0;
            match backend.write_zeroes(offset, byte_len as u64, deac) {
                Ok(()) => {
                    if fua && backend.flush().is_err() {
                        return (0, NVME_WRITE_FAULT | NVME_DNR);
                    }
                    (0, NVME_SUCCESS)
                }
                Err(_) => (0, NVME_WRITE_FAULT | NVME_DNR),
            }
        }
        IO_DATASET_MANAGEMENT => {
            if cmd.nsid != NVME_NSID_PRIMARY {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            let nr = ((cmd.dw10 & 0xff) as usize) + 1;
            let deallocate = (cmd.dw11 & (1 << 2)) != 0;
            if !deallocate {
                return (0, NVME_SUCCESS);
            }
            if backend.read_only() {
                return (0, NVME_WRITE_TO_RO | NVME_DNR);
            }
            let mut buf = [0u8; 256 * 16];
            let slice = &mut buf[..nr * 16];
            if let Err(st) = prp_copy_from_guest(mem, page_size, cmd.prp1, cmd.prp2, slice) {
                return (0, st);
            }
            let total_sectors = backend.capacity_bytes() / NVME_SECTOR_SIZE;
            for chunk in slice.as_chunks::<16>().0 {
                let _cattr = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
                let nlb = u64::from(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
                let slba = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
                if nlb == 0 {
                    continue;
                }
                if slba.checked_add(nlb).is_none_or(|end| end > total_sectors) {
                    continue;
                }
                let Some(offset) = slba.checked_mul(NVME_SECTOR_SIZE) else {
                    continue;
                };
                let Some(len) = nlb.checked_mul(NVME_SECTOR_SIZE) else {
                    continue;
                };
                if backend.discard(offset, len).is_err() {
                    return (0, NVME_WRITE_FAULT | NVME_DNR);
                }
            }
            (0, NVME_SUCCESS)
        }
        _ => (0, NVME_INVALID_OPCODE | NVME_DNR),
    }
}

fn decode_lba_range(cmd: &NvmeCmd, capacity_bytes: u64) -> Result<(u64, usize), u16> {
    let total_sectors = capacity_bytes / NVME_SECTOR_SIZE;
    let slba = (u64::from(cmd.dw11) << 32) | u64::from(cmd.dw10);
    let nlb = u64::from(cmd.dw12 & 0xffff) + 1;
    if slba.checked_add(nlb).is_none_or(|end| end > total_sectors) {
        return Err(NVME_LBA_RANGE | NVME_DNR);
    }
    let offset = slba.checked_mul(NVME_SECTOR_SIZE).ok_or(NVME_LBA_RANGE | NVME_DNR)?;
    let byte_len_u64 = nlb.checked_mul(NVME_SECTOR_SIZE).ok_or(NVME_LBA_RANGE | NVME_DNR)?;
    let byte_len = usize::try_from(byte_len_u64).map_err(|_| NVME_INVALID_FIELD | NVME_DNR)?;
    Ok((offset, byte_len))
}
