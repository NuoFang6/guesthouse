// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What Linux and macOS have in common under [`super`]: pipes, signals, peers of a socket, and advice
//! about mapped memory.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

use super::SUPERPAGE_ALIGN;

/// Create a non-blocking, close-on-exec pipe pair `(read_end, write_end)` with `SIGPIPE`
/// suppressed on the write end where supported by the OS.
pub fn create_nonblocking_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element output array for `pipe(2)`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were returned by `pipe(2)`.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
        // SAFETY: newly created pipe descriptors owned by `read_fd` / `write_fd`.
        unsafe {
            if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
                return Err(io::Error::last_os_error());
            }
            let flags = libc::fcntl(fd, libc::F_GETFL, 0);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    set_pipe_nosigpipe(write_fd.as_raw_fd());
    Ok((read_fd, write_fd))
}

/// Write a single non-blocking wake byte to a pipe descriptor created by [`create_nonblocking_pipe`].
#[inline]
pub fn wake_raw_fd(fd: RawFd) {
    let byte = [1u8; 1];
    // SAFETY: non-blocking 1-byte write to a valid pipe write descriptor.
    let _ = unsafe { libc::write(fd, byte.as_ptr().cast(), 1) };
}

/// Drain all currently buffered wake bytes from a non-blocking pipe read descriptor.
#[inline]
pub fn drain_raw_fd(fd: RawFd) {
    let mut buf = [0u8; 64];
    // SAFETY: non-blocking read into a valid stack buffer.
    while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
}

/// Coalescing non-blocking wake pipe suitable for registering with [`EventPoller`].
pub struct WakePipe {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
    notified: AtomicBool,
}

impl WakePipe {
    pub fn new() -> io::Result<Self> {
        let (read_fd, write_fd) = create_nonblocking_pipe()?;
        Ok(Self { read_fd, write_fd, notified: AtomicBool::new(false) })
    }

    #[inline]
    pub fn read_raw(&self) -> RawFd {
        self.read_fd.as_raw_fd()
    }

    #[inline]
    pub fn write_raw(&self) -> RawFd {
        self.write_fd.as_raw_fd()
    }

    /// Coalesced wake: writes at most one byte until [`Self::drain`] clears `notified`.
    #[inline]
    pub fn wake(&self) {
        if !self.notified.swap(true, Ordering::AcqRel) {
            wake_raw_fd(self.write_fd.as_raw_fd());
        }
    }

    /// Unconditional wake (bypasses coalescing flag, e.g. for shutdown).
    #[inline]
    pub fn force_wake(&self) {
        wake_raw_fd(self.write_fd.as_raw_fd());
    }

    /// Drain all pending bytes and re-arm coalescing with `SeqCst` ordering.
    #[inline]
    pub fn drain(&self) {
        drain_raw_fd(self.read_fd.as_raw_fd());
        self.notified.store(false, Ordering::SeqCst);
    }
}

/// Ignore `SIGPIPE` process-wide (needed on Linux where per-FD `SO_NOSIGPIPE`/`F_SETNOSIGPIPE`
/// does not exist and sockets/pipes may be written via standard `Write` trait impls).
pub fn ignore_sigpipe() {
    // SAFETY: installing `SIG_IGN` for `SIGPIPE` is async-signal-safe and standard POSIX practice.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// Suppress `SIGPIPE` on a socket descriptor (`SO_NOSIGPIPE` on macOS, no-op on Linux).
#[inline]
pub fn disable_sigpipe(fd: RawFd) {
    super::imp::disable_sigpipe(fd);
}

/// Suppress `SIGPIPE` on a pipe write descriptor (`F_SETNOSIGPIPE` on macOS, no-op on Linux).
#[inline]
pub fn set_pipe_nosigpipe(fd: RawFd) {
    super::imp::set_pipe_nosigpipe(fd);
}

/// Query the effective UID of the connected peer of an `AF_UNIX` stream socket
/// (`getpeereid` on macOS, `SO_PEERCRED` on Linux).
#[inline]
pub fn peer_euid(fd: RawFd) -> io::Result<libc::uid_t> {
    super::imp::peer_euid(fd)
}

/// Verify that the peer of an `AF_UNIX` stream socket runs under the same effective UID as this
/// process (`peer_euid == geteuid()`).
pub fn verify_peer_euid(fd: RawFd) -> io::Result<()> {
    let euid = peer_euid(fd)?;
    // SAFETY: `geteuid` has no preconditions and never fails.
    let my_uid = unsafe { libc::geteuid() };
    if euid != my_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("peer uid {euid} does not match expected uid {my_uid}"),
        ));
    }
    Ok(())
}

