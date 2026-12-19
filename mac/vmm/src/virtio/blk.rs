// SPDX-License-Identifier: GPL-2.0-or-later
//! High-performance multi-queue Modern VirtIO 1.0 Block device (`virtio-blk-pci`, `1af4:1042`)
//! with dedicated per-queue worker threads (0 idle wakeups/s), zero-copy `preadv`/`pwritev`
//! directly on `GuestMemory`, Darwin `F_BARRIERFSYNC`/`F_FULLFSYNC` flush modes, and
//! `F_PUNCHHOLE` APFS discard/write-zeroes.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crate::mem::GuestMemory;
use crate::virtio::VIRTIO_COMMON_FEATURES;
use crate::virtio::pci::{VirtioActivateContext, VirtioDevice, VirtioInterrupt};
use crate::virtio::queue::{DescriptorChain, Virtqueue};

const VIRTIO_ID_BLOCK: u16 = 2;
const PCI_CLASS_STORAGE_SCSI: u32 = 0x01_00_00;

// VirtIO-Blk feature bits (VirtIO 1.0 spec 5.2.3).
const VIRTIO_BLK_F_SIZE_MAX: u64 = 1 << 1;
const VIRTIO_BLK_F_SEG_MAX: u64 = 1 << 2;
const VIRTIO_BLK_F_RO: u64 = 1 << 5;
const VIRTIO_BLK_F_BLK_SIZE: u64 = 1 << 6;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const VIRTIO_BLK_F_TOPOLOGY: u64 = 1 << 10;
const VIRTIO_BLK_F_CONFIG_WCE: u64 = 1 << 11;
const VIRTIO_BLK_F_MQ: u64 = 1 << 12;
const VIRTIO_BLK_F_DISCARD: u64 = 1 << 13;
const VIRTIO_BLK_F_WRITE_ZEROES: u64 = 1 << 14;

// VirtIO-Blk request types.
const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const VIRTIO_BLK_T_GET_ID: u32 = 8;
const VIRTIO_BLK_T_DISCARD: u32 = 11;
const VIRTIO_BLK_T_WRITE_ZEROES: u32 = 13;

// VirtIO-Blk status codes.
const VIRTIO_BLK_S_OK: u8 = 0;
const VIRTIO_BLK_S_IOERR: u8 = 1;
const VIRTIO_BLK_S_UNSUPP: u8 = 2;

const SECTOR_SIZE: u64 = 512;
const APFS_BLOCK_SIZE: u64 = 4096;
const MAX_SEGMENTS: u32 = 128;
const MAX_SIZE_PER_SEG: u32 = 1 << 20; // 1 MiB
const MAX_DISCARD_SECTORS: u32 = (64 * 1024 * 1024) / 512; // 64 MiB
const MAX_DISCARD_SEG: u32 = 16;
const DEFAULT_QUEUE_SIZE: u16 = 256;

/// Darwin host disk flush mode for `VIRTIO_BLK_T_FLUSH`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum BlockFlushMode {
    /// Fast APFS barrier (`fcntl(fd, F_BARRIERFSYNC)`).
    #[default]
    Barrier,
    /// Full drive cache flush (`fcntl(fd, F_FULLFSYNC)`, QEMU patch 0022).
    Full,
    /// No-op flush (benchmark/ephemeral mode).
    None,
}

impl BlockFlushMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "barrier" | "fsync" => Ok(Self::Barrier),
            "full" => Ok(Self::Full),
            "none" | "off" => Ok(Self::None),
            other => Err(format!("invalid --disk-flush '{other}' (expected barrier, full, or none)")),
        }
    }
}

/// Pluggable block storage backend shared by raw disk files (`FileBlockBackend`) and
/// anonymous RAM swap (`RamSwapBackend`).
pub trait BlockBackend: Send + Sync {
    fn capacity_bytes(&self) -> u64;
    fn logical_block_size(&self) -> u32;
    fn physical_block_size(&self) -> u32;
    fn discard_granularity(&self) -> u32;
    fn writeback(&self) -> bool;
    fn read_only(&self) -> bool;
    fn serial(&self) -> &str;

    /// Zero-copy vectored read starting at byte `offset` directly into guest RAM pointers.
    ///
    /// # Safety
    /// Each `(ptr, len)` slice must point to valid writable memory for `len` bytes.
    unsafe fn readv(&self, offset: u64, slices: &mut [(*mut u8, usize)]) -> io::Result<()>;

    /// Zero-copy vectored write starting at byte `offset` directly from guest RAM pointers.
    ///
    /// # Safety
    /// Each `(ptr, len)` slice must point to valid readable memory for `len` bytes.
    unsafe fn writev(&self, offset: u64, slices: &[(*const u8, usize)]) -> io::Result<()>;

    fn flush(&self) -> io::Result<()>;
    fn discard(&self, offset: u64, len: u64) -> io::Result<()>;
    fn write_zeroes(&self, offset: u64, len: u64, unmap: bool) -> io::Result<()>;
}

/// Raw disk image backend using zero-copy `preadv`/`pwritev`, optional `F_NOCACHE`,
/// linearizable dirty-generation coalescing for `F_BARRIERFSYNC`/`F_FULLFSYNC`, and
/// `F_PUNCHHOLE`.
pub struct FileBlockBackend {
    file: File,
    capacity: u64,
    serial: String,
    flush_mode: BlockFlushMode,
    read_only: bool,
    /// Monotonically incremented (`Release`) after each host write/discard/write_zeroes.
    dirty_gen: AtomicU64,
    /// Lock-free mirror of the highest generation durably flushed to host storage.
    flushed_gen_fast: AtomicU64,
    /// Serializes host `fcntl` flush barriers and protects the authoritative flushed generation.
    flush_lock: Mutex<u64>,
    #[cfg(test)]
    sync_calls: AtomicU64,
}

const STACK_IOV_CAP: usize = 64;

