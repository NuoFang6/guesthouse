// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Host operating-system abstraction layer for `guesthouse-vmm` (`macos.rs`, `linux.rs` and `windows.rs`).
//!
//! Keeps OS primitives (event polling, peer credentials, guest RAM backing objects, memory
//! reclaim/hugepage advice, disk sync/hole-punch/reflink, monotonic clocks, and vCPU thread QoS)
//! strictly separated from hypervisor backends (HVF, KVM and WHP).

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(windows)]
use windows as imp;

mod file;
#[cfg(test)]
pub(crate) use file::test_link;
mod pages;

#[cfg(unix)]
pub use file::create_secret;
pub use file::{
    FileAccess, FileExt, IoVec, file_access, keep_private, make_private, open_nofollow, read_vectored_at,
    write_vectored_at,
};
pub use pages::PrivatePages;

#[cfg(target_os = "linux")]
pub(crate) use linux::next_data_range;
#[cfg(unix)]
pub use unix::*;
#[cfg(all(test, windows))]
pub(crate) use windows::pipe_tests;
#[cfg(windows)]
pub use windows::{
    ClientProcess, PipeEnd, WakePipe, advise_anon_reclaim, advise_anon_reuse, advise_guest_ram, call_handles,
    configure_disk_nocache, create_secret, discard_guest_ram, end_if_thread_was_left_behind, frame_memory,
    gpu_starter_handles, has_ram_to_spare, is_signed_by, leave_thread_behind, local_time_offset_secs,
    make_removable, map_guest_ram, net_helper_handles, new_notify_event, on_console_end, pipe_end,
    reflink_file, remove_opened, security, serve_pipe, serve_unbuffered_pipe, set_sparse, share_handles,
    signal_event, take_event, tpm_handles, unmap_guest_ram,
};

use std::fs::File;
use std::io;
use std::sync::OnceLock;
use std::time::Duration;

/// The system's number for an open file, socket, event or piece of shared memory: a descriptor on Unix, a
/// handle on Windows.
#[cfg(unix)]
pub type RawObject = std::os::fd::RawFd;
#[cfg(windows)]
pub type RawObject = isize;

/// A [`RawObject`] that is closed when it is dropped.
#[cfg(unix)]
pub type OwnedObject = std::os::fd::OwnedFd;
#[cfg(windows)]
pub type OwnedObject = std::os::windows::io::OwnedHandle;

/// The [`RawObject`] behind something that is open.
pub trait AsRawObject {
    fn as_raw_object(&self) -> RawObject;
}

#[cfg(unix)]
impl<T: std::os::fd::AsRawFd> AsRawObject for T {
    #[inline]
    fn as_raw_object(&self) -> RawObject {
        self.as_raw_fd()
    }
}

#[cfg(windows)]
impl<T: std::os::windows::io::AsRawHandle> AsRawObject for T {
    #[inline]
    fn as_raw_object(&self) -> RawObject {
        self.as_raw_handle() as RawObject
    }
}

/// 2 MiB alignment threshold used for superpages / Transparent Huge Pages.
pub const SUPERPAGE_ALIGN: usize = 2 * 1024 * 1024;

/// Runtime host virtual memory page size queried once via `sysconf(_SC_PAGESIZE)`
/// (4 KiB on x86_64/4K ARM64, 16 KiB on Apple Silicon, 64 KiB on 64K ARM64 Linux).
#[inline]
pub fn host_page_size() -> usize {
    static PAGE_SIZE: OnceLock<usize> = OnceLock::new();
    *PAGE_SIZE.get_or_init(|| {
        #[cfg(windows)]
        let raw = imp::host_page_size();
        // SAFETY: `sysconf(_SC_PAGESIZE)` is a read-only POSIX query with no pointer arguments.
        #[cfg(unix)]
        let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let parsed = usize::try_from(raw).ok().filter(|&p| p >= 4096 && p.is_power_of_two());
        parsed.unwrap_or(4096)
    })
}

