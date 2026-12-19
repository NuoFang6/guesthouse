// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared-memory regions (file-backed and anonymous unlinked FDs), non-blocking
//! wake FIFOs, pipes, Unix domain socket listeners, and macOS `kqueue` helpers.

use guesthouse_kosm_bus_proto::{
    KOSM_AUDIO_HDR_OFF, KOSM_BUS_PAGE_SIZE, KOSM_NET_HDR_OFF, KosmAdminPage, KosmAudioHeader,
    KosmNetHeader, KosmNetRingCtrl, KosmRingHdr,
};
use std::ffi::CString;
use std::io;
use std::mem::{align_of, size_of};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

pub(crate) fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains interior NUL"))
}

pub(crate) fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is a valid open file descriptor owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is valid and `FD_CLOEXEC` is a standard descriptor flag.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn set_nonblock(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is a valid open file descriptor owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is valid and `O_NONBLOCK` is a standard status flag.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn set_nosigpipe(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is a valid pipe/socket/FIFO descriptor on macOS.
    if unsafe { libc::fcntl(fd, libc::F_SETNOSIGPIPE, 1) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Non-blocking 1-byte write used for doorbell pipes and wake FIFOs.
/// Ignores `EAGAIN`, `EINTR`, and `EPIPE` (caller tracks peer disconnects separately).
pub(crate) fn write_wake_byte(fd: RawFd, byte: u8) {
    loop {
        // SAFETY: `&byte` points to 1 readable byte and `fd` is non-blocking with F_SETNOSIGPIPE.
        let rc = unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
        if rc >= 0 {
            return;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return;
    }
}

/// 16 KiB-aligned POSIX shared-memory slice mapped with `MAP_SHARED`.
pub struct ShmRegion {
    fd: OwnedFd,
    base: NonNull<u8>,
    size: usize,
    unlink_path: Option<PathBuf>,
}

// SAFETY: `ShmRegion` owns its mapping and fd; concurrent guest/host access to mapped
// headers and ring payloads uses atomic operations or SPSC-synchronized raw pointers.
unsafe impl Send for ShmRegion {}
unsafe impl Sync for ShmRegion {}

impl ShmRegion {
    fn validate_size(size: usize) -> io::Result<()> {
        let page = KOSM_BUS_PAGE_SIZE as usize;
        if size == 0 || !size.is_multiple_of(page) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SHM size must be non-zero and 16 KiB aligned",
            ));
        }
        Ok(())
    }

    fn map_fd(fd: OwnedFd, size: usize, unlink_path: Option<PathBuf>) -> io::Result<Self> {
        // SAFETY: `fd` is a valid writable file descriptor and `size` fits in `off_t`.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } < 0 {
            let err = io::Error::last_os_error();
            if let Some(ref p) = unlink_path {
                let _ = std::fs::remove_file(p);
            }
            return Err(err);
        }

        // SAFETY: `fd` is truncated to `size` bytes; `MAP_SHARED` mapping is unmapped in Drop.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let err = io::Error::last_os_error();
            if let Some(ref p) = unlink_path {
                let _ = std::fs::remove_file(p);
            }
            return Err(err);
        }
        let base = NonNull::new(ptr.cast::<u8>()).ok_or_else(|| {
            // SAFETY: `ptr` was returned by `mmap`.
            unsafe { libc::munmap(ptr, size) };
            io::Error::other("mmap returned null")
        })?;
        Ok(Self { fd, base, size, unlink_path })
    }

    /// Creates a `0600` file-backed SHM slice at `path` (unlinking any stale file first).
    pub fn create_file_backed(path: PathBuf, size: usize) -> io::Result<Self> {
        Self::validate_size(size)?;
        let _ = std::fs::remove_file(&path);
        let c_p = c_path(&path)?;
        // SAFETY: `c_p` is NUL-terminated; O_CREAT|O_EXCL|O_NOFOLLOW avoids following symlinks.
        let raw_fd = unsafe {
            libc::open(
                c_p.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_fd` was just returned by `open`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        Self::map_fd(fd, size, Some(path))
    }

    /// Creates an anonymous unlinked `0600` SHM slice via `mkstemp` + immediate `unlink`
    /// inside `dir`. Supports `ftruncate`, `mmap(MAP_SHARED)`, `SCM_RIGHTS`, and QEMU
    /// `memory_region_init_ram_from_fd` with zero `/dev/shm` name collisions.
    pub fn create_anonymous_unlinked(dir: &Path, prefix: &str, size: usize) -> io::Result<Self> {
        Self::validate_size(size)?;
        let template_path = dir.join(format!(".{prefix}-XXXXXX"));
        let mut buf = template_path.as_os_str().as_bytes().to_vec();
        if buf.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "run_dir contains NUL"));
        }
        buf.push(0);

        // SAFETY: `buf` is a mutable NUL-terminated template ending in `XXXXXX`.
        let raw_fd = unsafe { libc::mkstemp(buf.as_mut_ptr().cast()) };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_fd` was just returned by `mkstemp`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        // Immediately unlink the temporary path so no directory entry remains.
        // SAFETY: `buf` contains the NUL-terminated path populated by `mkstemp`.
        let _ = unsafe { libc::unlink(buf.as_ptr().cast()) };
        set_cloexec(fd.as_raw_fd())?;

        Self::map_fd(fd, size, None)
    }

    #[inline]
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    #[inline]
    #[allow(dead_code)]
    pub fn size(&self) -> usize {
        self.size
    }

    /// Returns a raw pointer to `[offset .. offset + len]` if entirely in bounds.
    #[inline]
    pub fn ptr_at(&self, offset: usize, len: usize) -> Option<*mut u8> {
        let end = offset.checked_add(len)?;
        if end > self.size {
            return None;
        }
        // SAFETY: `offset <= end <= self.size` within the mapped region.
        Some(unsafe { self.base.as_ptr().add(offset) })
    }

    /// Zeroes `[offset .. offset + len]` (used for headers/admin pages while keeping
    /// unused data pages sparse/lazy-faulted).
    pub fn zero_range(&self, offset: usize, len: usize) {
        let ptr = self
            .ptr_at(offset, len)
            .expect("zero_range offset+len exceeds SHM region");
        // SAFETY: `ptr` is valid for `len` writable bytes inside this mapping.
        unsafe { std::ptr::write_bytes(ptr, 0, len) };
    }

    /// Borrows a `KosmRingHdr` at 8-byte-aligned `offset` inside this SHM region.
    ///
    /// # Panics
    /// Panics if `offset` is misaligned or `offset + sizeof(KosmRingHdr) > self.size`.
    #[inline]
    pub fn ring_hdr_at(&self, offset: usize) -> &KosmRingHdr {
        assert!(offset.is_multiple_of(align_of::<KosmRingHdr>()));
        let ptr = self
            .ptr_at(offset, size_of::<KosmRingHdr>())
            .expect("KosmRingHdr offset out of SHM bounds");
        // SAFETY: `self.base` is page-aligned (16 KiB), `offset` is 8-byte aligned,
        // the region stays mapped for `&self`, and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmRingHdr>() }
    }

    /// Borrows `KosmAdminPage` at offset 0 of this SHM region.
    ///
    /// # Panics
    /// Panics if `self.size < sizeof(KosmAdminPage)`.
    #[inline]
    pub fn admin_page(&self) -> &KosmAdminPage {
        let ptr = self
            .ptr_at(0, size_of::<KosmAdminPage>())
            .expect("SHM region smaller than KosmAdminPage");
        // SAFETY: `self.base` is page-aligned (16 KiB >= 8 B), stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmAdminPage>() }
    }

    /// Borrows `KosmNetHeader` at `KOSM_NET_HDR_OFF` (offset 0) inside a 16 MiB Net SHM slice.
    ///
    /// # Panics
    /// Panics if `self.size < sizeof(KosmNetHeader)`.
    #[inline]
    pub fn net_header(&self) -> &KosmNetHeader {
        let ptr = self
            .ptr_at(KOSM_NET_HDR_OFF as usize, size_of::<KosmNetHeader>())
            .expect("SHM region smaller than KosmNetHeader");
        // SAFETY: `self.base` is page-aligned (16 KiB >= 4 B), stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmNetHeader>() }
    }

    /// Borrows `KosmNetRingCtrl` at 8-byte-aligned `offset` inside a Net SHM slice.
    ///
    /// # Panics
    /// Panics if `offset` is misaligned or out of SHM bounds.
    #[inline]
    pub fn net_ring_ctrl_at(&self, offset: usize) -> &KosmNetRingCtrl {
        assert!(offset.is_multiple_of(align_of::<KosmNetRingCtrl>()));
        let ptr = self
            .ptr_at(offset, size_of::<KosmNetRingCtrl>())
            .expect("KosmNetRingCtrl offset out of SHM bounds");
        // SAFETY: `self.base` is page-aligned, `offset` is 8-byte aligned, stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmNetRingCtrl>() }
    }

    /// Borrows `KosmAudioHeader` at `KOSM_AUDIO_HDR_OFF` (offset 0) inside a 2 MiB Audio SHM slice.
    ///
    /// # Panics
    /// Panics if `self.size < sizeof(KosmAudioHeader)`.
    #[inline]
    pub fn audio_header(&self) -> &KosmAudioHeader {
        let ptr = self
            .ptr_at(KOSM_AUDIO_HDR_OFF as usize, size_of::<KosmAudioHeader>())
            .expect("SHM region smaller than KosmAudioHeader");
        // SAFETY: `self.base` is page-aligned (16 KiB >= 8 B), stays mapped for `&self`,
        // and all runtime fields are atomics.
        unsafe { &*ptr.cast::<KosmAudioHeader>() }
    }
}

impl Drop for ShmRegion {
    fn drop(&mut self) {
        // SAFETY: `self.base` and `self.size` were returned by `mmap`.
        unsafe {
            libc::munmap(self.base.as_ptr().cast(), self.size);
        }
        if let Some(ref p) = self.unlink_path {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Non-blocking `0600` FIFO opened `O_RDWR | O_NONBLOCK | O_CLOEXEC` so kqueue never
/// spins on `EV_EOF` when peer writers disconnect and writes never fail with `ENXIO`.
pub struct WakeFifo {
    fd: OwnedFd,
    path: PathBuf,
}

impl WakeFifo {
    pub fn create(path: PathBuf) -> io::Result<Self> {
        let _ = std::fs::remove_file(&path);
        let c_p = c_path(&path)?;
        // SAFETY: `c_p` is NUL-terminated.
        if unsafe { libc::mkfifo(c_p.as_ptr(), 0o600) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `c_p` is the FIFO just created; O_RDWR avoids ENXIO and EOF storms.
        let raw_fd = unsafe {
            libc::open(
                c_p.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_fd < 0 {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_file(&path);
            return Err(err);
        }
        // SAFETY: `raw_fd` was just returned by `open`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let _ = set_nosigpipe(fd.as_raw_fd());
        Ok(Self { fd, path })
    }

    #[inline]
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Drains all currently queued bytes from the FIFO, returning how many were read.
    pub fn drain(&self) -> usize {
        let mut sink = [0u8; 64];
        let mut total = 0usize;
        loop {
            // SAFETY: `sink` is writable for `sink.len()` bytes; fd is non-blocking.
            let n = unsafe { libc::read(self.fd.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) };
            if n > 0 {
                total = total.saturating_add(n as usize);
                continue;
            }
            if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return total;
        }
    }

    /// Reads up to `buf.len()` bytes in one non-blocking call (retrying `EINTR`).
    /// Returns `0` when no bytes are currently available (`EAGAIN`).
    pub fn read_some(&self, buf: &mut [u8]) -> usize {
        loop {
            // SAFETY: `buf` is writable for `buf.len()` bytes; fd is non-blocking.
            let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                return n as usize;
            }
            if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return 0;
        }
    }

    #[inline]
    pub fn write_byte(&self, byte: u8) {
        write_wake_byte(self.fd.as_raw_fd(), byte);
    }
}

impl Drop for WakeFifo {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Non-blocking `CLOEXEC` pipe pair used for doorbell kicks, VDEC IRQs, and thread shutdown.
pub struct PipePair {
    read_end: OwnedFd,
    write_end: OwnedFd,
}

impl PipePair {
    pub fn new() -> io::Result<Self> {
        let mut fds = [-1 as libc::c_int; 2];
        // SAFETY: `fds` points to 2 `c_int` slots.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both descriptors were returned by `pipe`.
        let read_end = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: `fds[1]` is the write end returned by `pipe`.
        let write_end = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        set_cloexec(read_end.as_raw_fd())?;
        set_cloexec(write_end.as_raw_fd())?;
        set_nonblock(read_end.as_raw_fd())?;
        set_nonblock(write_end.as_raw_fd())?;
        set_nosigpipe(write_end.as_raw_fd())?;
        Ok(Self { read_end, write_end })
    }

    #[inline]
    pub fn read_fd(&self) -> RawFd {
        self.read_end.as_raw_fd()
    }

    #[inline]
    pub fn write_fd(&self) -> RawFd {
        self.write_end.as_raw_fd()
    }

    #[inline]
    pub fn kick(&self) {
        write_wake_byte(self.write_end.as_raw_fd(), 1);
    }

    /// Drains all queued wake bytes from the read end. Returns `true` if >= 1 byte was read.
    pub fn drain(&self) -> bool {
        let mut sink = [0u8; 64];
        let mut any = false;
        loop {
            // SAFETY: `sink` is writable for `sink.len()` bytes; read end is non-blocking.
            let n = unsafe {
                libc::read(self.read_end.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len())
            };
            if n > 0 {
                any = true;
                continue;
            }
            if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return any;
        }
    }
}

/// Non-blocking `0600` Unix stream socket listener that removes its path on Drop.
pub struct UnixStreamListener {
    fd: OwnedFd,
    path: PathBuf,
}

impl UnixStreamListener {
    pub fn bind(path: PathBuf) -> io::Result<Self> {
        let path_bytes = path.as_os_str().as_bytes();
        // SAFETY: zeroed sockaddr_un is valid for measuring `sun_path` capacity.
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        if path_bytes.is_empty() || path_bytes.len() >= addr.sun_path.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Unix socket path length invalid ({} bytes)", path_bytes.len()),
            ));
        }
        if path_bytes.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "socket path contains NUL"));
        }

        let _ = std::fs::remove_file(&path);

        // SAFETY: creating an AF_UNIX SOCK_STREAM socket.
        let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_fd` was returned by `socket`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        set_cloexec(fd.as_raw_fd())?;
        set_nonblock(fd.as_raw_fd())?;
        set_nosigpipe(fd.as_raw_fd())?;

        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (dst, &src) in addr.sun_path.iter_mut().zip(path_bytes.iter()) {
            *dst = src as libc::c_char;
        }
        let addr_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1)
            as libc::socklen_t;

        // SAFETY: `addr` is properly initialized for `addr_len` bytes.
        if unsafe { libc::bind(fd.as_raw_fd(), (&addr as *const libc::sockaddr_un).cast(), addr_len) }
            < 0
        {
            return Err(io::Error::last_os_error());
        }

        let c_p = c_path(&path)?;
        // SAFETY: `c_p` is NUL-terminated.
        if unsafe { libc::chmod(c_p.as_ptr(), 0o600) } < 0 {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_file(&path);
            return Err(err);
        }

        // SAFETY: `fd` is a bound AF_UNIX stream socket.
        if unsafe { libc::listen(fd.as_raw_fd(), 8) } < 0 {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_file(&path);
            return Err(err);
        }

        Ok(Self { fd, path })
    }

    #[inline]
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Accepts one pending client connection in non-blocking mode, returning `Ok(None)`
    /// if the backlog is empty (`EAGAIN` / `EWOULDBLOCK`).
    pub fn accept_nonblocking(&self) -> io::Result<Option<OwnedFd>> {
        loop {
            // SAFETY: null address/len pointers are valid for `accept`.
            let raw = unsafe {
                libc::accept(self.fd.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut())
            };
            if raw < 0 {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EAGAIN) => return Ok(None),
                    _ => return Err(err),
                }
            }
            // SAFETY: `raw` is a newly accepted socket descriptor.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            set_cloexec(fd.as_raw_fd())?;
            set_nonblock(fd.as_raw_fd())?;
            set_nosigpipe(fd.as_raw_fd())?;
            return Ok(Some(fd));
        }
    }
}

impl Drop for UnixStreamListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Thin RAII wrapper around a macOS `kqueue` descriptor.
pub struct Kqueue {
    fd: OwnedFd,
}

impl Kqueue {
    pub fn new() -> io::Result<Self> {
        // SAFETY: `kqueue` takes no arguments and returns a new fd or -1.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` was just returned by `kqueue`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        set_cloexec(fd.as_raw_fd())?;
        Ok(Self { fd })
    }

    fn apply_change(&self, fd: RawFd, filter: i16, flags: u16, tag: usize) -> io::Result<()> {
        let kev = libc::kevent {
            ident: fd as libc::uintptr_t,
            filter,
            flags,
            fflags: 0,
            data: 0,
            udata: tag as *mut libc::c_void,
        };
        // SAFETY: `kev` is a valid 1-element change list; null event list/timeout returns immediately.
        let rc = unsafe {
            libc::kevent(
                self.fd.as_raw_fd(),
                &kev,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn add_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply_change(fd, libc::EVFILT_READ, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub fn enable_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply_change(fd, libc::EVFILT_READ, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub fn disable_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply_change(fd, libc::EVFILT_READ, libc::EV_DISABLE, tag)
    }

    pub fn delete_read(&self, fd: RawFd) {
        let _ = self.apply_change(fd, libc::EVFILT_READ, libc::EV_DELETE, 0);
    }

    pub fn add_write(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        self.apply_change(fd, libc::EVFILT_WRITE, libc::EV_ADD | libc::EV_ENABLE, tag)
    }

    pub fn delete_write(&self, fd: RawFd) {
        let _ = self.apply_change(fd, libc::EVFILT_WRITE, libc::EV_DELETE, 0);
    }

    /// Blocks until at least one event arrives, retrying `EINTR`.
    pub fn wait(&self, events: &mut [libc::kevent]) -> io::Result<usize> {
        loop {
            // SAFETY: `events` is a valid mutable slice of `kevent` structs.
            let n = unsafe {
                libc::kevent(
                    self.fd.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    std::ptr::null(),
                )
            };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
}