impl FileBlockBackend {
    /// Open a raw disk image file at `path`.
    pub fn open(
        path: &Path,
        serial: String,
        flush_mode: BlockFlushMode,
        nocache: bool,
        read_only: bool,
    ) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(!read_only).open(path)?;
        let capacity = file.metadata()?.len();
        if capacity == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("disk image {} is empty", path.display()),
            ));
        }

        #[cfg(target_os = "macos")]
        if nocache {
            // SAFETY: valid file descriptor; F_NOCACHE takes an integer flag (1 = enabled).
            // Best-effort: some virtual filesystems reject F_NOCACHE, so ignore non-fatal errors.
            let _ = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1 as libc::c_int) };
        }
        #[cfg(not(target_os = "macos"))]
        let _ = nocache;

        Ok(Self {
            file,
            capacity,
            serial,
            flush_mode,
            read_only,
            dirty_gen: AtomicU64::new(0),
            flushed_gen_fast: AtomicU64::new(0),
            flush_lock: Mutex::new(0),
            #[cfg(test)]
            sync_calls: AtomicU64::new(0),
        })
    }

    #[inline]
    fn mark_dirty(&self) {
        self.dirty_gen.fetch_add(1, Ordering::Release);
    }

    fn sync_file(&self) -> io::Result<()> {
        #[cfg(test)]
        self.sync_calls.fetch_add(1, Ordering::Relaxed);

        match self.flush_mode {
            BlockFlushMode::None => Ok(()),
            BlockFlushMode::Barrier => {
                #[cfg(target_os = "macos")]
                {
                    loop {
                        // SAFETY: valid open file descriptor.
                        let r = unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_BARRIERFSYNC) };
                        if r == 0 {
                            return Ok(());
                        }
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        // Fallback to sync_data if a non-APFS volume rejects F_BARRIERFSYNC.
                        if matches!(err.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
                            return self.file.sync_data();
                        }
                        return Err(err);
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    self.file.sync_data()
                }
            }
            BlockFlushMode::Full => {
                #[cfg(target_os = "macos")]
                {
                    loop {
                        // SAFETY: valid open file descriptor.
                        let r = unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_FULLFSYNC) };
                        if r == 0 {
                            return Ok(());
                        }
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(err);
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    self.file.sync_all()
                }
            }
        }
    }

    /// Linearizable dirty-generation flush coalescing: skips clean flushes without a syscall,
    /// coalesces concurrent multi-queue flushes into one host sync, and never drops writes that
    /// complete after `do_sync` begins.
    fn flush_with_sync<F: FnOnce() -> io::Result<()>>(&self, do_sync: F) -> io::Result<()> {
        if self.read_only || self.flush_mode == BlockFlushMode::None {
            return Ok(());
        }
        let target = self.dirty_gen.load(Ordering::Acquire);
        if self.flushed_gen_fast.load(Ordering::Acquire) >= target {
            return Ok(());
        }
        let mut flushed = self.flush_lock.lock().unwrap();
        if *flushed >= target {
            return Ok(());
        }
        // Snapshot `dirty_gen` BEFORE invoking the OS barrier/sync so any write finishing after
        // this snapshot advances `dirty_gen` past `snap` and triggers a subsequent flush.
        let snap = self.dirty_gen.load(Ordering::Acquire);
        do_sync()?;
        *flushed = snap;
        self.flushed_gen_fast.store(snap, Ordering::Release);
        Ok(())
    }

    fn punch_hole(&self, offset: u64, len: u64) -> io::Result<bool> {
        let start = offset.next_multiple_of(APFS_BLOCK_SIZE);
        let end = (offset.saturating_add(len)) & !(APFS_BLOCK_SIZE - 1);
        if end <= start {
            return Ok(false);
        }
        #[cfg(target_os = "macos")]
        {
            let mut arg = libc::fpunchhole_t {
                fp_flags: 0,
                reserved: 0,
                fp_offset: start as libc::off_t,
                fp_length: (end - start) as libc::off_t,
            };
            let ret = loop {
                // SAFETY: `arg` is a valid initialized `fpunchhole_t` matching Darwin `F_PUNCHHOLE`.
                let r = unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_PUNCHHOLE, &mut arg) };
                if r == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break r;
            };
            if ret == 0 {
                Ok(true)
            } else {
                let err = io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL | libc::EOPNOTSUPP)) {
                    Ok(false)
                } else {
                    Err(err)
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (start, end);
            Ok(false)
        }
    }

    fn pwrite_zeroes(&self, mut offset: u64, mut len: u64) -> io::Result<()> {
        static ZERO_BUF: [u8; 65536] = [0u8; 65536];
        let fd = self.file.as_raw_fd();
        while len > 0 {
            let chunk = (len as usize).min(ZERO_BUF.len());
            // SAFETY: `ZERO_BUF` is a valid static readable buffer of length `chunk`.
            let n = unsafe {
                libc::pwrite(fd, ZERO_BUF.as_ptr().cast(), chunk, offset as libc::off_t)
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "short zero pwrite"));
            }
            offset += n as u64;
            len -= n as u64;
        }
        Ok(())
    }
}

impl BlockBackend for FileBlockBackend {
    fn capacity_bytes(&self) -> u64 {
        self.capacity
    }

    fn logical_block_size(&self) -> u32 {
        512
    }

    fn physical_block_size(&self) -> u32 {
        4096
    }

    fn discard_granularity(&self) -> u32 {
        4096
    }