/// Event delivered by [`EventPoller::wait`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PollEvent {
    /// Caller-chosen opaque token supplied during [`EventPoller::register`] / [`EventPoller::modify`].
    pub token: u64,
    /// Descriptor is readable (or peer closed the read direction).
    pub readable: bool,
    /// Descriptor is writable.
    pub writable: bool,
    /// Error or hangup condition reported by the OS poller.
    pub error_or_hup: bool,
}

/// Quiescent OS readiness poller (`kqueue` on macOS, `epoll` on Linux, event objects on Windows).
///
/// Passing `timeout = None` to [`Self::wait`] sleeps indefinitely in the kernel (0 idle wakeups/s).
pub struct EventPoller {
    inner: imp::PollerInner,
}

impl EventPoller {
    /// Create a new close-on-exec event poller (`kqueue` / `epoll_create1(EPOLL_CLOEXEC)`).
    pub fn new() -> io::Result<Self> {
        Ok(Self { inner: imp::PollerInner::new()? })
    }

    /// Underlying kernel poller descriptor.
    #[cfg(unix)]
    #[inline]
    pub fn raw_fd(&self) -> RawObject {
        self.inner.raw_fd()
    }

    /// Register `fd` once with interest flags `(readable, writable)` tagged by `token`.
    ///
    /// Callers must pass at least one of `readable` / `writable` (do not rely on
    /// `register(fd, token, false, false)` for hangup detection) and use [`Self::modify`]
    /// to update interests on an already-registered descriptor.
    pub fn register(&self, fd: RawObject, token: u64, readable: bool, writable: bool) -> io::Result<()> {
        self.inner.register(fd, token, readable, writable)
    }

    /// Update an already-registered `fd`'s interest flags and `token`.
    pub fn modify(&self, fd: RawObject, token: u64, readable: bool, writable: bool) -> io::Result<()> {
        self.inner.modify(fd, token, readable, writable)
    }

    /// Remove `fd` from the poller (missing or already-closed descriptors are ignored cleanly).
    pub fn deregister(&self, fd: RawObject) -> io::Result<()> {
        self.inner.deregister(fd)
    }

    /// Wait for readiness events into `out`, returning the number of populated entries.
    ///
    /// Returns `Err` with `ErrorKind::Interrupted` on `EINTR` so callers can re-check stop flags.
    pub fn wait(&self, out: &mut [PollEvent], timeout: Option<Duration>) -> io::Result<usize> {
        self.inner.wait(out, timeout)
    }
}

/// Fill `buf` with cryptographically secure OS random bytes (`getentropy` / `getrandom`).
#[inline]
pub fn get_random_bytes(buf: &mut [u8]) -> io::Result<()> {
    imp::get_random_bytes(buf)
}

/// Return one cryptographically secure random `u64`.
#[inline]
pub fn get_random_u64() -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    get_random_bytes(&mut bytes)?;
    Ok(u64::from_ne_bytes(bytes))
}

/// Allocate anonymous, shareable backing for `size` bytes of guest RAM, which a child process doesn't
/// inherit (unlinked POSIX SHM on macOS; sealed `memfd` on Linux; a section on Windows).
#[inline]
pub fn create_guest_ram_fd(size: usize) -> io::Result<OwnedObject> {
    imp::create_guest_ram_fd(size)
}

/// Flush disk data with barrier semantics (`F_BARRIERFSYNC` + `sync_data` fallback on macOS;
/// `fdatasync` on Linux).
#[inline]
pub fn sync_file_barrier(file: &File) -> io::Result<()> {
    imp::sync_file_barrier(file)
}

/// Flush disk data and metadata to stable storage (`F_FULLFSYNC` on macOS; `fsync` on Linux).
#[inline]
pub fn sync_file_full(file: &File) -> io::Result<()> {
    imp::sync_file_full(file)
}

/// Deallocate `[offset, offset + len)` in a sparse raw disk image (`F_PUNCHHOLE` on macOS;
/// `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)` on Linux).
///
/// Returns `Ok(true)` if the hole was punched, `Ok(false)` if unsupported on the filesystem.
#[inline]
pub fn punch_hole_file(fd: RawObject, offset: u64, len: u64) -> io::Result<bool> {
    imp::punch_hole_file(fd, offset, len)
}