/// Apply host VM memory advice to a newly mapped guest RAM region
/// (`MADV_HUGEPAGE` on Linux for 2 MiB-aligned mappings >= 2 MiB; no-op on macOS).
///
/// # Safety
/// `[ptr, ptr + len)` must be a valid `mmap` region owned by the caller.
#[inline]
pub unsafe fn advise_guest_ram(ptr: *mut u8, len: usize) {
    // SAFETY: forwarded to platform implementation with identical preconditions.
    unsafe { super::imp::advise_guest_ram(ptr, len) };
}

/// Reclaim host pages backing `[ptr, ptr + len)` (at file offset `file_offset` within `fd`)
/// for a shared guest RAM mapping.
///
/// # Safety
/// `ptr` must be aligned to `host_page_size()`, `[ptr, ptr + len)` must be a valid shared
/// mapping of `fd` at `file_offset`, and `len` must be a multiple of `host_page_size()`.
#[inline]
pub unsafe fn discard_guest_ram(ptr: *mut u8, len: usize, fd: RawFd, file_offset: u64) {
    // SAFETY: forwarded to platform implementation with identical preconditions.
    unsafe { super::imp::discard_guest_ram(ptr, len, fd, file_offset) };
}

/// Reclaim anonymous private pages backing `[ptr, ptr + len)` (e.g. `RamSwapBackend`).
///
/// # Safety
/// `ptr` and `len` must be page-aligned within a valid private anonymous mapping.
#[inline]
pub unsafe fn advise_anon_reclaim(ptr: *mut u8, len: usize) {
    // SAFETY: forwarded to platform implementation with identical preconditions.
    unsafe { super::imp::advise_anon_reclaim(ptr, len) };
}

/// Notify the host OS that previously reclaimed anonymous private pages are being reused.
///
/// # Safety
/// `ptr` and `len` must be page-aligned within a valid private anonymous mapping.
#[inline]
pub unsafe fn advise_anon_reuse(ptr: *mut u8, len: usize) {
    // SAFETY: forwarded to platform implementation with identical preconditions.
    unsafe { super::imp::advise_anon_reuse(ptr, len) };
}

/// Configure optional host page-cache bypass on a raw disk image descriptor
/// (`F_NOCACHE` on macOS; best-effort hint on Linux).
#[inline]
pub fn configure_disk_nocache(fd: RawFd, nocache: bool) {
    super::imp::configure_disk_nocache(fd, nocache);
}

/// Clone file extents from `src_fd` into `dst_fd` via filesystem reflink (`FICLONE` on Linux
/// Btrfs/XFS). Returns `Ok(false)` when unsupported by the OS or filesystem.
#[inline]
pub fn reflink_file(src_fd: RawFd, dst_fd: RawFd) -> io::Result<bool> {
    super::imp::reflink_file(src_fd, dst_fd)
}

/// How far this computer's clock on the wall is ahead of UTC now, in seconds.
pub fn local_time_offset_secs() -> i64 {
    // SAFETY: `tm` is plain data that localtime_r fills, and all pointers live across the calls.
    unsafe {
        let now = libc::time(core::ptr::null_mut());
        let mut tm: libc::tm = core::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() { 0 } else { tm.tm_gmtoff as i64 }
    }
}