    fn writeback(&self) -> bool {
        self.flush_mode != BlockFlushMode::None
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn serial(&self) -> &str {
        &self.serial
    }

    unsafe fn readv(&self, offset: u64, slices: &mut [(*mut u8, usize)]) -> io::Result<()> {
        let total: u64 = slices.iter().map(|&(_, l)| l as u64).sum();
        if offset.checked_add(total).is_none_or(|end| end > self.capacity) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "read beyond disk capacity"));
        }
        if total == 0 {
            return Ok(());
        }
        let fd = self.file.as_raw_fd();

        // Single-slice fast path (most contiguous NVMe/VirtIO I/Os): direct `pread`, zero alloc.
        if slices.len() == 1 {
            let (ptr, len) = slices[0];
            // SAFETY: caller guarantees `[ptr, ptr + len)` is valid writable guest RAM.
            return unsafe { pread_exact_at(fd, offset, ptr, len) };
        }

        let non_empty = slices.iter().filter(|&&(_, l)| l > 0).count();
        if non_empty <= STACK_IOV_CAP {
            let mut stack_iovs = [libc::iovec { iov_base: core::ptr::null_mut(), iov_len: 0 }; STACK_IOV_CAP];
            let mut n = 0usize;
            for &(ptr, len) in slices.iter() {
                if len > 0 {
                    stack_iovs[n] = libc::iovec { iov_base: ptr.cast(), iov_len: len };
                    n += 1;
                }
            }
            // SAFETY: every populated iovec points to valid writable guest RAM.
            return unsafe { preadv_all(fd, offset, &mut stack_iovs[..n]) };
        }

        let mut iovs: Vec<libc::iovec> = slices
            .iter()
            .filter(|&&(_, l)| l > 0)
            .map(|&(ptr, len)| libc::iovec { iov_base: ptr.cast(), iov_len: len })
            .collect();
        // SAFETY: every iovec points to valid writable guest RAM.
        unsafe { preadv_all(fd, offset, &mut iovs) }
    }

    unsafe fn writev(&self, offset: u64, slices: &[(*const u8, usize)]) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "disk is read-only"));
        }
        let total: u64 = slices.iter().map(|&(_, l)| l as u64).sum();
        if offset.checked_add(total).is_none_or(|end| end > self.capacity) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "write beyond disk capacity"));
        }
        if total == 0 {
            return Ok(());
        }
        let fd = self.file.as_raw_fd();

        let res = if slices.len() == 1 {
            let (ptr, len) = slices[0];
            // SAFETY: caller guarantees `[ptr, ptr + len)` is valid readable guest RAM.
            unsafe { pwrite_exact_at(fd, offset, ptr, len) }
        } else {
            let non_empty = slices.iter().filter(|&&(_, l)| l > 0).count();
            if non_empty <= STACK_IOV_CAP {
                let mut stack_iovs =
                    [libc::iovec { iov_base: core::ptr::null_mut(), iov_len: 0 }; STACK_IOV_CAP];
                let mut n = 0usize;
                for &(ptr, len) in slices.iter() {
                    if len > 0 {
                        stack_iovs[n] =
                            libc::iovec { iov_base: ptr.cast_mut().cast(), iov_len: len };
                        n += 1;
                    }
                }
                // SAFETY: every populated iovec points to valid readable guest RAM.
                unsafe { pwritev_all(fd, offset, &mut stack_iovs[..n]) }
            } else {
                let mut iovs: Vec<libc::iovec> = slices
                    .iter()
                    .filter(|&&(_, l)| l > 0)
                    .map(|&(ptr, len)| libc::iovec {
                        iov_base: ptr.cast_mut().cast(),
                        iov_len: len,
                    })
                    .collect();
                // SAFETY: every iovec points to valid readable guest RAM.
                unsafe { pwritev_all(fd, offset, &mut iovs) }
            }
        };
        // Mark dirty even on partial write error so a later flush never skips written data.
        self.mark_dirty();
        res
    }

    fn flush(&self) -> io::Result<()> {
        self.flush_with_sync(|| self.sync_file())
    }

    fn discard(&self, offset: u64, len: u64) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "disk is read-only"));
        }
        if offset.checked_add(len).is_none_or(|end| end > self.capacity) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "discard beyond disk capacity"));
        }
        if self.punch_hole(offset, len)? {
            self.mark_dirty();
        }
        Ok(())
    }

    fn write_zeroes(&self, offset: u64, len: u64, unmap: bool) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "disk is read-only"));
        }
        if offset.checked_add(len).is_none_or(|end| end > self.capacity) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "write_zeroes beyond disk capacity"));
        }
        if len == 0 {
            return Ok(());
        }
        let end = offset + len;
        let aligned_start = offset.next_multiple_of(APFS_BLOCK_SIZE).min(end);
        let aligned_end = (end & !(APFS_BLOCK_SIZE - 1)).max(aligned_start);

        if aligned_start > offset {
            self.pwrite_zeroes(offset, aligned_start - offset)?;
        }
        if aligned_end > aligned_start {
            let mid_len = aligned_end - aligned_start;
            let punched = if unmap { self.punch_hole(aligned_start, mid_len)? } else { false };
            if !punched {
                self.pwrite_zeroes(aligned_start, mid_len)?;
            }
        }
        if end > aligned_end {
            self.pwrite_zeroes(aligned_end, end - aligned_end)?;
        }
        self.mark_dirty();
        Ok(())
    }
}

/// # Safety
/// `[ptr, ptr + len)` must point to valid writable memory.
unsafe fn pread_exact_at(
    fd: libc::c_int,
    mut offset: u64,
    mut ptr: *mut u8,
    mut rem: usize,
) -> io::Result<()> {
    while rem > 0 {
        // SAFETY: `ptr..ptr+rem` lies within the caller-validated writable buffer.
        let n = unsafe { libc::pread(fd, ptr.cast(), rem, offset as libc::off_t) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF on disk read"));
        }
        let adv = n as usize;
        // SAFETY: `adv <= rem`.
        ptr = unsafe { ptr.add(adv) };
        offset += adv as u64;
        rem -= adv;
    }
    Ok(())
}

/// # Safety
/// `[ptr, ptr + len)` must point to valid readable memory.
unsafe fn pwrite_exact_at(
    fd: libc::c_int,
    mut offset: u64,
    mut ptr: *const u8,
    mut rem: usize,
) -> io::Result<()> {
    while rem > 0 {
        // SAFETY: `ptr..ptr+rem` lies within the caller-validated readable buffer.
        let n = unsafe { libc::pwrite(fd, ptr.cast(), rem, offset as libc::off_t) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "zero-byte pwrite"));
        }
        let adv = n as usize;
        // SAFETY: `adv <= rem`.
        ptr = unsafe { ptr.add(adv) };
        offset += adv as u64;
        rem -= adv;
    }
    Ok(())
}

/// # Safety
/// Every iovec in `iovs` must point to valid writable memory.
unsafe fn preadv_all(fd: libc::c_int, mut offset: u64, iovs: &mut [libc::iovec]) -> io::Result<()> {
    let mut idx = 0usize;
    while idx < iovs.len() {
        let batch_len = (iovs.len() - idx).min(MAX_SEGMENTS as usize);
        // SAFETY: caller guarantees every iovec slice points to valid writable guest RAM.
        let n = unsafe {
            libc::preadv(fd, iovs[idx..].as_ptr(), batch_len as libc::c_int, offset as libc::off_t)
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF on disk read"));
        }
        let mut advanced = n as usize;
        offset += n as u64;
        while advanced > 0 && idx < iovs.len() {
            if advanced >= iovs[idx].iov_len {
                advanced -= iovs[idx].iov_len;
                idx += 1;
            } else {
                // SAFETY: advancing within the remaining valid span of `iovs[idx]`.
                iovs[idx].iov_base = unsafe { iovs[idx].iov_base.cast::<u8>().add(advanced).cast() };
                iovs[idx].iov_len -= advanced;
                advanced = 0;
            }
        }
    }
    Ok(())
}