/// Monotonic host counter ticks (`mach_absolute_time()` on macOS; `CLOCK_MONOTONIC` ns on Linux).
#[inline]
pub fn host_counter_ticks() -> u64 {
    imp::host_counter_ticks()
}

/// Convert ticks returned by [`host_counter_ticks`] into nanoseconds without `u64` overflow.
#[inline]
pub fn counter_ticks_to_ns(ticks: u64) -> u64 {
    imp::counter_ticks_to_ns(ticks)
}

/// Per-thread CPU time consumed by the calling OS thread in nanoseconds (`CLOCK_THREAD_CPUTIME_ID`;
/// `GetThreadTimes` on Windows, which counts whole clock ticks).
#[cfg(windows)]
#[inline]
pub fn current_thread_cpu_ns() -> u64 {
    imp::current_thread_cpu_ns()
}

/// Apply host low-latency scheduling hints to the calling vCPU thread.
#[inline]
pub fn apply_vcpu_thread_qos() -> bool {
    imp::apply_vcpu_thread_qos()
}

/// Query host CPU cache geometry for ACPI `PPTT` table generation.
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[inline]
pub(crate) fn host_cache_geometry() -> crate::acpi::AcpiCacheGeometry {
    #[cfg(target_os = "macos")]
    {
        imp::host_cache_geometry()
    }
    #[cfg(not(target_os = "macos"))]
    {
        crate::acpi::AcpiCacheGeometry::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};
    #[cfg(unix)]
    use std::os::{fd::AsRawFd, unix::net::UnixStream};

    #[test]
    fn host_page_size_is_valid_power_of_two() {
        let page = host_page_size();
        assert!(page >= 4096, "expected page size >= 4096, got {page}");
        assert!(page.is_power_of_two(), "expected power-of-two page size, got {page}");
    }

    #[test]
    fn event_poller_and_wake_pipe_lifecycle() {
        let poller = EventPoller::new().expect("EventPoller::new");
        #[cfg(unix)]
        assert!(poller.raw_fd() >= 0);

        let pipe = WakePipe::new().expect("WakePipe::new");
        let read_token = 0x1111_2222_3333_4444u64;
        poller.register(pipe.read_raw(), read_token, true, false).expect("register read");

        let mut events = [PollEvent::default(); 4];

        // Idle wait with zero timeout and sub-millisecond timeout return 0 events.
        assert_eq!(poller.wait(&mut events, Some(Duration::ZERO)).unwrap(), 0);
        assert_eq!(poller.wait(&mut events, Some(Duration::from_micros(200))).unwrap(), 0);
        assert_eq!(poller.wait(&mut events, Some(Duration::from_millis(10))).unwrap(), 0);

        // Coalesced wake followed by blocking wait (timeout = None -> 0 idle wakeups/s).
        pipe.wake();
        pipe.wake();
        let n = poller.wait(&mut events, None).expect("wait after wake");
        assert_eq!(n, 1);
        assert_eq!(events[0].token, read_token);
        assert!(events[0].readable);
        assert!(!events[0].writable);
        assert!(!events[0].error_or_hup);

        // Draining clears readiness and re-arms coalescing.
        pipe.drain();
        assert_eq!(poller.wait(&mut events, Some(Duration::from_millis(10))).unwrap(), 0);

        pipe.force_wake();
        let n = poller.wait(&mut events, Some(Duration::from_millis(100))).expect("wait after force_wake");
        assert_eq!(n, 1);
        assert_eq!(events[0].token, read_token);
        assert!(events[0].readable);
        pipe.drain();

        // Register writable interest and modify to a new token.
        #[cfg(unix)]
        {
            let write_token = 0xdead_beef_cafe_babeu64;
            poller.register(pipe.write_raw(), 99, false, true).expect("register write fd");
            poller.modify(pipe.write_raw(), write_token, false, true).expect("modify writable");
            let n = poller.wait(&mut events, Some(Duration::from_millis(100))).expect("wait writable");
            assert_eq!(n, 1);
            assert_eq!(events[0].token, write_token);
            assert!(events[0].writable);

            // Deregister active fds, already-removed fds, and invalid fds cleanly.
            poller.deregister(pipe.write_raw()).expect("deregister write fd");
            poller.deregister(pipe.write_raw()).expect("double deregister ignored");
        }
        poller.deregister(pipe.read_raw()).expect("deregister read fd");
        poller.deregister(-1).expect("invalid fd deregister ignored");
        assert_eq!(poller.wait(&mut [], Some(Duration::from_millis(5))).unwrap(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn verify_peer_euid_on_unix_stream_pair() {
        let (a, b) = UnixStream::pair().expect("UnixStream::pair");
        disable_sigpipe(a.as_raw_fd());
        disable_sigpipe(b.as_raw_fd());

        // SAFETY: `geteuid` has no preconditions and never fails.
        let my_uid = unsafe { libc::geteuid() };
        assert_eq!(peer_euid(a.as_raw_fd()).expect("peer_euid a"), my_uid);
        assert_eq!(peer_euid(b.as_raw_fd()).expect("peer_euid b"), my_uid);
        verify_peer_euid(a.as_raw_fd()).expect("verify_peer_euid a");
        verify_peer_euid(b.as_raw_fd()).expect("verify_peer_euid b");
    }

    #[test]
    fn get_random_bytes_fills_over_256_bytes_with_entropy() {
        let mut buf = [0u8; 600];
        get_random_bytes(&mut buf).expect("get_random_bytes(600)");
        assert!(buf[..256].iter().any(|&b| b != 0), "first chunk should contain non-zero entropy");
        assert!(buf[256..512].iter().any(|&b| b != 0), "second chunk should contain non-zero entropy");
        assert!(buf[512..].iter().any(|&b| b != 0), "tail chunk should contain non-zero entropy");

        let mut buf2 = [0u8; 600];
        get_random_bytes(&mut buf2).expect("second get_random_bytes(600)");
        assert_ne!(buf, buf2);

        let _ = get_random_u64().expect("get_random_u64");
    }

    #[cfg(unix)]
    #[test]
    fn create_guest_ram_fd_seals_and_discards_pages() {
        let page = host_page_size();
        let size = 4 * page;
        let fd = create_guest_ram_fd(size).expect("create_guest_ram_fd");
        let raw_fd = fd.as_raw_fd();

        // SAFETY: `raw_fd` is a valid open descriptor owned by `fd`.
        let fd_flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
        assert!(fd_flags >= 0);
        assert_ne!(fd_flags & libc::FD_CLOEXEC, 0, "guest RAM fd must have FD_CLOEXEC");

        let file = File::from(fd);
        let raw_fd = file.as_raw_fd();
        assert_eq!(file.metadata().expect("metadata").len(), size as u64);

        #[cfg(target_os = "linux")]
        {
            // SAFETY: `raw_fd` is an open sealed memfd descriptor.
            let seals = unsafe { libc::fcntl(raw_fd, libc::F_GET_SEALS) };
            assert!(seals >= 0);
            let expected = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
            assert_eq!(seals & expected, expected, "memfd must carry shrink/grow/seal seals");

            // SAFETY: `raw_fd` is sealed against shrink and grow.
            assert_eq!(unsafe { libc::ftruncate(raw_fd, (size / 2) as libc::off_t) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
            // SAFETY: `raw_fd` is sealed against shrink and grow.
            assert_eq!(unsafe { libc::ftruncate(raw_fd, (size * 2) as libc::off_t) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        }

        // SAFETY: `raw_fd` is backed by `size` bytes; create a shared writable mapping.
        let mapped = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                raw_fd,
                0,
            )
        };
        assert_ne!(mapped, libc::MAP_FAILED, "mmap failed: {}", io::Error::last_os_error());
        let ptr = mapped.cast::<u8>();

        // SAFETY: `[ptr, ptr + size)` is a valid page-aligned shared mapping owned by this test.
        unsafe {
            advise_guest_ram(ptr, size);
            core::ptr::write_bytes(ptr, 0x5a, size);
            discard_guest_ram(ptr, size, raw_fd, 0);
        }

        #[cfg(target_os = "linux")]
        {
            // SAFETY: `[ptr, ptr + size)` remains mapped and readable after hole punch/DONTNEED.
            let bytes = unsafe { core::slice::from_raw_parts(ptr, size) };
            assert!(bytes.iter().all(|&b| b == 0), "discarded Linux guest RAM pages must read as zero");
        }

        // SAFETY: `ptr` and `size` match the `mmap` call above.
        unsafe {
            assert_eq!(libc::munmap(mapped, size), 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn anon_reclaim_and_reuse_on_private_mapping() {
        let size = 2 * host_page_size();
        // SAFETY: private anonymous mapping of `size` bytes.
        let mapped = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        assert_ne!(mapped, libc::MAP_FAILED);
        let ptr = mapped.cast::<u8>();

        // SAFETY: `[ptr, ptr + size)` is a valid page-aligned private anonymous mapping.
        unsafe {
            core::ptr::write_bytes(ptr, 0xa5, size);
            advise_anon_reclaim(ptr, size);
            #[cfg(target_os = "linux")]
            {
                let bytes = core::slice::from_raw_parts(ptr, size);
                assert!(bytes.iter().all(|&b| b == 0), "MADV_DONTNEED must zero anonymous pages");
            }
            advise_anon_reuse(ptr, size);
            core::ptr::write_bytes(ptr, 0x3c, size);
            assert_eq!(*ptr, 0x3c);
            assert_eq!(libc::munmap(mapped, size), 0);
        }
    }

    #[test]
    fn file_sync_nocache_punch_hole_and_reflink_on_tempfile() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("disk.raw");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .expect("create tempfile");
        let data = vec![0xaa_u8; 64 * 1024];
        file.write_all(&data).expect("write tempfile");

        configure_disk_nocache(file.as_raw_object(), true);
        configure_disk_nocache(file.as_raw_object(), false);
        sync_file_barrier(&file).expect("sync_file_barrier");
        sync_file_full(&file).expect("sync_file_full");

        assert!(!punch_hole_file(file.as_raw_object(), 4096, 0).expect("zero-len punch_hole"));
        let punched = punch_hole_file(file.as_raw_object(), 4096, 16384).expect("punch_hole_file");
        if punched {
            let mut verify = vec![0u8; data.len()];
            file.seek(SeekFrom::Start(0)).expect("seek");
            file.read_exact(&mut verify).expect("read_exact");
            assert!(verify[..4096].iter().all(|&b| b == 0xaa));
            assert!(verify[4096..20480].iter().all(|&b| b == 0));
            assert!(verify[20480..].iter().all(|&b| b == 0xaa));
        }

        let dst_path = dir.path().join("clone.raw");
        let dst = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&dst_path)
            .expect("create clone tempfile");
        let _ = reflink_file(file.as_raw_object(), dst.as_raw_object()).expect("reflink_file");
    }

    #[test]
    fn monotonic_counter_and_qos_helpers() {
        let t0 = host_counter_ticks();
        let ns0 = counter_ticks_to_ns(t0);
        std::thread::sleep(Duration::from_millis(2));
        let t1 = host_counter_ticks();
        let ns1 = counter_ticks_to_ns(t1);
        assert!(t1 >= t0, "host_counter_ticks moved backwards: {t0} -> {t1}");
        assert!(ns1 >= ns0, "counter_ticks_to_ns moved backwards: {ns0} -> {ns1}");
        #[cfg(target_os = "linux")]
        {
            assert!(t1 > t0, "Linux CLOCK_MONOTONIC should advance across 2ms sleep");
            assert_eq!(ns1, t1);
        }

        let _ = current_thread_cpu_ns();
        #[cfg(target_os = "linux")]
        assert!(apply_vcpu_thread_qos());
    }
}