/// Whether an `eventfd` that doesn't block was signaled, and take that back. What it was for is to be
/// looked at after this, so that nothing signaled meanwhile is lost.
#[cfg(target_os = "linux")]
pub fn take_event(raw: RawFd) -> bool {
    let mut counter = [0u8; 8];
    // SAFETY: `counter` has the eight bytes asked for, and the kernel checks the descriptor.
    unsafe { libc::read(raw, counter.as_mut_ptr().cast(), counter.len()) == 8 }
}

/// macOS has no such events, so nobody has one to ask about.
#[cfg(target_os = "macos")]
pub fn take_event(_raw: RawFd) -> bool {
    false
}

/// Per-thread CPU time consumed by the calling OS thread in nanoseconds (`CLOCK_THREAD_CPUTIME_ID`).
#[inline]
pub fn current_thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid writable POSIX `timespec`.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    if rc != 0 || ts.tv_sec < 0 || ts.tv_nsec < 0 {
        return 0;
    }
    (ts.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as u64)
}

/// Map `size` bytes of `raw_fd` with `MAP_SHARED`, aligning the host virtual address to
/// [`SUPERPAGE_ALIGN`] (2 MiB) whenever `size >= 2 MiB` via an atomic `PROT_NONE` reservation
/// + `MAP_FIXED` overlay + trim `munmap`, falling back cleanly to regular `mmap(NULL)`.
///
/// # Safety
/// `raw_fd` must be a valid open file descriptor sized to at least `size` bytes, and `size`
/// must be a non-zero multiple of `host_page_size()`.
unsafe fn mmap_shared_aligned(raw_fd: RawFd, size: usize) -> *mut libc::c_void {
    if size >= SUPERPAGE_ALIGN
        && let Some(reserve_len) = size.checked_add(SUPERPAGE_ALIGN)
    {
        // SAFETY: anonymous `PROT_NONE` reservation of `size + 2 MiB` VA space.
        let reserve = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                reserve_len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if reserve != libc::MAP_FAILED {
            let base = reserve as usize;
            let aligned = (base + SUPERPAGE_ALIGN - 1) & !(SUPERPAGE_ALIGN - 1);
            let lead = aligned - base;
            let trail_start = aligned + size;
            let trail = (base + reserve_len) - trail_start;

            // SAFETY: `[aligned, aligned + size)` lies strictly inside our `PROT_NONE`
            // reservation; `MAP_FIXED` atomically replaces only that subrange.
            let mapped = unsafe {
                libc::mmap(
                    aligned as *mut libc::c_void,
                    size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED | libc::MAP_FIXED,
                    raw_fd,
                    0,
                )
            };
            // SAFETY: Only the page-aligned prefix and suffix are unconditionally
            // ours. A failed MAP_FIXED may already have removed the middle VMA
            // and another thread may have claimed its address.
            unsafe {
                if lead > 0 {
                    libc::munmap(reserve, lead);
                }
                if trail > 0 {
                    libc::munmap(trail_start as *mut libc::c_void, trail);
                }
            }
            if mapped != libc::MAP_FAILED {
                return mapped;
            }
        }
    }

    // SAFETY: fallback regular `MAP_SHARED` mapping when `< 2 MiB` or reservation fails.
    unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            raw_fd,
            0,
        )
    }
}

/// Map all `size` bytes of the shared memory object `raw` to read and write.
///
/// # Safety
/// `raw` must be an object of at least `size` bytes, and `size` a multiple of `host_page_size()`.
pub unsafe fn map_guest_ram(raw: RawFd, size: usize) -> io::Result<NonNull<u8>> {
    // SAFETY: the caller promises what is asked for.
    let mapped = unsafe { mmap_shared_aligned(raw, size) };
    if mapped == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    NonNull::new(mapped.cast()).ok_or_else(|| io::Error::other("mmap returned null pointer"))
}

/// Take back a mapping of [`map_guest_ram`].
///
/// # Safety
/// `ptr` and `size` must be those of one whole mapping that nothing uses any more.
pub unsafe fn unmap_guest_ram(ptr: NonNull<u8>, size: usize) {
    // SAFETY: as the caller promised.
    unsafe { libc::munmap(ptr.as_ptr().cast(), size) };
}