/// # Safety
/// Every iovec in `iovs` must point to valid readable memory.
unsafe fn pwritev_all(
    fd: libc::c_int,
    mut offset: u64,
    iovs: &mut [libc::iovec],
) -> io::Result<()> {
    let mut idx = 0usize;
    while idx < iovs.len() {
        let batch_len = (iovs.len() - idx).min(MAX_SEGMENTS as usize);
        // SAFETY: caller guarantees every iovec slice points to valid readable guest RAM.
        let n = unsafe {
            libc::pwritev(fd, iovs[idx..].as_ptr(), batch_len as libc::c_int, offset as libc::off_t)
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "zero-byte pwritev"));
        }
        let mut advanced = n as usize;
        offset += n as u64;
        while advanced > 0 && idx < iovs.len() {
            if advanced >= iovs[idx].iov_len {
                advanced -= iovs[idx].iov_len;
                idx += 1;
            } else {
                // SAFETY: advancing within the remaining valid span of `iovs[idx]`.
                iovs[idx].iov_base = unsafe { iovs[idx].iov_base.cast::<u8>().add(advanced).cast() };
                iovs[idx].iov_len -= advanced;
                advanced = 0;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-Queue Quiescent Wake Mechanism (0 idle wakeups/s)
// ---------------------------------------------------------------------------

struct QueueWake {
    kicked: AtomicBool,
    sleeping: AtomicBool,
    stop: AtomicBool,
    mu: Mutex<()>,
    cv: Condvar,
}

impl QueueWake {
    fn new() -> Self {
        Self {
            kicked: AtomicBool::new(false),
            sleeping: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            mu: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    #[inline]
    fn kick(&self) {
        self.kicked.store(true, Ordering::Release);
        fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::Acquire) {
            let _g = self.mu.lock().unwrap();
            self.cv.notify_one();
        }
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        let _g = self.mu.lock().unwrap();
        self.cv.notify_all();
    }

    fn wait_for_work(&self, queue: &Virtqueue, mem: &GuestMemory) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return false;
        }
        if self.kicked.swap(false, Ordering::AcqRel) || queue.has_avail(mem) {
            return true;
        }
        let mut g = self.mu.lock().unwrap();
        loop {
            if self.stop.load(Ordering::Acquire) {
                return false;
            }
            self.sleeping.store(true, Ordering::Release);
            queue.arm_notification(mem);
            fence(Ordering::SeqCst);
            if self.kicked.swap(false, Ordering::AcqRel) || queue.has_avail(mem) {
                self.sleeping.store(false, Ordering::Relaxed);
                return true;
            }
            g = self.cv.wait(g).unwrap();
            self.sleeping.store(false, Ordering::Relaxed);
        }
    }
}

struct ActiveWorkers {
    wakes: Vec<Arc<QueueWake>>,
    threads: Vec<JoinHandle<()>>,
}

/// Multi-queue VirtIO 1.0 Block Device (`1af4:1042`).
pub struct VirtioBlkDevice {
    backend: Arc<dyn BlockBackend>,
    num_queues: u16,
    rd_bytes: Arc<AtomicU64>,
    wr_bytes: Arc<AtomicU64>,
    /// Fast lock-free snapshot of per-queue wake handles for doorbell kicks.
    wakes: Mutex<Vec<Arc<QueueWake>>>,
    workers: Mutex<Option<ActiveWorkers>>,
}

impl VirtioBlkDevice {
    pub fn new(backend: Arc<dyn BlockBackend>, num_queues: u16) -> Self {
        let num_queues = num_queues.clamp(1, 8);
        Self {
            backend,
            num_queues,
            rd_bytes: Arc::new(AtomicU64::new(0)),
            wr_bytes: Arc::new(AtomicU64::new(0)),
            wakes: Mutex::new(Vec::new()),
            workers: Mutex::new(None),
        }
    }

    /// Cumulative guest bytes read (reported by `blockstats`).
    pub fn rd_bytes(&self) -> u64 {
        self.rd_bytes.load(Ordering::Relaxed)
    }

    /// Cumulative guest bytes written (reported by `blockstats`).
    pub fn wr_bytes(&self) -> u64 {
        self.wr_bytes.load(Ordering::Relaxed)
    }

    /// Flush the underlying block backend synchronously (used on VM `stop` / shutdown).
    pub fn flush_sync(&self) -> io::Result<()> {
        self.backend.flush()
    }

    /// Underlying block backend reference.
    pub fn backend(&self) -> &Arc<dyn BlockBackend> {
        &self.backend
    }

    fn build_config_bytes(&self) -> [u8; 60] {
        let mut cfg = [0u8; 60];
        let sectors = self.backend.capacity_bytes() / SECTOR_SIZE;
        let blk_size = self.backend.logical_block_size().max(512);
        let phys_size = self.backend.physical_block_size().max(blk_size);
        let phys_exp = (phys_size / blk_size).trailing_zeros() as u8;
        let discard_align_sectors = (self.backend.discard_granularity() / 512).max(1);

        cfg[0x00..0x08].copy_from_slice(&sectors.to_le_bytes());
        cfg[0x08..0x0c].copy_from_slice(&MAX_SIZE_PER_SEG.to_le_bytes());
        cfg[0x0c..0x10].copy_from_slice(&MAX_SEGMENTS.to_le_bytes());
        cfg[0x14..0x18].copy_from_slice(&blk_size.to_le_bytes());
        cfg[0x18] = phys_exp;
        cfg[0x19] = 0; // alignment_offset
        cfg[0x1a..0x1c].copy_from_slice(&1u16.to_le_bytes()); // min_io_size
        cfg[0x1c..0x20].copy_from_slice(&0u32.to_le_bytes()); // opt_io_size
        cfg[0x20] = u8::from(self.backend.writeback());
        cfg[0x22..0x24].copy_from_slice(&self.num_queues.to_le_bytes());
        cfg[0x24..0x28].copy_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
        cfg[0x28..0x2c].copy_from_slice(&MAX_DISCARD_SEG.to_le_bytes());
        cfg[0x2c..0x30].copy_from_slice(&discard_align_sectors.to_le_bytes());
        cfg[0x30..0x34].copy_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
        cfg[0x34..0x38].copy_from_slice(&MAX_DISCARD_SEG.to_le_bytes());
        cfg[0x38] = 1; // write_zeroes_may_unmap
        cfg
    }
}

impl Drop for VirtioBlkDevice {
    fn drop(&mut self) {
        self.reset();
    }
}

impl VirtioDevice for VirtioBlkDevice {
    fn device_id(&self) -> u16 {
        VIRTIO_ID_BLOCK
    }

    fn pci_class(&self) -> u32 {
        PCI_CLASS_STORAGE_SCSI
    }

    fn device_features(&self) -> u64 {
        let mut feats = VIRTIO_COMMON_FEATURES
            | VIRTIO_BLK_F_SIZE_MAX
            | VIRTIO_BLK_F_SEG_MAX
            | VIRTIO_BLK_F_BLK_SIZE
            | VIRTIO_BLK_F_FLUSH
            | VIRTIO_BLK_F_TOPOLOGY
            | VIRTIO_BLK_F_CONFIG_WCE
            | VIRTIO_BLK_F_MQ
            | VIRTIO_BLK_F_DISCARD
            | VIRTIO_BLK_F_WRITE_ZEROES;
        if self.backend.read_only() {
            feats |= VIRTIO_BLK_F_RO;
        }
        feats
    }

    fn num_queues(&self) -> u16 {
        self.num_queues
    }

    fn queue_max_size(&self, _q: u16) -> u16 {
        DEFAULT_QUEUE_SIZE
    }

    fn read_config(&self, offset: u64, data: &mut [u8]) {
        let cfg = self.build_config_bytes();
        for (i, dst) in data.iter_mut().enumerate() {
            let pos = (offset as usize).saturating_add(i);
            *dst = cfg.get(pos).copied().unwrap_or(0);
        }
    }

    fn activate(&self, ctx: VirtioActivateContext) {
        self.reset();

        let mut wakes = Vec::with_capacity(ctx.queues.len());
        let mut threads = Vec::with_capacity(ctx.queues.len());

        for (q_idx, queue) in ctx.queues.into_iter().enumerate() {
            let wake = Arc::new(QueueWake::new());
            wakes.push(Arc::clone(&wake));

            if !queue.ready {
                continue;
            }

            let backend = Arc::clone(&self.backend);
            let mem = Arc::clone(&ctx.mem);
            let interrupt = Arc::clone(&ctx.interrupt);
            let rd_bytes = Arc::clone(&self.rd_bytes);
            let wr_bytes = Arc::clone(&self.wr_bytes);
            let name = format!("blk-{}-q{q_idx}", backend.serial());

            let handle = thread::Builder::new()
                .name(name)
                .spawn(move || {
                    blk_queue_worker(
                        q_idx as u16,
                        queue,
                        wake,
                        backend,
                        mem,
                        interrupt,
                        rd_bytes,
                        wr_bytes,
                    );
                })
                .expect("spawn virtio-blk worker thread");
            threads.push(handle);
        }

        *self.wakes.lock().unwrap() = wakes.clone();
        *self.workers.lock().unwrap() = Some(ActiveWorkers { wakes, threads });
    }

    fn notify_queue(&self, queue_idx: u16) {
        let wake = self.wakes.lock().unwrap().get(usize::from(queue_idx)).cloned();
        if let Some(w) = wake {
            w.kick();
        }
    }

    fn reset(&self) {
        self.wakes.lock().unwrap().clear();
        let active = self.workers.lock().unwrap().take();
        if let Some(active) = active {
            for w in &active.wakes {
                w.request_stop();
            }
            for h in active.threads {
                let _ = h.join();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blk_queue_worker(
    queue_idx: u16,
    mut queue: Virtqueue,
    wake: Arc<QueueWake>,
    backend: Arc<dyn BlockBackend>,
    mem: Arc<GuestMemory>,
    interrupt: Arc<VirtioInterrupt>,
    rd_bytes: Arc<AtomicU64>,
    wr_bytes: Arc<AtomicU64>,
) {
    while wake.wait_for_work(&queue, &mem) {
        let old_used = queue.next_used;
        let mut processed = 0u32;

        while let Some(chain) = queue.pop_avail(&mem) {
            let head = chain.head;
            let written = process_blk_request(&chain, backend.as_ref(), &mem, &rd_bytes, &wr_bytes);
            queue.push_used_no_notify(&mem, head, written);
            processed += 1;
        }

        if processed > 0 && queue.should_notify_since(&mem, old_used) {
            interrupt.notify_queue(queue_idx);
        }
    }
}

fn process_blk_request(
    chain: &DescriptorChain,
    backend: &dyn BlockBackend,
    mem: &GuestMemory,
    rd_bytes: &AtomicU64,
    wr_bytes: &AtomicU64,
) -> u32 {
    if chain.descs.len() < 2 {
        return 0;
    }

    // Last descriptor must be a device-writable status byte.
    let status_desc = match chain.descs.last() {
        Some(d) if d.write && d.len >= 1 => *d,
        _ => return 0,
    };

    // Read 16-byte virtio_blk_req header across leading device-readable descriptors.
    let mut hdr = [0u8; 16];
    let mut hdr_filled = 0usize;
    let mut data_start_idx = 0usize;
    let mut first_data_skip = 0usize;

    for (i, d) in chain.descs[..chain.descs.len() - 1].iter().enumerate() {
        if d.write {
            break;
        }
        let need = 16 - hdr_filled;
        let take = need.min(d.len as usize);
        if mem.read_bytes(d.addr, &mut hdr[hdr_filled..hdr_filled + take]).is_none() {
            let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
            return 1;
        }
        hdr_filled += take;
        if hdr_filled == 16 {
            if take < d.len as usize {
                data_start_idx = i;
                first_data_skip = take;
            } else {
                data_start_idx = i + 1;
                first_data_skip = 0;
            }
            break;
        }
    }

    if hdr_filled < 16 {
        let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
        return 1;
    }

    let req_type = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
    let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
    let data_descs = &chain.descs[data_start_idx..chain.descs.len() - 1];

    let (status, bytes_written) = match req_type {
        VIRTIO_BLK_T_IN => {
            let Some(offset) = sector.checked_mul(SECTOR_SIZE) else {
                let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
                return 1;
            };
            let mut slices = Vec::with_capacity(data_descs.len());
            let mut total = 0usize;
            let mut ok = true;
            for (idx, d) in data_descs.iter().enumerate() {
                if !d.write {
                    ok = false;
                    break;
                }
                let skip = if idx == 0 { first_data_skip } else { 0 };
                let len = (d.len as usize).saturating_sub(skip);
                let Some(slice) = mem.resolve_slices(d.addr + skip as u64, len) else {
                    ok = false;
                    break;
                };
                total = total.saturating_add(len);
                slices.push(slice);
            }
            if !ok {
                (VIRTIO_BLK_S_IOERR, 0u32)
            } else {
                // SAFETY: all slices were bounds-checked against `GuestMemory`.
                match unsafe { backend.readv(offset, &mut slices) } {
                    Ok(()) => {
                        rd_bytes.fetch_add(total as u64, Ordering::Relaxed);
                        (VIRTIO_BLK_S_OK, total as u32)
                    }
                    Err(_) => (VIRTIO_BLK_S_IOERR, 0),
                }
            }
        }
        VIRTIO_BLK_T_OUT => {
            let Some(offset) = sector.checked_mul(SECTOR_SIZE) else {
                let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
                return 1;
            };
            let mut slices = Vec::with_capacity(data_descs.len());
            let mut total = 0usize;
            let mut ok = true;
            for (idx, d) in data_descs.iter().enumerate() {
                if d.write {
                    ok = false;
                    break;
                }
                let skip = if idx == 0 { first_data_skip } else { 0 };
                let len = (d.len as usize).saturating_sub(skip);
                let Some((ptr, l)) = mem.resolve_slices(d.addr + skip as u64, len) else {
                    ok = false;
                    break;
                };
                total = total.saturating_add(l);
                slices.push((ptr.cast_const(), l));
            }
            if !ok {
                (VIRTIO_BLK_S_IOERR, 0u32)
            } else {
                // SAFETY: all slices were bounds-checked against `GuestMemory`.
                match unsafe { backend.writev(offset, &slices) } {
                    Ok(()) => {
                        wr_bytes.fetch_add(total as u64, Ordering::Relaxed);
                        (VIRTIO_BLK_S_OK, 0)
                    }
                    Err(_) => (VIRTIO_BLK_S_IOERR, 0),
                }
            }
        }
        VIRTIO_BLK_T_FLUSH => match backend.flush() {
            Ok(()) => (VIRTIO_BLK_S_OK, 0),
            Err(_) => (VIRTIO_BLK_S_IOERR, 0),
        },
        VIRTIO_BLK_T_GET_ID => {
            let mut id_buf = [0u8; 20];
            let s = backend.serial().as_bytes();
            let copy_len = s.len().min(id_buf.len());
            id_buf[..copy_len].copy_from_slice(&s[..copy_len]);
            let mut copied = 0usize;
            let mut ok = true;
            for (idx, d) in data_descs.iter().enumerate() {
                if !d.write {
                    ok = false;
                    break;
                }
                let skip = if idx == 0 { first_data_skip } else { 0 };
                let avail = (d.len as usize).saturating_sub(skip);
                let remain = id_buf.len().saturating_sub(copied);
                let n = avail.min(remain);
                if n > 0 && mem.write_bytes(d.addr + skip as u64, &id_buf[copied..copied + n]).is_none() {
                    ok = false;
                    break;
                }
                copied += n;
            }
            if ok { (VIRTIO_BLK_S_OK, copied as u32) } else { (VIRTIO_BLK_S_IOERR, 0) }
        }
        VIRTIO_BLK_T_DISCARD | VIRTIO_BLK_T_WRITE_ZEROES => {
            let mut raw = Vec::new();
            let mut ok = true;
            for (idx, d) in data_descs.iter().enumerate() {
                if d.write {
                    ok = false;
                    break;
                }
                let skip = if idx == 0 { first_data_skip } else { 0 };
                let len = (d.len as usize).saturating_sub(skip);
                let base = raw.len();
                raw.resize(base + len, 0);
                if mem.read_bytes(d.addr + skip as u64, &mut raw[base..]).is_none() {
                    ok = false;
                    break;
                }
            }
            if !ok || raw.is_empty() || !raw.len().is_multiple_of(16) {
                (VIRTIO_BLK_S_IOERR, 0)
            } else {
                let mut res = VIRTIO_BLK_S_OK;
                for seg in raw.as_chunks::<16>().0 {
                    let seg_sector = u64::from_le_bytes(seg[0..8].try_into().unwrap());
                    let seg_num_sectors = u32::from_le_bytes(seg[8..12].try_into().unwrap());
                    let seg_flags = u32::from_le_bytes(seg[12..16].try_into().unwrap());
                    let Some(off) = seg_sector.checked_mul(SECTOR_SIZE) else {
                        res = VIRTIO_BLK_S_IOERR;
                        break;
                    };
                    let len = u64::from(seg_num_sectors) * SECTOR_SIZE;
                    let op = if req_type == VIRTIO_BLK_T_DISCARD {
                        backend.discard(off, len)
                    } else {
                        backend.write_zeroes(off, len, (seg_flags & 1) != 0)
                    };
                    if op.is_err() {
                        res = VIRTIO_BLK_S_IOERR;
                        break;
                    }
                }
                (res, 0)
            }
        }
        _ => (VIRTIO_BLK_S_UNSUPP, 0),
    };

    let _ = mem.write_bytes(status_desc.addr, &[status]);
    bytes_written.saturating_add(1)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::gic::FakeIrqSink;
    use crate::layout::{HOST_PAGE_SIZE, RAM_BASE};
    use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBdf, PciBus};
    use crate::pci::ecam::PciEcamDevice;
    use crate::virtio::pci::VirtioPciDevice;
    use crate::virtio::queue::{VRING_DESC_F_INDIRECT, VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};

    fn write_desc(mem: &GuestMemory, table: u64, idx: u16, addr: u64, len: u32, flags: u16, next: u16) {
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&addr.to_le_bytes());
        raw[8..12].copy_from_slice(&len.to_le_bytes());
        raw[12..14].copy_from_slice(&flags.to_le_bytes());
        raw[14..16].copy_from_slice(&next.to_le_bytes());
        mem.write_bytes(table + 16 * u64::from(idx), &raw).unwrap();
    }

    fn wait_used_idx(mem: &GuestMemory, used_gpa: u64, want: u16) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let mut b = [0u8; 2];
            mem.read_bytes(used_gpa + 2, &mut b).unwrap();
            if u16::from_le_bytes(b) == want {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for used.idx == {want}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn virtio_blk_multi_queue_rw_flush_discard_get_id_and_indirect() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let img_path = dir.path().join("disk.raw");
        {
            let mut f = File::create(&img_path).unwrap();
            f.write_all(&vec![0u8; 128 * 1024]).unwrap();
        }

        let backend = Arc::new(
            FileBlockBackend::open(&img_path, "win0".into(), BlockFlushMode::Barrier, false, false).unwrap(),
        );
        let blk = Arc::new(VirtioBlkDevice::new(backend, 2));
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 16 * HOST_PAGE_SIZE).unwrap());
        let irq = Arc::new(FakeIrqSink::new());
        let bdf = PciBdf::new(0, 2, 0);
        let pci_dev = Arc::new(VirtioPciDevice::new(bdf, blk.clone(), mem.clone(), irq.clone()));

        let bus = Arc::new(PciBus::new());
        bus.add_device(pci_dev).unwrap();
        let ecam = bus.ecam_device();
        let mmio64 = bus.mmio64_device();

        // Enable BARs via ECAM.
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
        let bar4_ipa = bus.mapped_bar_ipa(bdf, 4).unwrap();
        let rel = bar4_ipa - crate::layout::PCIE_MMIO64_BASE;

        // Negotiate features (VERSION_1 + INDIRECT_DESC + MQ + DISCARD + FLUSH + WRITE_ZEROES).
        mmio64.write(rel + 0x14, 1, 0x03); // ACKNOWLEDGE | DRIVER
        mmio64.write(rel, 4, 0);
        let f_lo = mmio64.read(rel + 0x04, 4);
        mmio64.write(rel, 4, 1);
        let f_hi = mmio64.read(rel + 0x04, 4);
        mmio64.write(rel + 0x08, 4, 0);
        mmio64.write(rel + 0x0c, 4, f_lo);
        mmio64.write(rel + 0x08, 4, 1);
        mmio64.write(rel + 0x0c, 4, f_hi);
        mmio64.write(rel + 0x14, 1, 0x0b); // FEATURES_OK
        assert_ne!(mmio64.read(rel + 0x14, 1) & 0x08, 0);

        // Configure queues 0 and 1.
        let q0_desc = RAM_BASE;
        let q0_avail = RAM_BASE + 0x0_1000;
        let q0_used = RAM_BASE + 0x0_2000;
        let q1_desc = RAM_BASE + 0x0_4000;
        let q1_avail = RAM_BASE + 0x0_5000;
        let q1_used = RAM_BASE + 0x0_6000;

        for (qi, d, a, u) in [(0u64, q0_desc, q0_avail, q0_used), (1u64, q1_desc, q1_avail, q1_used)] {
            mmio64.write(rel + 0x16, 2, qi);
            mmio64.write(rel + 0x18, 2, 16);
            mmio64.write(rel + 0x20, 8, d);
            mmio64.write(rel + 0x28, 8, a);
            mmio64.write(rel + 0x30, 8, u);
            mmio64.write(rel + 0x1c, 2, 1);
        }

        // Activate device (DRIVER_OK).
        mmio64.write(rel + 0x14, 1, 0x0f);

        // Helper to submit a 3-descriptor chain on queue 0 via indirect table!
        let hdr_gpa = RAM_BASE + 0x1_0000;
        let data_gpa = RAM_BASE + 0x1_1000;
        let status_gpa = RAM_BASE + 0x1_4000;
        let ind_gpa = RAM_BASE + 0x1_5000;

        // 1. WRITE 4096 bytes at sector 8 (offset 4096) via INDIRECT descriptor on queue 0.
        let pattern: Vec<u8> = (0..4096usize).map(|i| ((i * 7) & 0xff) as u8).collect();
        let mut req_hdr = [0u8; 16];
        req_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
        req_hdr[8..16].copy_from_slice(&8u64.to_le_bytes());
        mem.write_bytes(hdr_gpa, &req_hdr).unwrap();
        mem.write_bytes(data_gpa, &pattern).unwrap();
        mem.write_bytes(status_gpa, &[0xff]).unwrap();

        write_desc(&mem, ind_gpa, 0, hdr_gpa, 16, VRING_DESC_F_NEXT, 1);
        write_desc(&mem, ind_gpa, 1, data_gpa, 4096, VRING_DESC_F_NEXT, 2);
        write_desc(&mem, ind_gpa, 2, status_gpa, 1, VRING_DESC_F_WRITE, 0);
        write_desc(&mem, q0_desc, 0, ind_gpa, 48, VRING_DESC_F_INDIRECT, 0);
        mem.write_bytes(q0_avail + 4, &0u16.to_le_bytes()).unwrap();
        mem.write_bytes(q0_avail + 2, &1u16.to_le_bytes()).unwrap();
        mmio64.write(rel + 0x1000, 2, 0); // notify queue 0
        wait_used_idx(&mem, q0_used, 1);
        let mut st = [0xffu8; 1];
        mem.read_bytes(status_gpa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);
        assert_eq!(blk.wr_bytes(), 4096);

        // 2. FLUSH on queue 1 (tests multi-queue + F_BARRIERFSYNC).
        let hdr1_gpa = RAM_BASE + 0x2_0000;
        let st1_gpa = RAM_BASE + 0x2_0100;
        let mut flush_hdr = [0u8; 16];
        flush_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_FLUSH.to_le_bytes());
        mem.write_bytes(hdr1_gpa, &flush_hdr).unwrap();
        mem.write_bytes(st1_gpa, &[0xff]).unwrap();
        write_desc(&mem, q1_desc, 0, hdr1_gpa, 16, VRING_DESC_F_NEXT, 1);
        write_desc(&mem, q1_desc, 1, st1_gpa, 1, VRING_DESC_F_WRITE, 0);
        mem.write_bytes(q1_avail + 4, &0u16.to_le_bytes()).unwrap();
        mem.write_bytes(q1_avail + 2, &1u16.to_le_bytes()).unwrap();
        mmio64.write(rel + 0x1004, 2, 1); // notify queue 1
        wait_used_idx(&mem, q1_used, 1);
        mem.read_bytes(st1_gpa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);

        // 3. READ back 4096 bytes on queue 0 and verify exact match.
        let rd_gpa = RAM_BASE + 0x1_2000;
        req_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
        req_hdr[8..16].copy_from_slice(&8u64.to_le_bytes());
        mem.write_bytes(hdr_gpa, &req_hdr).unwrap();
        mem.write_bytes(status_gpa, &[0xff]).unwrap();
        write_desc(&mem, q0_desc, 1, hdr_gpa, 16, VRING_DESC_F_NEXT, 2);
        write_desc(&mem, q0_desc, 2, rd_gpa, 4096, VRING_DESC_F_NEXT | VRING_DESC_F_WRITE, 3);
        write_desc(&mem, q0_desc, 3, status_gpa, 1, VRING_DESC_F_WRITE, 0);
        mem.write_bytes(q0_avail + 6, &1u16.to_le_bytes()).unwrap();
        mem.write_bytes(q0_avail + 2, &2u16.to_le_bytes()).unwrap();
        mmio64.write(rel + 0x1000, 2, 0);
        wait_used_idx(&mem, q0_used, 2);
        let mut readback = vec![0u8; 4096];
        mem.read_bytes(rd_gpa, &mut readback).unwrap();
        assert_eq!(readback, pattern);
        assert_eq!(blk.rd_bytes(), 4096);

        // 4. GET_ID returns "win0".
        let id_gpa = RAM_BASE + 0x1_3000;
        req_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_GET_ID.to_le_bytes());
        req_hdr[8..16].copy_from_slice(&0u64.to_le_bytes());
        mem.write_bytes(hdr_gpa, &req_hdr).unwrap();
        write_desc(&mem, q0_desc, 4, hdr_gpa, 16, VRING_DESC_F_NEXT, 5);
        write_desc(&mem, q0_desc, 5, id_gpa, 20, VRING_DESC_F_NEXT | VRING_DESC_F_WRITE, 6);
        write_desc(&mem, q0_desc, 6, status_gpa, 1, VRING_DESC_F_WRITE, 0);
        mem.write_bytes(q0_avail + 8, &4u16.to_le_bytes()).unwrap();
        mem.write_bytes(q0_avail + 2, &3u16.to_le_bytes()).unwrap();
        mmio64.write(rel + 0x1000, 2, 0);
        wait_used_idx(&mem, q0_used, 3);
        let mut serial_buf = [0u8; 20];
        mem.read_bytes(id_gpa, &mut serial_buf).unwrap();
        assert_eq!(&serial_buf[..4], b"win0");

        // 5. DISCARD (F_PUNCHHOLE) 8 sectors at sector 8.
        let disc_gpa = RAM_BASE + 0x1_3800;
        let mut disc_seg = [0u8; 16];
        disc_seg[0..8].copy_from_slice(&8u64.to_le_bytes());
        disc_seg[8..12].copy_from_slice(&8u32.to_le_bytes());
        mem.write_bytes(disc_gpa, &disc_seg).unwrap();
        req_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_DISCARD.to_le_bytes());
        req_hdr[8..16].copy_from_slice(&0u64.to_le_bytes());
        mem.write_bytes(hdr_gpa, &req_hdr).unwrap();
        mem.write_bytes(status_gpa, &[0xff]).unwrap();
        write_desc(&mem, q0_desc, 7, hdr_gpa, 16, VRING_DESC_F_NEXT, 8);
        write_desc(&mem, q0_desc, 8, disc_gpa, 16, VRING_DESC_F_NEXT, 9);
        write_desc(&mem, q0_desc, 9, status_gpa, 1, VRING_DESC_F_WRITE, 0);
        mem.write_bytes(q0_avail + 10, &7u16.to_le_bytes()).unwrap();
        mem.write_bytes(q0_avail + 2, &4u16.to_le_bytes()).unwrap();
        mmio64.write(rel + 0x1000, 2, 0);
        wait_used_idx(&mem, q0_used, 4);
        mem.read_bytes(status_gpa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);

        // Clean device reset joins worker threads without hanging.
        mmio64.write(rel + 0x14, 1, 0);
    }

    #[test]
    fn file_block_backend_coalesces_clean_and_concurrent_flushes_linearizably() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("flush.raw");
        let f = File::create(&img).unwrap();
        f.set_len(256 * 1024).unwrap();
        drop(f);

        let backend = Arc::new(
            FileBlockBackend::open(&img, "flush0".to_string(), BlockFlushMode::Barrier, false, false)
                .unwrap(),
        );

        // 1. Clean disk flush performs zero OS sync calls.
        backend.flush().unwrap();
        assert_eq!(backend.sync_calls.load(Ordering::Relaxed), 0);

        // 2. Write + flush performs exactly 1 OS sync; repeating flush performs 0 additional syncs.
        let buf = [0x5au8; 4096];
        // SAFETY: `buf` is valid readable memory for 4096 bytes.
        unsafe { backend.writev(0, &[(buf.as_ptr(), buf.len())]).unwrap() };
        backend.flush().unwrap();
        assert_eq!(backend.sync_calls.load(Ordering::Relaxed), 1);
        backend.flush().unwrap();
        backend.flush().unwrap();
        assert_eq!(backend.sync_calls.load(Ordering::Relaxed), 1);

        // 3. Concurrent write completing DURING an in-flight flush MUST NOT be swallowed:
        //    subsequent flush must execute a second OS sync.
        // SAFETY: `buf` is valid readable memory.
        unsafe { backend.writev(4096, &[(buf.as_ptr(), buf.len())]).unwrap() };
        let b_enter = Arc::new(std::sync::Barrier::new(2));
        let b_resume = Arc::new(std::sync::Barrier::new(2));
        let b1 = Arc::clone(&backend);
        let enter1 = Arc::clone(&b_enter);
        let resume1 = Arc::clone(&b_resume);
        let flusher = thread::spawn(move || {
            b1.flush_with_sync(|| {
                enter1.wait();
                resume1.wait();
                b1.sync_file()
            })
            .unwrap();
        });

        // Wait until `flusher` has snapshotted `dirty_gen` and entered `do_sync`.
        b_enter.wait();

        // Spawn 3 more concurrent flushers targeting the same pre-write dirty generation; they
        // must all coalesce behind `flusher` without issuing extra syncs!
        let mut waiters = Vec::new();
        for _ in 0..3 {
            let b = Arc::clone(&backend);
            waiters.push(thread::spawn(move || b.flush().unwrap()));
        }
        // Give concurrent flushers a moment to queue on `flush_lock`, then complete a new write
        // while `flusher`'s sync is still in progress.
        thread::sleep(std::time::Duration::from_millis(5));
        let buf2 = [0xa5u8; 4096];
        // SAFETY: `buf2` is valid readable memory.
        unsafe { backend.writev(8192, &[(buf2.as_ptr(), buf2.len())]).unwrap() };
        b_resume.wait();

        flusher.join().unwrap();
        for w in waiters {
            w.join().unwrap();
        }
        // Only the 1 coalesced sync ran for `flusher` + the 3 waiters (total = 2 so far).
        let after_first = backend.sync_calls.load(Ordering::Relaxed);
        assert!(
            after_first <= 3,
            "concurrent flushers should coalesce instead of issuing 4 separate syncs (got {after_first})"
        );
        // Because `buf2` completed AFTER `flusher` snapshotted `dirty_gen`, a flush now MUST
        // ensure `buf2` is synced (and if not already synced by a late waiter, run a new sync).
        backend.flush().unwrap();
        let after_second = backend.sync_calls.load(Ordering::Relaxed);
        assert!(after_second >= 3, "write completed during in-flight flush must trigger a new sync");
        // Once caught up, another flush is a no-op.
        backend.flush().unwrap();
        assert_eq!(backend.sync_calls.load(Ordering::Relaxed), after_second);

        // 4. write_zeroes marks dirty and forces a sync on the next flush.
        backend.write_zeroes(16384, 4096, false).unwrap();
        backend.flush().unwrap();
        assert_eq!(backend.sync_calls.load(Ordering::Relaxed), after_second + 1);
    }

    #[test]
    fn file_block_backend_readv_writev_single_stack_and_heap_segment_paths() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("iov.raw");
        let f = File::create(&img).unwrap();
        f.set_len(512 * 1024).unwrap();
        drop(f);

        let backend =
            FileBlockBackend::open(&img, "iov0".to_string(), BlockFlushMode::Barrier, false, false)
                .unwrap();

        // Test 1 slice (direct pread/pwrite), 16 slices (stack [iovec; 64]), and 80 slices (heap).
        for seg_count in [1usize, 16, 80] {
            let seg_len = 512usize;
            let total = seg_count * seg_len;
            let src: Vec<u8> = (0..total).map(|i| ((i * 13 + seg_count) & 0xff) as u8).collect();
            let mut dst = vec![0u8; total];

            let w_slices: Vec<(*const u8, usize)> = (0..seg_count)
                .map(|i| (unsafe { src.as_ptr().add(i * seg_len) }, seg_len))
                .collect();
            let mut r_slices: Vec<(*mut u8, usize)> = (0..seg_count)
                .map(|i| (unsafe { dst.as_mut_ptr().add(i * seg_len) }, seg_len))
                .collect();

            let off = (seg_count as u64) * 1024;
            // SAFETY: pointers lie strictly within `src` / `dst`.
            unsafe {
                backend.writev(off, &w_slices).unwrap();
                backend.readv(off, &mut r_slices).unwrap();
            }
            assert_eq!(dst, src, "mismatch for {seg_count}-segment readv/writev");
        }
    }
}
