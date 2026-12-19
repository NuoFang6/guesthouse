// SPDX-License-Identifier: GPL-2.0-or-later
//! Service 3 (`KOSM_BUS_SVC_FS`): Kosm-FS host backend.
//!
//! Architecture:
//! - Allocates a 26 MiB anonymous unlinked POSIX shared memory region (`shm_open` +
//!   `shm_unlink` + `ftruncate` -> `PROX_FDTYPE_PSHM`) shared with both the guest
//!   (via BAR 4 at `+0x0001_0000`) and the Seatbelt-sandboxed `guesthouse-fsd --shm`
//!   child (which maps only `[0 .. 0x018a_0000)` on FD 3 and never sees guest RAM).
//! - Trailing `[0x0190_0000 .. 0x0191_0000)` holds `KosmFsCtrlHeader` and three
//!   512 B + 64 x 32 B SPSC descriptor rings (`REQ`, `REP`, `NOTIFY`).
//! - Runs a dedicated `kqueue`-driven worker thread (`kosm-fs-io`) bridging guest
//!   `KosmFsReqDesc` -> 24-byte `ghfs_doorbell` pipe -> `guesthouse-fsd --shm` ->
//!   `KosmFsRepDesc` (MSI-X 6) and `GHFS_DB_NOTIFY` -> `KosmFsNotifyDesc` (MSI-X 8).
//! - Runs a native macOS `CoreServices` `FSEvents` watcher outside `fsd`'s Seatbelt
//!   sandbox, pushing relative path invalidations into `ghfs_shm.inval_paths[]` and
//!   forwarding `GHFS_DB_INVAL` doorbells to `guesthouse-fsd`.
//! - Automatically recovers from `guesthouse-fsd` crashes by failing in-flight slots
//!   with `-ECONNRESET`, bumping `ctrl.fsd_epoch` & `ctrl.host_restarts`, asserting
//!   MSI-X 0 and MSI-X 6, and respawning `guesthouse-fsd --shm` on the same SHM FD.

use crate::shm::{Kqueue, PipePair, set_cloexec, set_nonblock, set_nosigpipe};
use crate::{FsConfig, HostCallbacks};
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_FS_SIZE, KOSM_BUS_MSIX_ADMIN, KOSM_BUS_MSIX_FS_NOTIFY, KOSM_BUS_MSIX_FS_REP,
    KOSM_BUS_MSIX_NONE, KOSM_BUS_PAGE_SIZE, KOSM_BUS_RING_F_GUEST_TO_HOST,
    KOSM_BUS_RING_F_HOST_TO_GUEST, KOSM_BUS_RING_F_IRQ_COALESCE, KOSM_BUS_RING_MAGIC,
    KOSM_BUS_RING_VERSION, KOSM_BUS_SVC_FS, KOSM_FS_CTRL_MAGIC, KOSM_FS_CTRL_OFF,
    KOSM_FS_CTRL_VERSION, KOSM_FS_DEPTH, KOSM_FS_F_NOFLUSH, KOSM_FS_F_PROJECT,
    KOSM_FS_F_QUARANTINE, KOSM_FS_F_WRITABLE, KOSM_FS_GHFS_HDR_OFF, KOSM_FS_GHFS_JUMBO_OFF,
    KOSM_FS_GHFS_NOTIFY_BUFS_OFF, KOSM_FS_GHFS_SHM_MAGIC, KOSM_FS_GHFS_SHM_VERSION, KOSM_FS_GHFS_SLOTS_OFF, KOSM_FS_INVAL_PATH_MAX, KOSM_FS_INVAL_RING,
    KOSM_FS_JUMBO_BYTES, KOSM_FS_MAX_READ, KOSM_FS_MAX_WRITE, KOSM_FS_NOTIFY_BYTES,
    KOSM_FS_NOTIFY_RING, KOSM_FS_NOTIFY_RING_OFF, KOSM_FS_NUM_QUEUES, KOSM_FS_QUEUE_NOTIFY,
    KOSM_FS_QUEUE_REQ, KOSM_FS_REP_F_JUMBO, KOSM_FS_REP_RING_OFF, KOSM_FS_REQ_F_FORGET,
    KOSM_FS_REQ_F_JUMBO, KOSM_FS_REQ_RING_OFF, KOSM_FS_RING_CAPACITY, KOSM_FS_RING_DESC_OFF,
    KOSM_FS_RING_REGION_SIZE, KOSM_FS_SLOT_BYTES, KOSM_IRQ_ALWAYS, KOSM_IRQ_ARMED,
    KosmFsCtrlHeader, KosmFsNotifyDesc, KosmFsRepDesc, KosmFsReqDesc, KosmRingHdr, RingGeometry,
    dekker_clear_sleeping, dekker_mark_sleeping, doorbell_offset, fs_inval_path_offset,
    fs_slot_offset, irq_try_fire,
};
use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::mem::{align_of, offset_of, size_of};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, addr_of};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Wire constants mirroring qemu/mac/virtiofs/wire.h
// ---------------------------------------------------------------------------

const GHFS_SHM_FD: c_int = 3;
const GHFS_MAX_CACHE_MS: u32 = 5_000;

const FUSE_IN_HEADER_LEN: u32 = 40;
const FUSE_OUT_HEADER_LEN: u32 = 16;
const FUSE_WRITE_IN_LEN: u32 = 40;
/// Exact `sizeof(struct ghfs_request)` from `qemu/mac/virtiofs/wire.h`.
const GHFS_MAX_REQ_LEN: u32 = FUSE_IN_HEADER_LEN + FUSE_WRITE_IN_LEN + KOSM_FS_MAX_WRITE;

const GHFS_DB_REQ: u8 = 1;
const GHFS_DB_REP: u8 = 2;
const GHFS_DB_INVAL: u8 = 3;
const GHFS_DB_NOTIFY: u8 = 4;

const GHFS_DB_FLAG_JUMBO: u8 = 1 << 0;
const GHFS_DB_FLAG_FORGET: u8 = 1 << 1;
const GHFS_DB_FLAG_FULL_INVAL: u8 = 1 << 2;
const GHFS_DB_FLAG_REMOVED: u8 = 1 << 3;

// Linux wire errnos (negative values returned in KosmFsRepDesc::error).
const LINUX_EBUSY: i32 = -16;
const LINUX_ENODEV: i32 = -19;
const LINUX_EINVAL: i32 = -22;
const LINUX_ECONNRESET: i32 = -104;

// kqueue udata tags
const TAG_STOP: usize = 1;
const TAG_DB_REQ: usize = 2;
const TAG_DB_NOTIFY: usize = 3;
const TAG_INVAL: usize = 4;
const TAG_FSD_REP: usize = 5;
const TAG_FSD_REQ: usize = 6;

const INVAL_QUEUE_CAP: usize = 64;
const TX_QUEUE_CAP: usize = (KOSM_FS_DEPTH + KOSM_FS_INVAL_RING + 32) as usize;
const RESPAWN_INITIAL_BACKOFF_MS: u64 = 50;
const RESPAWN_MAX_BACKOFF_MS: u64 = 500;
const HEALTHY_UPTIME_MS: u64 = 2_000;

/// Exact mirror of `struct ghfs_doorbell` in `qemu/mac/virtiofs/wire.h` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GhfsDoorbell {
    token: u64,
    len: u32,
    error: i32,
    slot: u16,
    kind: u8,
    flags: u8,
    aux: u32,
}

/// Exact mirror of `struct ghfs_shm_header` at offset 0 of `struct ghfs_shm`.
#[repr(C)]
struct GhfsShmHeader {
    magic: AtomicU64,
    version: AtomicU32,
    depth: AtomicU32,
    slot_bytes: AtomicU32,
    jumbo_bytes: AtomicU32,
    host_epoch: AtomicU64,
    fsd_epoch: AtomicU64,
    inval_consumed: AtomicU64,
    inval_dropped: AtomicU64,
    notify_consumed: AtomicU64,
    notify_emitted: AtomicU64,
    notify_dropped: AtomicU64,
}

/// Exact mirror of `struct fuse_out_header` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct FuseOutHeader {
    len: u32,
    error: i32,
    unique: u64,
}

const _: () = {
    assert!(size_of::<GhfsDoorbell>() == 24);
    assert!(align_of::<GhfsDoorbell>() == 8);
    assert!(offset_of!(GhfsDoorbell, token) == 0);
    assert!(offset_of!(GhfsDoorbell, len) == 8);
    assert!(offset_of!(GhfsDoorbell, error) == 12);
    assert!(offset_of!(GhfsDoorbell, slot) == 16);
    assert!(offset_of!(GhfsDoorbell, kind) == 18);
    assert!(offset_of!(GhfsDoorbell, flags) == 19);
    assert!(offset_of!(GhfsDoorbell, aux) == 20);

    assert!(size_of::<GhfsShmHeader>() == 80);
    assert!(align_of::<GhfsShmHeader>() == 8);
    assert!(offset_of!(GhfsShmHeader, magic) == 0);
    assert!(offset_of!(GhfsShmHeader, version) == 8);
    assert!(offset_of!(GhfsShmHeader, depth) == 12);
    assert!(offset_of!(GhfsShmHeader, slot_bytes) == 16);
    assert!(offset_of!(GhfsShmHeader, jumbo_bytes) == 20);
    assert!(offset_of!(GhfsShmHeader, host_epoch) == 24);
    assert!(offset_of!(GhfsShmHeader, fsd_epoch) == 32);
    assert!(offset_of!(GhfsShmHeader, inval_consumed) == 40);
    assert!(offset_of!(GhfsShmHeader, inval_dropped) == 48);
    assert!(offset_of!(GhfsShmHeader, notify_consumed) == 56);
    assert!(offset_of!(GhfsShmHeader, notify_emitted) == 64);
    assert!(offset_of!(GhfsShmHeader, notify_dropped) == 72);

    assert!(size_of::<FuseOutHeader>() == FUSE_OUT_HEADER_LEN as usize);
    assert!(GHFS_MAX_REQ_LEN <= KOSM_FS_SLOT_BYTES);
};

// ---------------------------------------------------------------------------
// Darwin POSIX Spawn Extensions & CoreServices FSEvents FFI
// ---------------------------------------------------------------------------

unsafe extern "C" {
    fn posix_spawn_file_actions_addchdir_np(
        file_actions: *mut libc::posix_spawn_file_actions_t,
        path: *const c_char,
    ) -> c_int;
    fn posix_spawn_file_actions_addinherit_np(
        file_actions: *mut libc::posix_spawn_file_actions_t,
        filedes: c_int,
    ) -> c_int;
}

type CFAllocatorRef = *const c_void;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;
type FSEventStreamRef = *mut c_void;
type ConstFSEventStreamRef = *const c_void;
type DispatchQueue = *mut c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW: u64 = 0xffff_ffff_ffff_ffff;
const K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER: u32 = 0x0000_0002;
const K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS: u32 = 0x0000_0010;

const K_FS_EVENT_FLAG_MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
const K_FS_EVENT_FLAG_USER_DROPPED: u32 = 0x0000_0002;
const K_FS_EVENT_FLAG_KERNEL_DROPPED: u32 = 0x0000_0004;
const K_FS_EVENT_FLAG_EVENT_IDS_WRAPPED: u32 = 0x0000_0008;
const K_FS_EVENT_FLAG_ROOT_CHANGED: u32 = 0x0000_0020;
const K_FS_EVENT_FLAG_ITEM_CREATED: u32 = 0x0000_0100;
const K_FS_EVENT_FLAG_ITEM_REMOVED: u32 = 0x0000_0200;
const K_FS_EVENT_FLAG_ITEM_INODE_META_MOD: u32 = 0x0000_0400;
const K_FS_EVENT_FLAG_ITEM_RENAMED: u32 = 0x0000_0800;
const K_FS_EVENT_FLAG_ITEM_MODIFIED: u32 = 0x0000_1000;
const K_FS_EVENT_FLAG_ITEM_CHANGE_OWNER: u32 = 0x0000_4000;
const K_FS_EVENT_FLAG_ITEM_XATTR_MOD: u32 = 0x0000_8000;

type FSEventStreamCallback = unsafe extern "C" fn(
    stream_ref: ConstFSEventStreamRef,
    client_callback_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    event_ids: *const u64,
);

#[repr(C)]
struct FSEventStreamContext {
    version: libc::c_long,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

#[repr(C)]
struct CFArrayCallBacks {
    _opaque: [usize; 6],
}

unsafe extern "C" {
    static kCFTypeArrayCallBacks: CFArrayCallBacks;

    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFArrayCreate(
        allocator: CFAllocatorRef,
        values: *const *const c_void,
        num_values: libc::c_long,
        call_backs: *const CFArrayCallBacks,
    ) -> CFArrayRef;
    fn CFRelease(cf: CFTypeRef);

    fn FSEventStreamCreate(
        allocator: CFAllocatorRef,
        callback: FSEventStreamCallback,
        context: *mut FSEventStreamContext,
        paths_to_watch: CFArrayRef,
        since_when: u64,
        latency: f64,
        flags: u32,
    ) -> FSEventStreamRef;
    fn FSEventStreamSetDispatchQueue(stream_ref: FSEventStreamRef, q: DispatchQueue);
    fn FSEventStreamStart(stream_ref: FSEventStreamRef) -> u8;
    fn FSEventStreamStop(stream_ref: FSEventStreamRef);
    fn FSEventStreamInvalidate(stream_ref: FSEventStreamRef);
    fn FSEventStreamRelease(stream_ref: FSEventStreamRef);

    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> DispatchQueue;
    fn dispatch_sync_f(
        queue: DispatchQueue,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
    fn dispatch_release(object: DispatchQueue);
}

// ---------------------------------------------------------------------------
// Anonymous Unlinked POSIX SHM (PROX_FDTYPE_PSHM)
// ---------------------------------------------------------------------------

/// Moves `fd` to an available descriptor `>= min_fd` with `FD_CLOEXEC` set and
/// closes the original descriptor.
fn move_fd_above(fd: OwnedFd, min_fd: c_int) -> io::Result<OwnedFd> {
    // SAFETY: `fd` is a valid open descriptor owned by this function.
    let duped = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, min_fd) };
    if duped < 0 {
        return Err(io::Error::last_os_error());
    }
    drop(fd);
    // SAFETY: `duped` was just created by `fcntl(F_DUPFD_CLOEXEC)`.
    Ok(unsafe { OwnedFd::from_raw_fd(duped) })
}

/// 16 KiB-aligned anonymous unlinked POSIX shared memory (`PROX_FDTYPE_PSHM`)
/// created with `shm_open` + `shm_unlink` + `ftruncate` + `mmap(MAP_SHARED)`.
struct PshmRegion {
    fd: OwnedFd,
    base: NonNull<u8>,
    size: usize,
}

// SAFETY: `PshmRegion` owns its POSIX shm mapping and FD; shared headers and ring
// indices use atomic operations or SPSC acquire/release synchronization.
unsafe impl Send for PshmRegion {}
unsafe impl Sync for PshmRegion {}

impl PshmRegion {
    fn create_unlinked(size: usize) -> io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let page = KOSM_BUS_PAGE_SIZE as usize;
        if size == 0 || !size.is_multiple_of(page) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "POSIX SHM size must be non-zero and 16 KiB aligned",
            ));
        }

        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let mut raw_fd = -1;
        let mut last_err = None;

        // Darwin PSHMNAMLEN is 31 bytes (including leading '/').
        for attempt in 0u32..32 {
            let name = format!("/kfs_{:x}_{:x}_{:x}", pid, seq & 0xffff, attempt);
            let c_name = CString::new(name)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid shm name"))?;
            // SAFETY: `c_name` is a valid NUL-terminated POSIX shm name (< 31 bytes);
            // on Darwin `shm_open` takes `(const char *, int, mode_t)` via varargs (`c_uint` promoted).
            let fd = unsafe {
                libc::shm_open(
                    c_name.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                    0o600 as libc::c_uint,
                )
            };
            if fd >= 0 {
                // Immediately unlink so no name remains in the global POSIX shm namespace.
                // SAFETY: `c_name` was just created by `shm_open`.
                let _ = unsafe { libc::shm_unlink(c_name.as_ptr()) };
                raw_fd = fd;
                break;
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EEXIST) {
                last_err = Some(err);
                continue;
            }
            return Err(err);
        }

        if raw_fd < 0 {
            return Err(last_err.unwrap_or_else(|| io::Error::other("shm_open failed")));
        }

        // SAFETY: `raw_fd` was returned by `shm_open`.
        let initial_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        set_cloexec(initial_fd.as_raw_fd())?;
        // Keep the SHM FD strictly above GHFS_SHM_FD (3) so posix_spawn dup2 never collides.
        let fd = move_fd_above(initial_fd, GHFS_SHM_FD + 1)?;

        // SAFETY: `fd` is a newly created writable POSIX shm fd; Darwin allows one `ftruncate`.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } < 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: `fd` is truncated to `size` bytes; unmapped in Drop.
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
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(ptr.cast::<u8>()).ok_or_else(|| {
            // SAFETY: `ptr` was returned by `mmap`.
            unsafe { libc::munmap(ptr, size) };
            io::Error::other("mmap returned null")
        })?;

        Ok(Self { fd, base, size })
    }

    #[inline]
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    #[inline]
    fn ptr_at(&self, offset: usize, len: usize) -> Option<*mut u8> {
        let end = offset.checked_add(len)?;
        if end > self.size {
            return None;
        }
        // SAFETY: `offset <= end <= self.size` within the mapped region.
        Some(unsafe { self.base.as_ptr().add(offset) })
    }

    fn zero_range(&self, offset: usize, len: usize) {
        let ptr = self
            .ptr_at(offset, len)
            .expect("zero_range offset+len exceeds FS SHM region");
        // SAFETY: `ptr` is valid for `len` writable bytes inside this mapping.
        unsafe { std::ptr::write_bytes(ptr, 0, len) };
    }

    #[inline]
    fn ghfs_hdr(&self) -> &GhfsShmHeader {
        let ptr = self
            .ptr_at(KOSM_FS_GHFS_HDR_OFF as usize, size_of::<GhfsShmHeader>())
            .expect("FS SHM smaller than GhfsShmHeader");
        // SAFETY: offset 0 is page-aligned (>= 8 B), stays mapped for `&self`, fields are atomic.
        unsafe { &*ptr.cast::<GhfsShmHeader>() }
    }

    #[inline]
    fn ctrl_hdr(&self) -> &KosmFsCtrlHeader {
        let ptr = self
            .ptr_at(KOSM_FS_CTRL_OFF as usize, size_of::<KosmFsCtrlHeader>())
            .expect("FS SHM smaller than KosmFsCtrlHeader");
        // SAFETY: `KOSM_FS_CTRL_OFF` is 16 KiB aligned (>= 8 B), stays mapped for `&self`.
        unsafe { &*ptr.cast::<KosmFsCtrlHeader>() }
    }

    #[inline]
    fn ring_hdr_at(&self, offset: u32) -> &KosmRingHdr {
        let off = offset as usize;
        assert!(off.is_multiple_of(align_of::<KosmRingHdr>()));
        let ptr = self
            .ptr_at(off, size_of::<KosmRingHdr>())
            .expect("FS ring header offset out of bounds");
        // SAFETY: `offset` is 16 KiB aligned (>= 8 B), stays mapped for `&self`.
        unsafe { &*ptr.cast::<KosmRingHdr>() }
    }

    #[inline]
    fn req_desc_at(&self, idx: u64) -> *const KosmFsReqDesc {
        let slot = (idx & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
        let off = KOSM_FS_REQ_RING_OFF as usize
            + KOSM_FS_RING_DESC_OFF as usize
            + slot * size_of::<KosmFsReqDesc>();
        self.ptr_at(off, size_of::<KosmFsReqDesc>())
            .expect("req desc out of bounds")
            .cast()
    }

    #[inline]
    fn rep_desc_at(&self, idx: u64) -> *mut KosmFsRepDesc {
        let slot = (idx & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
        let off = KOSM_FS_REP_RING_OFF as usize
            + KOSM_FS_RING_DESC_OFF as usize
            + slot * size_of::<KosmFsRepDesc>();
        self.ptr_at(off, size_of::<KosmFsRepDesc>())
            .expect("rep desc out of bounds")
            .cast()
    }

    #[inline]
    fn notify_desc_at(&self, idx: u64) -> *mut KosmFsNotifyDesc {
        let slot = (idx & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
        let off = KOSM_FS_NOTIFY_RING_OFF as usize
            + KOSM_FS_RING_DESC_OFF as usize
            + slot * size_of::<KosmFsNotifyDesc>();
        self.ptr_at(off, size_of::<KosmFsNotifyDesc>())
            .expect("notify desc out of bounds")
            .cast()
    }

    #[inline]
    fn slot_ptr(&self, slot: u16) -> Option<*mut u8> {
        let off = fs_slot_offset(slot)? as usize;
        self.ptr_at(off, KOSM_FS_SLOT_BYTES as usize)
    }

    #[inline]
    fn inval_path_ptr(&self, slot: u16) -> Option<*mut u8> {
        let off = fs_inval_path_offset(slot)? as usize;
        self.ptr_at(off, KOSM_FS_INVAL_PATH_MAX as usize)
    }
}

impl Drop for PshmRegion {
    fn drop(&mut self) {
        // SAFETY: `self.base` and `self.size` were returned by `mmap`.
        unsafe {
            libc::munmap(self.base.as_ptr().cast(), self.size);
        }
    }
}

// ---------------------------------------------------------------------------
// Seatbelt `guesthouse-fsd --shm` Child Process Management
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct FsdSpawnSpec {
    fsd_bin: PathBuf,
    share_path: PathBuf,
    mode_arg: &'static str,
    cache_ms: u32,
}

struct FsdChild {
    pid: libc::pid_t,
    req_tx: OwnedFd,
    rep_rx: OwnedFd,
    started_at: Instant,
}

impl FsdChild {
    fn spawn(spec: &FsdSpawnSpec, shm_fd: RawFd) -> io::Result<Self> {
        let c_bin = CString::new(spec.fsd_bin.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "fsd_bin contains NUL"))?;
        let c_share = CString::new(spec.share_path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "share_path contains NUL"))?;
        let c_shm_flag = CString::new("--shm").expect("static");
        let c_mode = CString::new(spec.mode_arg).expect("static");
        let c_cache = if spec.cache_ms > 0 {
            Some(CString::new(spec.cache_ms.to_string()).expect("digits"))
        } else {
            None
        };

        let mut req_fds = [-1 as c_int; 2];
        let mut rep_fds = [-1 as c_int; 2];
        // SAFETY: `req_fds` and `rep_fds` are 2-element `c_int` arrays.
        if unsafe { libc::pipe(req_fds.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `req_fds` were created by `pipe`.
        let req_r_raw = unsafe { OwnedFd::from_raw_fd(req_fds[0]) };
        // SAFETY: `req_fds[1]` was created by `pipe`.
        let req_w_raw = unsafe { OwnedFd::from_raw_fd(req_fds[1]) };

        // SAFETY: `rep_fds` is a 2-element `c_int` array.
        if unsafe { libc::pipe(rep_fds.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `rep_fds[0]` was created by `pipe`.
        let rep_r_raw = unsafe { OwnedFd::from_raw_fd(rep_fds[0]) };
        // SAFETY: `rep_fds[1]` was created by `pipe`.
        let rep_w_raw = unsafe { OwnedFd::from_raw_fd(rep_fds[1]) };

        // Move all 4 pipe ends strictly above FD 3 so adddup2(0/1/3) cannot collide.
        let req_r = move_fd_above(req_r_raw, GHFS_SHM_FD + 1)?;
        let req_w = move_fd_above(req_w_raw, GHFS_SHM_FD + 1)?;
        let rep_r = move_fd_above(rep_r_raw, GHFS_SHM_FD + 1)?;
        let rep_w = move_fd_above(rep_w_raw, GHFS_SHM_FD + 1)?;

        set_nonblock(req_w.as_raw_fd())?;
        set_nosigpipe(req_w.as_raw_fd())?;
        set_nonblock(rep_r.as_raw_fd())?;

        // Ensure shm_fd is also strictly above FD 3 (guaranteed by PshmRegion::create_unlinked).
        debug_assert!(shm_fd > GHFS_SHM_FD);

        let mut argv_ptrs: Vec<*mut c_char> = vec![
            c_bin.as_ptr().cast_mut(),
            c_shm_flag.as_ptr().cast_mut(),
            c_mode.as_ptr().cast_mut(),
            c_share.as_ptr().cast_mut(),
        ];
        if let Some(ref c_ms) = c_cache {
            argv_ptrs.push(c_ms.as_ptr().cast_mut());
        }
        argv_ptrs.push(std::ptr::null_mut());
        let env_ptrs: [*mut c_char; 1] = [std::ptr::null_mut()];

        let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
        let mut fa: libc::posix_spawn_file_actions_t = std::ptr::null_mut();

        // SAFETY: `attr` is initialized and always destroyed before returning.
        let mut rc = unsafe { libc::posix_spawnattr_init(&mut attr) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        // SAFETY: `attr` is initialized.
        rc = unsafe {
            libc::posix_spawnattr_setflags(&mut attr, libc::POSIX_SPAWN_CLOEXEC_DEFAULT as i16)
        };
        if rc != 0 {
            // SAFETY: `attr` was initialized.
            unsafe { libc::posix_spawnattr_destroy(&mut attr) };
            return Err(io::Error::from_raw_os_error(rc));
        }

        // SAFETY: `fa` is initialized and always destroyed before returning.
        rc = unsafe { libc::posix_spawn_file_actions_init(&mut fa) };
        if rc != 0 {
            // SAFETY: `attr` was initialized.
            unsafe { libc::posix_spawnattr_destroy(&mut attr) };
            return Err(io::Error::from_raw_os_error(rc));
        }

        let mut pid: libc::pid_t = -1;
        // SAFETY: all source descriptors (`req_r`, `rep_w`, `shm_fd`) are open and > 3;
        // `c_bin`, `argv_ptrs`, and `env_ptrs` are NUL-terminated for the duration of `posix_spawn`.
        unsafe {
            if rc == 0 {
                rc = posix_spawn_file_actions_addchdir_np(&mut fa, c"/".as_ptr());
            }
            if rc == 0 {
                rc = libc::posix_spawn_file_actions_adddup2(
                    &mut fa,
                    req_r.as_raw_fd(),
                    libc::STDIN_FILENO,
                );
            }
            if rc == 0 {
                rc = libc::posix_spawn_file_actions_adddup2(
                    &mut fa,
                    rep_w.as_raw_fd(),
                    libc::STDOUT_FILENO,
                );
            }
            if rc == 0 {
                rc = posix_spawn_file_actions_addinherit_np(&mut fa, libc::STDERR_FILENO);
            }
            if rc == 0 {
                rc = libc::posix_spawn_file_actions_adddup2(&mut fa, shm_fd, GHFS_SHM_FD);
            }
            if rc == 0 {
                rc = libc::posix_spawn(
                    &mut pid,
                    c_bin.as_ptr(),
                    &fa,
                    &attr,
                    argv_ptrs.as_ptr(),
                    env_ptrs.as_ptr(),
                );
            }
            libc::posix_spawn_file_actions_destroy(&mut fa);
            libc::posix_spawnattr_destroy(&mut attr);
        }

        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }

        // Child ends (`req_r`, `rep_w`) close automatically on drop here.
        Ok(Self { pid, req_tx: req_w, rep_rx: rep_r, started_at: Instant::now() })
    }

    fn terminate_and_reap(self) {
        let pid = self.pid;
        // Close pipes first so child sees EOF on stdin and can exit cleanly on its own.
        drop(self.req_tx);
        drop(self.rep_rx);

        if pid <= 0 {
            return;
        }
        if waitpid_bounded(pid, Duration::from_millis(100)) {
            return;
        }
        // SAFETY: `pid` is our child process, not yet reaped.
        let _ = unsafe { libc::kill(pid, libc::SIGTERM) };
        if waitpid_bounded(pid, Duration::from_millis(200)) {
            return;
        }
        // SAFETY: `pid` did not exit after SIGTERM; force kill before blocking waitpid.
        let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
        let mut status: c_int = 0;
        loop {
            // SAFETY: `pid` is our unreaped child process.
            let r = unsafe { libc::waitpid(pid, &mut status, 0) };
            if r < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
    }
}

fn waitpid_bounded(pid: libc::pid_t, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut status: c_int = 0;
    loop {
        // SAFETY: `pid` is our unreaped child process.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid || (r < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

// ---------------------------------------------------------------------------
// Native macOS CoreServices FSEvents Watcher
// ---------------------------------------------------------------------------

struct InvalEvent {
    path: Vec<u8>,
    flags: u8,
}

#[derive(Default)]
struct InvalQueue {
    events: VecDeque<InvalEvent>,
    overflow: bool,
}

struct WatchContext {
    root: Vec<u8>,
    shm: Arc<PshmRegion>,
    inval_queue: Arc<Mutex<InvalQueue>>,
    inval_pipe: Arc<PipePair>,
}

struct FsEventWatcher {
    stream: FSEventStreamRef,
    queue: DispatchQueue,
    ctx_ptr: *mut WatchContext,
}

// SAFETY: `FsEventWatcher` owns its GCD queue and FSEventStream; its raw pointers
// are never accessed via `&self` and are only torn down synchronously in `Drop` (`&mut self`).
unsafe impl Send for FsEventWatcher {}
unsafe impl Sync for FsEventWatcher {}

unsafe extern "C" fn watch_drain_noop(_unused: *mut c_void) {}

unsafe extern "C" fn fsevents_callback(
    _stream_ref: ConstFSEventStreamRef,
    client_callback_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    _event_ids: *const u64,
) {
    if client_callback_info.is_null() || event_paths.is_null() || event_flags.is_null() {
        return;
    }
    // SAFETY: `client_callback_info` is a live `WatchContext` kept alive until
    // `dispatch_sync_f` drains this serial queue in `FsEventWatcher::drop`.
    let ctx = unsafe { &*client_callback_info.cast::<WatchContext>() };
    let paths_ptr = event_paths.cast::<*const c_char>();
    let mut kicked = false;

    for i in 0..num_events {
        // SAFETY: `i < num_events` per CoreServices FSEvents contract.
        let f = unsafe { *event_flags.add(i) };
        let mut is_full = (f
            & (K_FS_EVENT_FLAG_MUST_SCAN_SUBDIRS
                | K_FS_EVENT_FLAG_USER_DROPPED
                | K_FS_EVENT_FLAG_KERNEL_DROPPED
                | K_FS_EVENT_FLAG_EVENT_IDS_WRAPPED
                | K_FS_EVENT_FLAG_ROOT_CHANGED))
            != 0;
        let is_removed = (f & (K_FS_EVENT_FLAG_ITEM_REMOVED | K_FS_EVENT_FLAG_ITEM_RENAMED)) != 0;
        let is_modified = (f
            & (K_FS_EVENT_FLAG_ITEM_CREATED
                | K_FS_EVENT_FLAG_ITEM_MODIFIED
                | K_FS_EVENT_FLAG_ITEM_INODE_META_MOD
                | K_FS_EVENT_FLAG_ITEM_XATTR_MOD
                | K_FS_EVENT_FLAG_ITEM_CHANGE_OWNER))
            != 0;

        if !is_full && !is_removed && !is_modified {
            continue;
        }

        // SAFETY: `i < num_events` and `paths_ptr[i]` is a NUL-terminated C path string.
        let raw_path = unsafe { *paths_ptr.add(i) };
        let mut rel: &[u8] = &[];
        if !raw_path.is_null() {
            // SAFETY: `raw_path` is a valid C string provided by CoreServices.
            let p_bytes = unsafe { CStr::from_ptr(raw_path) }.to_bytes();
            if p_bytes.starts_with(&ctx.root) {
                let tail = &p_bytes[ctx.root.len()..];
                if tail.is_empty() {
                    is_full = true;
                } else if tail[0] == b'/' {
                    let mut trimmed = &tail[1..];
                    while trimmed.last() == Some(&b'/') {
                        trimmed = &trimmed[..trimmed.len() - 1];
                    }
                    rel = trimmed;
                } else if !is_full {
                    continue;
                }
            } else if !is_full {
                continue;
            }
        } else if !is_full {
            continue;
        }

        ctx.shm.ghfs_hdr().host_epoch.fetch_add(1, Ordering::Release);

        if let Ok(mut q) = ctx.inval_queue.lock() {
            if is_full
                || rel.is_empty()
                || rel.len() >= KOSM_FS_INVAL_PATH_MAX as usize
                || q.events.len() >= INVAL_QUEUE_CAP
            {
                q.overflow = true;
            } else {
                q.events.push_back(InvalEvent {
                    path: rel.to_vec(),
                    flags: if is_removed { GHFS_DB_FLAG_REMOVED } else { 0 },
                });
            }
        }
        kicked = true;
    }

    if kicked {
        ctx.inval_pipe.kick();
    }
}

impl FsEventWatcher {
    fn start(
        share_path: &Path,
        shm: Arc<PshmRegion>,
        inval_queue: Arc<Mutex<InvalQueue>>,
        inval_pipe: Arc<PipePair>,
    ) -> Option<Self> {
        let raw_bytes = share_path.as_os_str().as_bytes();
        if raw_bytes.len() < 2 || raw_bytes[0] != b'/' {
            return None;
        }
        let c_share = CString::new(raw_bytes).ok()?;

        // Canonicalize root via open + F_GETPATH (matching guesthouse-fs-watch.c so
        // /tmp -> /private/tmp matches CoreServices event paths).
        // SAFETY: `c_share` is a valid NUL-terminated path.
        let dir_fd = unsafe {
            libc::open(c_share.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
        };
        if dir_fd < 0 {
            return None;
        }
        // SAFETY: `dir_fd` was returned by `open`.
        let dir_fd = unsafe { OwnedFd::from_raw_fd(dir_fd) };
        let mut path_buf = [0u8; libc::PATH_MAX as usize];
        // SAFETY: `path_buf` has size `PATH_MAX` as required by Darwin `F_GETPATH`.
        if unsafe { libc::fcntl(dir_fd.as_raw_fd(), libc::F_GETPATH, path_buf.as_mut_ptr()) } != 0 {
            return None;
        }
        drop(dir_fd);

        let nul_pos = path_buf.iter().position(|&b| b == 0)?;
        let mut root = path_buf[..nul_pos].to_vec();
        while root.len() > 1 && root.last() == Some(&b'/') {
            root.pop();
        }
        let c_root = CString::new(root.clone()).ok()?;

        // SAFETY: `c_root` is NUL-terminated UTF-8/POSIX path; CF objects released on all paths.
        let cf_root = unsafe {
            CFStringCreateWithCString(std::ptr::null(), c_root.as_ptr(), K_CF_STRING_ENCODING_UTF8)
        };
        if cf_root.is_null() {
            return None;
        }
        // SAFETY: `cf_root` is a valid CFStringRef; `kCFTypeArrayCallBacks` is a CF static.
        let cf_paths = unsafe {
            CFArrayCreate(
                std::ptr::null(),
                &cf_root,
                1,
                addr_of!(kCFTypeArrayCallBacks),
            )
        };
        // SAFETY: `cf_root` is retained by `cf_paths` (or we are aborting).
        unsafe { CFRelease(cf_root) };
        if cf_paths.is_null() {
            return None;
        }

        let ctx_ptr = Box::into_raw(Box::new(WatchContext {
            root,
            shm,
            inval_queue,
            inval_pipe,
        }));

        let mut fs_ctx = FSEventStreamContext {
            version: 0,
            info: ctx_ptr.cast(),
            retain: std::ptr::null(),
            release: std::ptr::null(),
            copy_description: std::ptr::null(),
        };

        // NoDefer delivers the first change immediately; 5 ms latency coalesces bursts.
        // SAFETY: `fs_ctx` is copied by CoreServices; `cf_paths` is a valid CFArrayRef.
        let stream = unsafe {
            FSEventStreamCreate(
                std::ptr::null(),
                fsevents_callback,
                &mut fs_ctx,
                cf_paths,
                K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW,
                0.005,
                K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS | K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER,
            )
        };
        // SAFETY: `cf_paths` is no longer needed after `FSEventStreamCreate`.
        unsafe { CFRelease(cf_paths) };
        if stream.is_null() {
            // SAFETY: `stream` failed to create, so no callback can reference `ctx_ptr`.
            drop(unsafe { Box::from_raw(ctx_ptr) });
            return None;
        }

        // SAFETY: label is static NUL-terminated C string; NULL attr = DISPATCH_QUEUE_SERIAL.
        let queue = unsafe { dispatch_queue_create(c"kosm-fs.watch".as_ptr(), std::ptr::null()) };
        if queue.is_null() {
            // SAFETY: `stream` was created above and never started.
            unsafe { FSEventStreamRelease(stream) };
            // SAFETY: no callback ever ran on `ctx_ptr`.
            drop(unsafe { Box::from_raw(ctx_ptr) });
            return None;
        }

        // SAFETY: `stream` and `queue` are both valid.
        unsafe { FSEventStreamSetDispatchQueue(stream, queue) };
        // SAFETY: `stream` has a dispatch queue attached.
        let started = unsafe { FSEventStreamStart(stream) };
        if started == 0 {
            // SAFETY: tear down stream and drain serial queue before freeing `ctx_ptr`.
            unsafe {
                FSEventStreamInvalidate(stream);
                FSEventStreamRelease(stream);
                dispatch_sync_f(queue, std::ptr::null_mut(), watch_drain_noop);
                dispatch_release(queue);
                drop(Box::from_raw(ctx_ptr));
            }
            return None;
        }

        Some(Self { stream, queue, ctx_ptr })
    }
}

impl Drop for FsEventWatcher {
    fn drop(&mut self) {
        // Stop, invalidate, release stream, then run a synchronous barrier on the serial
        // GCD queue so all in-flight callbacks finish before `ctx_ptr` is freed.
        // SAFETY: `stream`, `queue`, and `ctx_ptr` were validly initialized in `start`.
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
            FSEventStreamRelease(self.stream);
            dispatch_sync_f(self.queue, std::ptr::null_mut(), watch_drain_noop);
            dispatch_release(self.queue);
            drop(Box::from_raw(self.ctx_ptr));
        }
    }
}

// ---------------------------------------------------------------------------
// Public FsService
// ---------------------------------------------------------------------------

pub struct FsService {
    shm: Arc<PshmRegion>,
    doorbells: Arc<[PipePair; KOSM_FS_NUM_QUEUES as usize]>,
    stop_pipe: Arc<PipePair>,
    inval_pipe: Arc<PipePair>,
    reset_pending: Arc<AtomicBool>,
    watcher: Option<FsEventWatcher>,
    worker: Option<JoinHandle<()>>,
}

impl FsService {
    pub fn start(
        run_dir: &Path,
        cfg: &FsConfig,
        callbacks: Arc<HostCallbacks>,
    ) -> io::Result<Self> {
        Self::start_with_epoch_hook(run_dir, cfg, callbacks, None)
    }

    pub fn start_with_epoch_hook(
        _run_dir: &Path,
        cfg: &FsConfig,
        callbacks: Arc<HostCallbacks>,
        on_epoch_bump: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> io::Result<Self> {
        let shm = Arc::new(PshmRegion::create_unlinked(KOSM_BUS_BAR4_FS_SIZE as usize)?);

        // Zero ghfs_shm header page and trailing ctrl + 3 ring pages (keep slots/jumbo sparse).
        shm.zero_range(KOSM_FS_GHFS_HDR_OFF as usize, KOSM_BUS_PAGE_SIZE as usize);
        shm.zero_range(KOSM_FS_CTRL_OFF as usize, (4 * KOSM_BUS_PAGE_SIZE) as usize);

        init_ghfs_shm_header(&shm);
        init_fs_rings(&shm);

        let cache_ms = cfg.cache_ms.min(GHFS_MAX_CACHE_MS);
        let mut flags = 0u32;
        if cfg.writable {
            flags |= KOSM_FS_F_WRITABLE;
        }
        if cfg.project {
            flags |= KOSM_FS_F_PROJECT;
        }
        if cfg.noflush {
            flags |= KOSM_FS_F_NOFLUSH;
        }
        if cfg.quarantine {
            flags |= KOSM_FS_F_QUARANTINE;
        }

        let ctrl = shm.ctrl_hdr();
        ctrl.version.store(KOSM_FS_CTRL_VERSION, Ordering::Relaxed);
        ctrl.flags.store(flags, Ordering::Relaxed);
        ctrl.cache_ms.store(cache_ms, Ordering::Relaxed);
        ctrl.max_read.store(KOSM_FS_MAX_READ, Ordering::Relaxed);
        ctrl.max_write.store(KOSM_FS_MAX_WRITE, Ordering::Relaxed);
        ctrl.depth.store(KOSM_FS_DEPTH, Ordering::Relaxed);
        ctrl.fsd_epoch.store(1, Ordering::Relaxed);
        ctrl.host_restarts.store(0, Ordering::Relaxed);
        ctrl.req_ring_off.store(KOSM_FS_REQ_RING_OFF, Ordering::Relaxed);
        ctrl.rep_ring_off.store(KOSM_FS_REP_RING_OFF, Ordering::Relaxed);
        ctrl.notify_ring_off.store(KOSM_FS_NOTIFY_RING_OFF, Ordering::Relaxed);
        ctrl.slots_off.store(KOSM_FS_GHFS_SLOTS_OFF, Ordering::Relaxed);
        ctrl.jumbo_off.store(KOSM_FS_GHFS_JUMBO_OFF, Ordering::Relaxed);
        ctrl.notify_bufs_off.store(KOSM_FS_GHFS_NOTIFY_BUFS_OFF, Ordering::Relaxed);
        let tag = if cfg.tag.is_empty() { "guesthouse" } else { cfg.tag.as_str() };
        ctrl.set_tag(tag.as_bytes());
        ctrl.magic.store(KOSM_FS_CTRL_MAGIC, Ordering::Release);

        let doorbells = Arc::new([PipePair::new()?, PipePair::new()?]);
        let stop_pipe = Arc::new(PipePair::new()?);
        let inval_pipe = Arc::new(PipePair::new()?);
        let inval_queue = Arc::new(Mutex::new(InvalQueue::default()));
        let reset_pending = Arc::new(AtomicBool::new(false));

        let spawn_spec = resolve_spawn_spec(cfg, cache_ms)?;
        let initial_child = match &spawn_spec {
            Some(spec) => Some(FsdChild::spawn(spec, shm.as_raw_fd())?),
            None => None,
        };

        let watcher = if !cfg.share_path.as_os_str().is_empty() && cfg.share_path.is_dir() {
            FsEventWatcher::start(
                &cfg.share_path,
                Arc::clone(&shm),
                Arc::clone(&inval_queue),
                Arc::clone(&inval_pipe),
            )
        } else {
            None
        };

        let kq = Kqueue::new()?;
        kq.add_read(stop_pipe.read_fd(), TAG_STOP)?;
        kq.add_read(doorbells[KOSM_FS_QUEUE_REQ as usize].read_fd(), TAG_DB_REQ)?;
        kq.add_read(doorbells[KOSM_FS_QUEUE_NOTIFY as usize].read_fd(), TAG_DB_NOTIFY)?;
        kq.add_read(inval_pipe.read_fd(), TAG_INVAL)?;
        if let Some(ref child) = initial_child {
            kq.add_read(child.rep_rx.as_raw_fd(), TAG_FSD_REP)?;
        }

        let worker_state = FsWorker {
            kq,
            shm: Arc::clone(&shm),
            doorbells: Arc::clone(&doorbells),
            stop_pipe: Arc::clone(&stop_pipe),
            inval_pipe: Arc::clone(&inval_pipe),
            inval_queue,
            reset_pending: Arc::clone(&reset_pending),
            callbacks,
            on_epoch_bump,
            spawn_spec,
            child: initial_child,
            tx_queue: VecDeque::with_capacity(TX_QUEUE_CAP),
            tx_partial_off: 0,
            tx_write_armed: false,
            rx_buf: [0u8; 4096],
            rx_used: 0,
            in_flight: [const { None }; KOSM_FS_DEPTH as usize],
            jumbo_busy: false,
            inval_prod: 0,
            notify_pushed: 0,
            notify_acked_tail: 0,
            notify_epoch_floor: 0,
            respawn_at: None,
            respawn_backoff_ms: RESPAWN_INITIAL_BACKOFF_MS,
        };

        let worker = thread::Builder::new()
            .name("kosm-fs-io".to_owned())
            .spawn(move || worker_state.run())?;

        Ok(Self {
            shm,
            doorbells,
            stop_pipe,
            inval_pipe,
            reset_pending,
            watcher,
            worker: Some(worker),
        })
    }

    #[inline]
    pub fn shm_fd(&self) -> RawFd {
        self.shm.as_raw_fd()
    }

    #[inline]
    pub fn doorbell_write_fd(&self, queue_id: u32) -> Option<RawFd> {
        self.doorbells.get(queue_id as usize).map(PipePair::write_fd)
    }

    #[inline]
    pub fn kick_doorbell(&self, queue_id: u32) {
        if let Some(p) = self.doorbells.get(queue_id as usize) {
            p.kick();
        }
    }

    pub fn reset(&self) {
        self.shm.ctrl_hdr().fsd_epoch.fetch_add(1, Ordering::AcqRel);
        self.reset_pending.store(true, Ordering::Release);
        self.inval_pipe.kick();
    }
}

impl Drop for FsService {
    fn drop(&mut self) {
        // Stop FSEvents first so no GCD callback touches SHM or pipes during teardown.
        self.watcher.take();
        self.shm.ctrl_hdr().magic.store(0, Ordering::Release);
        self.stop_pipe.kick();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Initialization Helpers
// ---------------------------------------------------------------------------

fn mode_arg_for(cfg: &FsConfig) -> &'static str {
    match (cfg.writable, cfg.project, cfg.quarantine) {
        (true, true, true) => "--sandbox-project-quarantine-rw",
        (true, false, true) => "--sandbox-quarantine-rw",
        (true, true, false) => "--sandbox-project-rw",
        (true, false, false) => "--sandbox-rw",
        (false, true, _) => "--sandbox-project",
        (false, false, _) => "--sandbox",
    }
}

fn resolve_spawn_spec(cfg: &FsConfig, cache_ms: u32) -> io::Result<Option<FsdSpawnSpec>> {
    if cfg.share_path.as_os_str().is_empty() {
        return Ok(None);
    }
    let share_bytes = cfg.share_path.as_os_str().as_bytes();
    let share_valid = share_bytes.len() >= 2 && share_bytes[0] == b'/' && cfg.share_path.is_dir();

    if let Some(ref explicit_bin) = cfg.fsd_bin {
        if !share_valid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "kosm-fs share_path {} must be an existing absolute directory",
                    cfg.share_path.display()
                ),
            ));
        }
        return Ok(Some(FsdSpawnSpec {
            fsd_bin: explicit_bin.clone(),
            share_path: cfg.share_path.clone(),
            mode_arg: mode_arg_for(cfg),
            cache_ms,
        }));
    }

    if !share_valid {
        return Ok(None);
    }

    // Auto-discover sibling `guesthouse-fsd` next to the current executable (matching
    // guesthouse-fs.c); if absent (e.g. unit tests without helper binary), run in dry mode.
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("guesthouse-fsd")));
    if let Some(bin) = sibling
        && bin.is_file()
    {
        return Ok(Some(FsdSpawnSpec {
            fsd_bin: bin,
            share_path: cfg.share_path.clone(),
            mode_arg: mode_arg_for(cfg),
            cache_ms,
        }));
    }

    Ok(None)
}

fn init_ghfs_shm_header(shm: &PshmRegion) {
    let hdr = shm.ghfs_hdr();
    hdr.version.store(KOSM_FS_GHFS_SHM_VERSION, Ordering::Relaxed);
    hdr.depth.store(KOSM_FS_DEPTH, Ordering::Relaxed);
    hdr.slot_bytes.store(KOSM_FS_SLOT_BYTES, Ordering::Relaxed);
    hdr.jumbo_bytes.store(KOSM_FS_JUMBO_BYTES, Ordering::Relaxed);
    hdr.host_epoch.store(0, Ordering::Relaxed);
    hdr.fsd_epoch.store(0, Ordering::Relaxed);
    hdr.inval_consumed.store(0, Ordering::Relaxed);
    hdr.inval_dropped.store(0, Ordering::Relaxed);
    hdr.notify_consumed.store(0, Ordering::Relaxed);
    hdr.notify_emitted.store(0, Ordering::Relaxed);
    hdr.notify_dropped.store(0, Ordering::Relaxed);
    hdr.magic.store(KOSM_FS_GHFS_SHM_MAGIC, Ordering::Release);
}

fn reset_ghfs_shm_counters(shm: &PshmRegion) {
    let hdr = shm.ghfs_hdr();
    hdr.fsd_epoch.store(0, Ordering::Relaxed);
    hdr.inval_consumed.store(0, Ordering::Relaxed);
    hdr.inval_dropped.store(0, Ordering::Relaxed);
    hdr.notify_consumed.store(0, Ordering::Relaxed);
    hdr.notify_emitted.store(0, Ordering::Relaxed);
    hdr.notify_dropped.store(0, Ordering::Relaxed);
    hdr.magic.store(KOSM_FS_GHFS_SHM_MAGIC, Ordering::Release);
}

fn init_fs_rings(shm: &PshmRegion) {
    let req_geom = RingGeometry {
        magic: KOSM_BUS_RING_MAGIC,
        version: KOSM_BUS_RING_VERSION,
        service_id: KOSM_BUS_SVC_FS,
        queue_id: KOSM_FS_QUEUE_REQ,
        capacity: KOSM_FS_RING_CAPACITY,
        entry_size: size_of::<KosmFsReqDesc>() as u32,
        desc_offset: KOSM_FS_RING_DESC_OFF,
        data_offset: 0,
        data_size: 0,
        flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_GUEST_TO_HOST,
        msix_vector: KOSM_BUS_MSIX_NONE,
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_FS, KOSM_FS_QUEUE_REQ)
            .expect("fs req doorbell offset"),
        region_size: u64::from(KOSM_FS_RING_REGION_SIZE),
    };
    init_one_fs_ring(shm.ring_hdr_at(KOSM_FS_REQ_RING_OFF), req_geom, 1, KOSM_IRQ_ARMED);

    let rep_geom = RingGeometry {
        magic: KOSM_BUS_RING_MAGIC,
        version: KOSM_BUS_RING_VERSION,
        service_id: KOSM_BUS_SVC_FS,
        queue_id: KOSM_FS_QUEUE_REQ,
        capacity: KOSM_FS_RING_CAPACITY,
        entry_size: size_of::<KosmFsRepDesc>() as u32,
        desc_offset: KOSM_FS_RING_DESC_OFF,
        data_offset: 0,
        data_size: 0,
        flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_HOST_TO_GUEST,
        msix_vector: u32::from(KOSM_BUS_MSIX_FS_REP),
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_FS, KOSM_FS_QUEUE_REQ)
            .expect("fs rep doorbell offset"),
        region_size: u64::from(KOSM_FS_RING_REGION_SIZE),
    };
    init_one_fs_ring(shm.ring_hdr_at(KOSM_FS_REP_RING_OFF), rep_geom, 0, KOSM_IRQ_ALWAYS);

    let notify_geom = RingGeometry {
        magic: KOSM_BUS_RING_MAGIC,
        version: KOSM_BUS_RING_VERSION,
        service_id: KOSM_BUS_SVC_FS,
        queue_id: KOSM_FS_QUEUE_NOTIFY,
        capacity: KOSM_FS_RING_CAPACITY,
        entry_size: size_of::<KosmFsNotifyDesc>() as u32,
        desc_offset: KOSM_FS_RING_DESC_OFF,
        data_offset: 0,
        data_size: 0,
        flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_HOST_TO_GUEST,
        msix_vector: u32::from(KOSM_BUS_MSIX_FS_NOTIFY),
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_FS, KOSM_FS_QUEUE_NOTIFY)
            .expect("fs notify doorbell offset"),
        region_size: u64::from(KOSM_FS_RING_REGION_SIZE),
    };
    init_one_fs_ring(shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF), notify_geom, 0, KOSM_IRQ_ALWAYS);
}

fn init_one_fs_ring(hdr: &KosmRingHdr, geom: RingGeometry, cons_sleeping: u32, irq_state: u32) {
    debug_assert_eq!(geom.validate_in_slice(KOSM_BUS_BAR4_FS_SIZE), Ok(()));
    hdr.head.store(0, Ordering::Relaxed);
    hdr.prod_sleeping.store(0, Ordering::Relaxed);
    hdr.prod_epoch.store(0, Ordering::Relaxed);
    hdr.prod_kicks.store(0, Ordering::Relaxed);
    hdr.prod_full.store(0, Ordering::Relaxed);

    hdr.tail.store(0, Ordering::Relaxed);
    hdr.cons_sleeping.store(cons_sleeping, Ordering::Relaxed);
    hdr.irq_state.store(irq_state, Ordering::Relaxed);
    hdr.epoch.store(1, Ordering::Relaxed);
    hdr.cons_flags.store(0, Ordering::Relaxed);
    hdr.cons_irqs.store(0, Ordering::Relaxed);
    hdr.cons_batches.store(0, Ordering::Relaxed);

    hdr.publish_geometry(&geom);
}

// ---------------------------------------------------------------------------
// Dedicated `kqueue` Worker (`kosm-fs-io`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct InFlightSlot {
    token: u64,
    jumbo: bool,
    forget: bool,
}

struct FsWorker {
    kq: Kqueue,
    shm: Arc<PshmRegion>,
    doorbells: Arc<[PipePair; KOSM_FS_NUM_QUEUES as usize]>,
    stop_pipe: Arc<PipePair>,
    inval_pipe: Arc<PipePair>,
    inval_queue: Arc<Mutex<InvalQueue>>,
    reset_pending: Arc<AtomicBool>,
    callbacks: Arc<HostCallbacks>,
    on_epoch_bump: Option<Arc<dyn Fn() + Send + Sync>>,
    spawn_spec: Option<FsdSpawnSpec>,
    child: Option<FsdChild>,
    tx_queue: VecDeque<GhfsDoorbell>,
    tx_partial_off: usize,
    tx_write_armed: bool,
    rx_buf: [u8; 4096],
    rx_used: usize,
    in_flight: [Option<InFlightSlot>; KOSM_FS_DEPTH as usize],
    jumbo_busy: bool,
    inval_prod: u64,
    notify_pushed: u64,
    notify_acked_tail: u64,
    notify_epoch_floor: u64,
    respawn_at: Option<Instant>,
    respawn_backoff_ms: u64,
}

impl FsWorker {
    fn run(mut self) {
        // SAFETY: zeroed kevent array is valid storage for `kevent` output.
        let mut events = [unsafe { std::mem::zeroed::<libc::kevent>() }; 32];

        loop {
            if let Some(deadline) = self.respawn_at
                && Instant::now() >= deadline
            {
                self.try_respawn_child();
            }

            let n = match self.kq.wait(&mut events) {
                Ok(n) => n,
                Err(_) => break,
            };

            if self.reset_pending.swap(false, Ordering::AcqRel) {
                self.handle_host_reset();
            }

            let mut should_stop = false;
            for ev in &events[..n] {
                let tag = ev.udata as usize;
                match tag {
                    TAG_STOP => {
                        self.stop_pipe.drain();
                        should_stop = true;
                        break;
                    }
                    TAG_DB_REQ => {
                        self.doorbells[KOSM_FS_QUEUE_REQ as usize].drain();
                        self.drain_req_ring();
                    }
                    TAG_DB_NOTIFY => {
                        self.doorbells[KOSM_FS_QUEUE_NOTIFY as usize].drain();
                        self.sync_notify_consumed();
                    }
                    TAG_INVAL => {
                        self.inval_pipe.drain();
                        if self.reset_pending.swap(false, Ordering::AcqRel) {
                            self.handle_host_reset();
                        }
                        self.drain_inval_queue();
                    }
                    TAG_FSD_REP => {
                        let is_cur = self
                            .child
                            .as_ref()
                            .is_some_and(|c| c.rep_rx.as_raw_fd() as libc::uintptr_t == ev.ident);
                        if is_cur {
                            self.read_fsd_replies();
                        }
                    }
                    TAG_FSD_REQ => {
                        let is_cur = self
                            .child
                            .as_ref()
                            .is_some_and(|c| c.req_tx.as_raw_fd() as libc::uintptr_t == ev.ident);
                        if is_cur {
                            self.flush_tx_queue();
                        }
                    }
                    _ => {}
                }
            }

            if should_stop {
                break;
            }
        }

        // Clean shutdown: detach FDs and terminate child without triggering crash recovery.
        if let Some(child) = self.child.take() {
            self.kq.delete_read(child.rep_rx.as_raw_fd());
            if self.tx_write_armed {
                self.kq.delete_write(child.req_tx.as_raw_fd());
                self.tx_write_armed = false;
            }
            child.terminate_and_reap();
        }
    }

    fn drain_req_ring(&mut self) {
        // If fsd is currently restarting, hold pending guest requests until respawn completes.
        if self.child.is_none() && self.spawn_spec.is_some() {
            return;
        }

        let req_hdr = self.shm.ring_hdr_at(KOSM_FS_REQ_RING_OFF);
        let mut flushed_any = false;
        let mut pushed_err_rep = false;

        loop {
            dekker_clear_sleeping(&req_hdr.cons_sleeping);
            let mut tail = req_hdr.tail.load(Ordering::Relaxed);
            let head = req_hdr.head.load(Ordering::Acquire);
            let avail = head.wrapping_sub(tail);

            if avail == 0 {
                dekker_mark_sleeping(&req_hdr.cons_sleeping);
                req_hdr.irq_state.store(KOSM_IRQ_ARMED, Ordering::Release);
                fence(Ordering::SeqCst);
                if req_hdr.head.load(Ordering::Acquire) != tail {
                    continue;
                }
                break;
            }

            if avail > u64::from(KOSM_FS_RING_CAPACITY) {
                // Corrupt untrusted guest indices: park safely without panicking.
                dekker_mark_sleeping(&req_hdr.cons_sleeping);
                break;
            }

            let mut consumed = 0u64;
            while consumed < avail {
                // Stop draining if tx_queue is full (wait for EVFILT_WRITE to free room).
                if self.child.is_some() && self.tx_queue.len() >= TX_QUEUE_CAP {
                    break;
                }

                // SAFETY: `tail` is within ring capacity and `head` was loaded with Acquire.
                let desc = unsafe { std::ptr::read_volatile(self.shm.req_desc_at(tail)) };
                tail = tail.wrapping_add(1);
                consumed += 1;

                if self.child.is_none() {
                    // Dry/standby mode (no fsd configured): reply immediately with -ENODEV.
                    self.push_error_reply(desc.token, desc.slot, LINUX_ENODEV);
                    pushed_err_rep = true;
                    continue;
                }

                let slot_idx = usize::from(desc.slot);
                let want_jumbo = (desc.flags & KOSM_FS_REQ_F_JUMBO) != 0;
                let is_forget = (desc.flags & KOSM_FS_REQ_F_FORGET) != 0;

                if slot_idx >= KOSM_FS_DEPTH as usize
                    || desc.len < FUSE_IN_HEADER_LEN
                    || desc.len > GHFS_MAX_REQ_LEN
                {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EINVAL);
                    pushed_err_rep = true;
                    continue;
                }

                if self.in_flight[slot_idx].is_some() || (want_jumbo && self.jumbo_busy) {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EBUSY);
                    pushed_err_rep = true;
                    continue;
                }

                // Verify `fuse_in_header.len == desc.len` before forwarding so a bad guest
                // descriptor never triggers `_exit(1)` inside `guesthouse-fsd`.
                let Some(slot_base) = self.shm.slot_ptr(desc.slot) else {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EINVAL);
                    pushed_err_rep = true;
                    continue;
                };
                fence(Ordering::Acquire);
                // SAFETY: `slot_base` has at least `KOSM_FS_SLOT_BYTES >= 4` readable bytes.
                let wire_len = unsafe { std::ptr::read_unaligned(slot_base.cast::<u32>()) };
                if wire_len != desc.len {
                    self.push_error_reply(desc.token, desc.slot, LINUX_EINVAL);
                    pushed_err_rep = true;
                    continue;
                }

                self.in_flight[slot_idx] =
                    Some(InFlightSlot { token: desc.token, jumbo: want_jumbo, forget: is_forget });
                if want_jumbo {
                    self.jumbo_busy = true;
                }

                let mut db_flags = 0u8;
                if want_jumbo {
                    db_flags |= GHFS_DB_FLAG_JUMBO;
                }
                if is_forget {
                    db_flags |= GHFS_DB_FLAG_FORGET;
                }
                fence(Ordering::Release);
                self.tx_queue.push_back(GhfsDoorbell {
                    token: desc.token,
                    len: desc.len,
                    error: 0,
                    slot: desc.slot,
                    kind: GHFS_DB_REQ,
                    flags: db_flags,
                    aux: desc.aux,
                });
                flushed_any = true;
            }

            if consumed > 0 {
                req_hdr.tail.store(tail, Ordering::Release);
                req_hdr.cons_batches.fetch_add(1, Ordering::Relaxed);
            }
            if consumed < avail {
                break;
            }
        }

        if pushed_err_rep {
            self.signal_rep_irq(false);
        }
        if flushed_any {
            self.flush_tx_queue();
        }
    }

    fn drain_inval_queue(&mut self) {
        let mut batch = Vec::new();
        let mut overflow = false;
        if let Ok(mut q) = self.inval_queue.lock() {
            overflow = q.overflow;
            q.overflow = false;
            while let Some(ev) = q.events.pop_front() {
                batch.push(ev);
            }
        }

        if self.child.is_none() || (batch.is_empty() && !overflow) {
            return;
        }

        let ghfs_hdr = self.shm.ghfs_hdr();
        let epoch = ghfs_hdr.host_epoch.load(Ordering::Acquire);
        let mut need_full = overflow;
        let mut queued_any = false;

        for ev in batch {
            let consumed = ghfs_hdr.inval_consumed.load(Ordering::Acquire);
            if self.inval_prod.wrapping_sub(consumed) >= u64::from(KOSM_FS_INVAL_RING) {
                ghfs_hdr.inval_dropped.fetch_add(1, Ordering::Relaxed);
                need_full = true;
                break;
            }
            if self.tx_queue.len() >= TX_QUEUE_CAP {
                need_full = true;
                break;
            }
            let slot = (self.inval_prod % u64::from(KOSM_FS_INVAL_RING)) as u16;
            let Some(dst) = self.shm.inval_path_ptr(slot) else {
                need_full = true;
                break;
            };
            let len = ev.path.len();
            if len == 0 || len >= KOSM_FS_INVAL_PATH_MAX as usize {
                need_full = true;
                break;
            }
            // SAFETY: `dst` points to `KOSM_FS_INVAL_PATH_MAX` bytes and `len + 1 <= 1024`.
            unsafe {
                std::ptr::copy_nonoverlapping(ev.path.as_ptr(), dst, len);
                *dst.add(len) = 0;
            }
            fence(Ordering::Release);
            self.inval_prod = self.inval_prod.wrapping_add(1);

            self.tx_queue.push_back(GhfsDoorbell {
                token: epoch,
                len: len as u32,
                error: 0,
                slot,
                kind: GHFS_DB_INVAL,
                flags: ev.flags,
                aux: 0,
            });
            queued_any = true;
        }

        if need_full && self.tx_queue.len() < TX_QUEUE_CAP {
            self.tx_queue.push_back(GhfsDoorbell {
                token: epoch,
                len: 0,
                error: 0,
                slot: 0,
                kind: GHFS_DB_INVAL,
                flags: GHFS_DB_FLAG_FULL_INVAL,
                aux: 0,
            });
            queued_any = true;
        }

        if queued_any {
            self.flush_tx_queue();
        }
    }

    fn flush_tx_queue(&mut self) {
        let Some(tx_fd) = self.child.as_ref().map(|c| c.req_tx.as_raw_fd()) else {
            return;
        };

        let mut crashed = false;
        while let Some(front) = self.tx_queue.front() {
            // SAFETY: `GhfsDoorbell` is `#[repr(C)]` POD of 24 bytes with no padding holes.
            let raw_bytes = unsafe {
                std::slice::from_raw_parts(
                    (front as *const GhfsDoorbell).cast::<u8>(),
                    size_of::<GhfsDoorbell>(),
                )
            };
            let rem = &raw_bytes[self.tx_partial_off..];
            // SAFETY: `tx_fd` is valid non-blocking pipe with `F_SETNOSIGPIPE`.
            let n = unsafe { libc::write(tx_fd, rem.as_ptr().cast(), rem.len()) };
            if n > 0 {
                self.tx_partial_off += n as usize;
                if self.tx_partial_off == size_of::<GhfsDoorbell>() {
                    self.tx_partial_off = 0;
                    self.tx_queue.pop_front();
                }
                continue;
            }
            if n < 0 {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EAGAIN) => break,
                    _ => {
                        crashed = true;
                        break;
                    }
                }
            }
            crashed = true;
            break;
        }

        if crashed {
            self.handle_fsd_crash();
            return;
        }

        let want_write = !self.tx_queue.is_empty();
        if want_write && !self.tx_write_armed {
            if self.kq.add_write(tx_fd, TAG_FSD_REQ).is_ok() {
                self.tx_write_armed = true;
            }
        } else if !want_write && self.tx_write_armed {
            self.kq.delete_write(tx_fd);
            self.tx_write_armed = false;
            // Free TX queue room may allow draining more guest requests.
            self.drain_req_ring();
        }
    }

    fn read_fsd_replies(&mut self) {
        let Some(rx_fd) = self.child.as_ref().map(|c| c.rep_rx.as_raw_fd()) else {
            return;
        };

        let mut pushed_rep = false;
        let mut pushed_notify = false;
        let mut crashed = false;

        loop {
            let dst = &mut self.rx_buf[self.rx_used..];
            // SAFETY: `rx_fd` is a valid non-blocking pipe; `dst` is writable.
            let n = unsafe { libc::read(rx_fd, dst.as_mut_ptr().cast(), dst.len()) };
            if n > 0 {
                self.rx_used += n as usize;
                let mut pos = 0usize;
                while self.rx_used - pos >= size_of::<GhfsDoorbell>() {
                    let mut db = GhfsDoorbell::default();
                    // SAFETY: copying 24 aligned bytes into `GhfsDoorbell`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            self.rx_buf.as_ptr().add(pos),
                            (&mut db as *mut GhfsDoorbell).cast::<u8>(),
                            size_of::<GhfsDoorbell>(),
                        );
                    }
                    pos += size_of::<GhfsDoorbell>();

                    match db.kind {
                        GHFS_DB_REP => {
                            if !self.handle_fsd_rep(db) {
                                crashed = true;
                                break;
                            }
                            pushed_rep = true;
                        }
                        GHFS_DB_NOTIFY => {
                            if !self.handle_fsd_notify(db, &mut pushed_notify) {
                                crashed = true;
                                break;
                            }
                        }
                        _ => {
                            crashed = true;
                            break;
                        }
                    }
                }
                if crashed {
                    break;
                }
                self.rx_used -= pos;
                if self.rx_used > 0 {
                    self.rx_buf.copy_within(pos..pos + self.rx_used, 0);
                }
                continue;
            }
            if n == 0 {
                crashed = true;
                break;
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => break,
                _ => {
                    crashed = true;
                    break;
                }
            }
        }

        if pushed_rep {
            self.signal_rep_irq(false);
        }
        if pushed_notify {
            self.signal_notify_irq();
        }
        if crashed {
            self.handle_fsd_crash();
        }
    }

    fn handle_fsd_rep(&mut self, db: GhfsDoorbell) -> bool {
        let slot_idx = usize::from(db.slot);
        if slot_idx >= KOSM_FS_DEPTH as usize || db.error > 0 {
            return false;
        }
        let Some(slot_state) = self.in_flight[slot_idx] else {
            return false;
        };
        let db_jumbo = (db.flags & GHFS_DB_FLAG_JUMBO) != 0;
        let max_rep = if slot_state.jumbo {
            FUSE_OUT_HEADER_LEN + KOSM_FS_MAX_READ
        } else {
            KOSM_FS_SLOT_BYTES
        };
        if db.token != slot_state.token
            || db_jumbo != slot_state.jumbo
            || db.len < FUSE_OUT_HEADER_LEN
            || db.len > max_rep
            || ((db.error != 0 || slot_state.forget) && db.len != FUSE_OUT_HEADER_LEN)
        {
            return false;
        }

        fence(Ordering::Acquire);
        self.in_flight[slot_idx] = None;
        if slot_state.jumbo {
            self.jumbo_busy = false;
        }

        let rep_flags = if db_jumbo { KOSM_FS_REP_F_JUMBO } else { 0 };
        self.push_rep_desc(KosmFsRepDesc {
            token: db.token,
            len: db.len,
            error: db.error,
            slot: db.slot,
            flags: rep_flags,
            _pad: 0,
            _reserved: 0,
        });
        true
    }

    fn handle_fsd_notify(&mut self, db: GhfsDoorbell, pushed_notify: &mut bool) -> bool {
        if u32::from(db.slot) >= KOSM_FS_NOTIFY_RING
            || db.len < FUSE_OUT_HEADER_LEN
            || db.len > KOSM_FS_NOTIFY_BYTES
            || db.error <= 0
        {
            return false;
        }

        // First credit any notify slots the guest already consumed.
        self.sync_notify_consumed();

        let notify_hdr = self.shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF);
        let head = notify_hdr.head.load(Ordering::Relaxed);
        let tail = notify_hdr.tail.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);

        if used >= u64::from(KOSM_FS_RING_CAPACITY) {
            // Guest notify ring full: release the ghfs_shm notify slot immediately so fsd
            // does not stall permanently, and count the drop.
            let ghfs_hdr = self.shm.ghfs_hdr();
            ghfs_hdr.notify_consumed.fetch_add(1, Ordering::Release);
            ghfs_hdr.notify_dropped.fetch_add(1, Ordering::Relaxed);
            notify_hdr.prod_full.fetch_add(1, Ordering::Relaxed);
            return true;
        }

        let desc = KosmFsNotifyDesc {
            seq: db.token,
            len: db.len,
            notify_code: db.error,
            slot: db.slot,
            flags: u16::from(db.flags),
            _pad: 0,
            _reserved: 0,
        };
        // SAFETY: `head` is producer-owned and unoccupied (`used < capacity`).
        unsafe { std::ptr::write_volatile(self.shm.notify_desc_at(head), desc) };
        let new_head = head.wrapping_add(1);
        notify_hdr.head.store(new_head, Ordering::Release);
        notify_hdr.prod_kicks.fetch_add(1, Ordering::Relaxed);
        self.notify_pushed = new_head;
        *pushed_notify = true;
        true
    }

    fn sync_notify_consumed(&mut self) {
        let notify_hdr = self.shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF);
        let cur_tail = notify_hdr.tail.load(Ordering::Acquire);
        let unacked = self.notify_pushed.wrapping_sub(self.notify_acked_tail);
        let delta = cur_tail.wrapping_sub(self.notify_acked_tail);
        if delta == 0 || delta > unacked {
            return;
        }

        // Only entries pushed since the current fsd instance started (`>= notify_epoch_floor`)
        // correspond to slots inside the live fsd's `notify_bufs[]`.
        let prev = self.notify_acked_tail;
        let next = cur_tail;
        self.notify_acked_tail = next;

        let effective_start = if prev.wrapping_sub(self.notify_epoch_floor) < u64::MAX / 2 {
            prev
        } else {
            self.notify_epoch_floor
        };
        if next.wrapping_sub(effective_start) < u64::MAX / 2 {
            let credit = next.wrapping_sub(effective_start);
            if credit > 0 && self.child.is_some() {
                self.shm
                    .ghfs_hdr()
                    .notify_consumed
                    .fetch_add(credit, Ordering::Release);
            }
        }
    }

    fn push_rep_desc(&self, desc: KosmFsRepDesc) {
        let rep_hdr = self.shm.ring_hdr_at(KOSM_FS_REP_RING_OFF);
        let head = rep_hdr.head.load(Ordering::Relaxed);
        let tail = rep_hdr.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= u64::from(KOSM_FS_RING_CAPACITY) {
            rep_hdr.prod_full.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // SAFETY: `head` points to an unoccupied producer-owned slot inside `rep_ring`.
        unsafe { std::ptr::write_volatile(self.shm.rep_desc_at(head), desc) };
        rep_hdr.head.store(head.wrapping_add(1), Ordering::Release);
        rep_hdr.prod_kicks.fetch_add(1, Ordering::Relaxed);
    }

    fn push_error_reply(&self, token: u64, slot: u16, err: i32) {
        if let Some(slot_ptr) = self.shm.slot_ptr(slot) {
            let hdr = FuseOutHeader { len: FUSE_OUT_HEADER_LEN, error: err, unique: token };
            // SAFETY: `slot_ptr` has `KOSM_FS_SLOT_BYTES >= 16` writable bytes.
            unsafe {
                std::ptr::write_unaligned(slot_ptr.cast::<FuseOutHeader>(), hdr);
            }
            fence(Ordering::Release);
        }
        self.push_rep_desc(KosmFsRepDesc {
            token,
            len: FUSE_OUT_HEADER_LEN,
            error: err,
            slot,
            flags: 0,
            _pad: 0,
            _reserved: 0,
        });
    }

    fn signal_rep_irq(&self, force: bool) {
        let rep_hdr = self.shm.ring_hdr_at(KOSM_FS_REP_RING_OFF);
        if force || irq_try_fire(&rep_hdr.irq_state) {
            rep_hdr.cons_irqs.fetch_add(1, Ordering::Relaxed);
            self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_FS_REP));
        }
    }

    fn signal_notify_irq(&self) {
        let notify_hdr = self.shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF);
        if irq_try_fire(&notify_hdr.irq_state) {
            notify_hdr.cons_irqs.fetch_add(1, Ordering::Relaxed);
            self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_FS_NOTIFY));
        }
    }

    fn fail_all_in_flight(&mut self, err: i32) -> bool {
        let mut any = false;
        for slot_idx in 0..self.in_flight.len() {
            if let Some(st) = self.in_flight[slot_idx].take() {
                self.push_error_reply(st.token, slot_idx as u16, err);
                any = true;
            }
        }
        self.jumbo_busy = false;
        any
    }

    fn teardown_child(&mut self) -> Option<Duration> {
        let child = self.child.take()?;
        let uptime = child.started_at.elapsed();
        self.kq.delete_read(child.rep_rx.as_raw_fd());
        if self.tx_write_armed {
            self.kq.delete_write(child.req_tx.as_raw_fd());
            self.tx_write_armed = false;
        }
        self.tx_queue.clear();
        self.tx_partial_off = 0;
        self.rx_used = 0;
        child.terminate_and_reap();
        Some(uptime)
    }

    fn handle_host_reset(&mut self) {
        self.teardown_child();
        let _ = self.fail_all_in_flight(LINUX_ECONNRESET);
        reset_ghfs_shm_counters(&self.shm);
        self.inval_prod = 0;
        let notify_head = self.shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF).head.load(Ordering::Relaxed);
        self.notify_epoch_floor = notify_head;
        self.respawn_backoff_ms = RESPAWN_INITIAL_BACKOFF_MS;

        if self.spawn_spec.is_some() {
            self.try_respawn_child();
        }
        self.signal_rep_irq(true);
        self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_ADMIN));
    }

    fn handle_fsd_crash(&mut self) {
        let uptime = self.teardown_child().unwrap_or_default();
        let _ = self.fail_all_in_flight(LINUX_ECONNRESET);

        reset_ghfs_shm_counters(&self.shm);
        self.inval_prod = 0;
        let notify_head = self.shm.ring_hdr_at(KOSM_FS_NOTIFY_RING_OFF).head.load(Ordering::Relaxed);
        self.notify_epoch_floor = notify_head;

        let ctrl = self.shm.ctrl_hdr();
        ctrl.host_restarts.fetch_add(1, Ordering::AcqRel);
        ctrl.fsd_epoch.fetch_add(1, Ordering::AcqRel);

        if let Some(ref hook) = self.on_epoch_bump {
            hook();
        }

        // Notify guest on both Admin (epoch cb) and FS REP (unblock waiters).
        self.signal_rep_irq(true);
        self.callbacks.raise_msix(u32::from(KOSM_BUS_MSIX_ADMIN));

        if self.spawn_spec.is_some() {
            if uptime >= Duration::from_millis(HEALTHY_UPTIME_MS) {
                self.respawn_backoff_ms = RESPAWN_INITIAL_BACKOFF_MS;
            }
            let delay = Duration::from_millis(self.respawn_backoff_ms);
            self.respawn_backoff_ms = (self.respawn_backoff_ms * 2).min(RESPAWN_MAX_BACKOFF_MS);
            self.schedule_respawn_wakeup(delay);
        }
    }

    fn schedule_respawn_wakeup(&mut self, delay: Duration) {
        self.respawn_at = Some(Instant::now() + delay);
        let pipe = Arc::clone(&self.inval_pipe);
        // Lightweight one-shot wakeup into `inval_pipe` so `self.kq.wait()` returns
        // cleanly without needing raw kqueue fd access, and `stop_pipe` still interrupts
        // `self.kq.wait()` immediately on `Drop`.
        let _ = thread::Builder::new().name("kosm-fs-respawn".to_owned()).spawn(move || {
            thread::sleep(delay);
            pipe.kick();
        });
    }

    fn try_respawn_child(&mut self) {
        self.respawn_at = None;
        let Some(ref spec) = self.spawn_spec else {
            return;
        };
        match FsdChild::spawn(spec, self.shm.as_raw_fd()) {
            Ok(child) => {
                if self.kq.add_read(child.rep_rx.as_raw_fd(), TAG_FSD_REP).is_ok() {
                    self.child = Some(child);
                    // Immediately serve any queued requests (such as fresh FUSE_INIT)
                    // and any accumulated host FSEvents invalidations.
                    self.drain_req_ring();
                    self.drain_inval_queue();
                } else {
                    child.terminate_and_reap();
                    let delay = Duration::from_millis(self.respawn_backoff_ms);
                    self.respawn_backoff_ms =
                        (self.respawn_backoff_ms * 2).min(RESPAWN_MAX_BACKOFF_MS);
                    self.schedule_respawn_wakeup(delay);
                }
            }
            Err(_) => {
                let delay = Duration::from_millis(self.respawn_backoff_ms);
                self.respawn_backoff_ms = (self.respawn_backoff_ms * 2).min(RESPAWN_MAX_BACKOFF_MS);
                self.schedule_respawn_wakeup(delay);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RaiseMsixHandler;
    use guesthouse_kosm_bus_proto::fs_notify_buf_offset;
    use std::process::Command;
    use std::sync::Condvar;

    const PROC_PIDLISTFDS: c_int = 1;
    const PROX_FDTYPE_PSHM: u32 = 3;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ProcFdInfo {
        proc_fd: i32,
        proc_fdtype: u32,
    }

    unsafe extern "C" {
        fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = PathBuf::from(format!(
                "/tmp/kfs_test_{}_{}_{}",
                label,
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct MsixLog {
        counts: Mutex<[u64; 64]>,
        cv: Condvar,
    }

    impl MsixLog {
        fn new() -> Arc<Self> {
            Arc::new(Self { counts: Mutex::new([0; 64]), cv: Condvar::new() })
        }

        fn raise(&self, vec: u32) {
            if let Ok(mut g) = self.counts.lock() {
                if (vec as usize) < g.len() {
                    g[vec as usize] += 1;
                }
                self.cv.notify_all();
            }
        }

        fn wait_at_least(&self, vec: u32, min_count: u64, timeout: Duration) -> u64 {
            let deadline = Instant::now() + timeout;
            let mut g = self.counts.lock().unwrap();
            while g[vec as usize] < min_count {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (next, res) = self.cv.wait_timeout(g, rem).unwrap();
                g = next;
                if res.timed_out() {
                    break;
                }
            }
            g[vec as usize]
        }
    }

    struct MappedFs {
        ptr: *mut u8,
        len: usize,
    }

    impl MappedFs {
        fn map(fd: RawFd, len: usize) -> Self {
            // SAFETY: `fd` is a live POSIX shm descriptor of size `len`.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            assert_ne!(ptr, libc::MAP_FAILED, "mmap failed: {}", io::Error::last_os_error());
            Self { ptr: ptr.cast(), len }
        }

        fn ghfs_hdr(&self) -> &GhfsShmHeader {
            // SAFETY: offset 0 is page-aligned and valid for `len`.
            unsafe { &*self.ptr.cast::<GhfsShmHeader>() }
        }

        fn ctrl_hdr(&self) -> &KosmFsCtrlHeader {
            // SAFETY: `KOSM_FS_CTRL_OFF` is 16 KiB aligned and within `len`.
            unsafe { &*self.ptr.add(KOSM_FS_CTRL_OFF as usize).cast::<KosmFsCtrlHeader>() }
        }

        fn ring_hdr(&self, off: u32) -> &KosmRingHdr {
            // SAFETY: `off` is 16 KiB aligned and within `len`.
            unsafe { &*self.ptr.add(off as usize).cast::<KosmRingHdr>() }
        }

        fn push_req(&self, slot: u16, token: u64, opcode: u32, payload: &[u8]) {
            let slot_off = fs_slot_offset(slot).unwrap() as usize;
            let total_len = FUSE_IN_HEADER_LEN + payload.len() as u32;
            #[repr(C)]
            struct FuseInHdr {
                len: u32,
                opcode: u32,
                unique: u64,
                nodeid: u64,
                uid: u32,
                gid: u32,
                pid: u32,
                total_extlen: u16,
                padding: u16,
            }
            let in_hdr = FuseInHdr {
                len: total_len,
                opcode,
                unique: token,
                nodeid: 1,
                uid: 0,
                gid: 0,
                pid: 1,
                total_extlen: 0,
                padding: 0,
            };
            // SAFETY: writing request into guest-owned slot inside mapped BAR 4 SHM.
            unsafe {
                let base = self.ptr.add(slot_off);
                std::ptr::write_unaligned(base.cast::<FuseInHdr>(), in_hdr);
                if !payload.is_empty() {
                    std::ptr::copy_nonoverlapping(
                        payload.as_ptr(),
                        base.add(FUSE_IN_HEADER_LEN as usize),
                        payload.len(),
                    );
                }
            }
            fence(Ordering::Release);

            let req_hdr = self.ring_hdr(KOSM_FS_REQ_RING_OFF);
            let head = req_hdr.head.load(Ordering::Relaxed);
            let idx = (head & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
            let desc_off = KOSM_FS_REQ_RING_OFF as usize
                + KOSM_FS_RING_DESC_OFF as usize
                + idx * size_of::<KosmFsReqDesc>();
            let desc = KosmFsReqDesc {
                token,
                len: total_len,
                aux: KOSM_FS_SLOT_BYTES,
                slot,
                flags: 0,
                _pad: 0,
                _reserved: 0,
            };
            // SAFETY: `desc_off` is inside the 16 KiB REQ ring region.
            unsafe {
                std::ptr::write_volatile(self.ptr.add(desc_off).cast::<KosmFsReqDesc>(), desc);
            }
            req_hdr.head.store(head.wrapping_add(1), Ordering::Release);
        }

        fn pop_rep(&self, timeout: Duration) -> Option<KosmFsRepDesc> {
            let rep_hdr = self.ring_hdr(KOSM_FS_REP_RING_OFF);
            let deadline = Instant::now() + timeout;
            loop {
                let tail = rep_hdr.tail.load(Ordering::Relaxed);
                let head = rep_hdr.head.load(Ordering::Acquire);
                if head != tail {
                    let idx = (tail & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
                    let desc_off = KOSM_FS_REP_RING_OFF as usize
                        + KOSM_FS_RING_DESC_OFF as usize
                        + idx * size_of::<KosmFsRepDesc>();
                    // SAFETY: `desc_off` is inside the 16 KiB REP ring region.
                    let desc = unsafe {
                        std::ptr::read_volatile(self.ptr.add(desc_off).cast::<KosmFsRepDesc>())
                    };
                    rep_hdr.tail.store(tail.wrapping_add(1), Ordering::Release);
                    return Some(desc);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }

        fn pop_notify(&self, timeout: Duration) -> Option<KosmFsNotifyDesc> {
            let notify_hdr = self.ring_hdr(KOSM_FS_NOTIFY_RING_OFF);
            let deadline = Instant::now() + timeout;
            loop {
                let tail = notify_hdr.tail.load(Ordering::Relaxed);
                let head = notify_hdr.head.load(Ordering::Acquire);
                if head != tail {
                    let idx = (tail & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
                    let desc_off = KOSM_FS_NOTIFY_RING_OFF as usize
                        + KOSM_FS_RING_DESC_OFF as usize
                        + idx * size_of::<KosmFsNotifyDesc>();
                    // SAFETY: `desc_off` is inside the 16 KiB NOTIFY ring region.
                    let desc = unsafe {
                        std::ptr::read_volatile(
                            self.ptr.add(desc_off).cast::<KosmFsNotifyDesc>(),
                        )
                    };
                    notify_hdr.tail.store(tail.wrapping_add(1), Ordering::Release);
                    return Some(desc);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }

        fn slot_bytes(&self, slot: u16, offset: usize, len: usize) -> Vec<u8> {
            let base = fs_slot_offset(slot).unwrap() as usize + offset;
            let mut out = vec![0u8; len];
            // SAFETY: `[base .. base + len]` lies within the mapped SHM region.
            unsafe {
                std::ptr::copy_nonoverlapping(self.ptr.add(base), out.as_mut_ptr(), len);
            }
            out
        }
    }

    impl Drop for MappedFs {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` and `self.len` came from `mmap`.
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
    }

    /// Compiles a tiny mock `guesthouse-fsd` binary that enforces the exact same
    /// FD-table (`PROX_FDTYPE_PSHM` on FD 3, exactly 4 FDs: 0, 1, 2, 3) and
    /// `ghfs_shm_header` checks as real `guesthouse-fsd --shm`, then echoes
    /// requests, emits `GHFS_DB_NOTIFY` on `GHFS_DB_INVAL` or opcode 9001, and
    /// simulates a crash (`_exit(42)`) on opcode 9999.
    fn build_mock_fsd(dir: &Path) -> PathBuf {
        let src = dir.join("mock_fsd.c");
        let bin = dir.join("mock_fsd");
        let code = r#"
#include <libproc.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define GHFS_SHM_FD 3
#define GHFS_SHM_MAGIC 0x4b4f534d46533032ULL
#define GHFS_SHM_SIZE 0x018a0000U
#define GHFS_INVAL_PATHS_OFF 0x00004000U
#define GHFS_NOTIFY_BUFS_OFF 0x00014000U
#define GHFS_SLOTS_OFF 0x0001c000U
#define GHFS_SLOT_BYTES (528U * 1024U)
#define GHFS_NOTIFY_BYTES 512U

struct ghfs_doorbell {
    uint64_t token;
    uint32_t len;
    int32_t  error;
    uint16_t slot;
    uint8_t  kind;
    uint8_t  flags;
    uint32_t aux;
};

struct ghfs_shm_header {
    uint64_t magic;
    uint32_t version;
    uint32_t depth;
    uint32_t slot_bytes;
    uint32_t jumbo_bytes;
    uint64_t host_epoch;
    uint64_t fsd_epoch;
    uint64_t inval_consumed;
    uint64_t inval_dropped;
    uint64_t notify_consumed;
    uint64_t notify_emitted;
    uint64_t notify_dropped;
};

struct fuse_in_hdr {
    uint32_t len;
    uint32_t opcode;
    uint64_t unique;
    uint64_t nodeid;
    uint32_t uid, gid, pid;
    uint16_t extlen, pad;
};

struct fuse_out_hdr {
    uint32_t len;
    int32_t  error;
    uint64_t unique;
};

static int write_all(const void *buf, size_t len) {
    const uint8_t *p = buf;
    while (len) {
        ssize_t n = write(STDOUT_FILENO, p, len);
        if (n <= 0) return 0;
        p += n;
        len -= (size_t)n;
    }
    return 1;
}

static int read_all(void *buf, size_t len) {
    uint8_t *p = buf;
    while (len) {
        ssize_t n = read(STDIN_FILENO, p, len);
        if (n <= 0) return 0;
        p += n;
        len -= (size_t)n;
    }
    return 1;
}

int main(int argc, char **argv) {
    if (argc < 4 || strcmp(argv[1], "--shm") != 0) return 10;

    /* Enforce exact 4 open FDs matching guesthouse-fsd.c::service_pipes(true). */
    struct proc_fdinfo fds[6];
    int bytes = proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, fds, sizeof(fds));
    if (bytes != 4 * (int)sizeof(*fds)) return 11;
    int ok = 0;
    for (int i = 0; i < 4; i++) {
        if (fds[i].proc_fd == 0 && fds[i].proc_fdtype == PROX_FDTYPE_PIPE) ok |= 1;
        else if (fds[i].proc_fd == 1 && fds[i].proc_fdtype == PROX_FDTYPE_PIPE) ok |= 2;
        else if (fds[i].proc_fd == 2) ok |= 4;
        else if (fds[i].proc_fd == 3 && fds[i].proc_fdtype == PROX_FDTYPE_PSHM) ok |= 8;
        else return 12;
    }
    if (ok != 15) return 13;

    struct stat st;
    if (fstat(GHFS_SHM_FD, &st) != 0 || (size_t)st.st_size < GHFS_SHM_SIZE) return 14;
    uint8_t *shm = mmap(NULL, GHFS_SHM_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, GHFS_SHM_FD, 0);
    if (shm == MAP_FAILED) return 15;
    close(GHFS_SHM_FD);

    struct ghfs_shm_header *hdr = (struct ghfs_shm_header *)shm;
    if (hdr->magic != GHFS_SHM_MAGIC || hdr->version != 2 || hdr->depth != 32) return 16;

    uint64_t notify_seq = 0;
    struct ghfs_doorbell db;
    while (read_all(&db, sizeof(db))) {
        if (db.kind == 3 /* GHFS_DB_INVAL */) {
            if (db.len > 0) {
                __atomic_fetch_add(&hdr->inval_consumed, 1, __ATOMIC_RELEASE);
            }
            __atomic_store_n(&hdr->fsd_epoch, db.token, __ATOMIC_RELEASE);
            uint16_t nslot = (uint16_t)(notify_seq % 64);
            uint8_t *nbuf = shm + GHFS_NOTIFY_BUFS_OFF + (size_t)nslot * GHFS_NOTIFY_BYTES;
            struct fuse_out_hdr nh = { .len = 40, .error = 2 /* INVAL_INODE */, .unique = 0 };
            uint64_t body[3] = { 1 /* FUSE_ROOT_ID */, 0, 0 };
            memcpy(nbuf, &nh, sizeof(nh));
            memcpy(nbuf + sizeof(nh), body, sizeof(body));
            __atomic_thread_fence(__ATOMIC_RELEASE);
            notify_seq++;
            __atomic_fetch_add(&hdr->notify_emitted, 1, __ATOMIC_RELEASE);
            struct ghfs_doorbell ndb = {
                .token = notify_seq, .len = 40, .error = 2,
                .slot = nslot, .kind = 4 /* GHFS_DB_NOTIFY */, .flags = 0, .aux = 0,
            };
            if (!write_all(&ndb, sizeof(ndb))) return 17;
            continue;
        }
        if (db.kind != 1 /* GHFS_DB_REQ */) return 18;
        uint8_t *slot_ptr = shm + GHFS_SLOTS_OFF + (size_t)db.slot * GHFS_SLOT_BYTES;
        struct fuse_in_hdr ih;
        memcpy(&ih, slot_ptr, sizeof(ih));

        if (ih.opcode == 9999) {
            /* Simulate sudden crash while slot is in-flight! */
            _exit(42);
        }
        if (ih.opcode == 9001) {
            /* Emit an explicit GHFS_DB_NOTIFY before replying. */
            uint16_t nslot = (uint16_t)(notify_seq % 64);
            uint8_t *nbuf = shm + GHFS_NOTIFY_BUFS_OFF + (size_t)nslot * GHFS_NOTIFY_BYTES;
            struct fuse_out_hdr nh = { .len = 40, .error = 2, .unique = 0 };
            uint64_t body[3] = { 42, 0, 0 };
            memcpy(nbuf, &nh, sizeof(nh));
            memcpy(nbuf + sizeof(nh), body, sizeof(body));
            __atomic_thread_fence(__ATOMIC_RELEASE);
            notify_seq++;
            __atomic_fetch_add(&hdr->notify_emitted, 1, __ATOMIC_RELEASE);
            struct ghfs_doorbell ndb = {
                .token = notify_seq, .len = 40, .error = 2,
                .slot = nslot, .kind = 4, .flags = 0, .aux = 0,
            };
            if (!write_all(&ndb, sizeof(ndb))) return 19;
        }

        uint32_t payload_len = ih.len > sizeof(ih) ? (ih.len - (uint32_t)sizeof(ih)) : 0;
        uint8_t tmp[256];
        if (payload_len > sizeof(tmp)) payload_len = sizeof(tmp);
        if (payload_len > 0) {
            memcpy(tmp, slot_ptr + sizeof(ih), payload_len);
        }
        struct fuse_out_hdr oh = {
            .len = (uint32_t)sizeof(oh) + payload_len,
            .error = 0,
            .unique = db.token,
        };
        memcpy(slot_ptr, &oh, sizeof(oh));
        if (payload_len > 0) {
            memcpy(slot_ptr + sizeof(oh), tmp, payload_len);
        }
        __atomic_thread_fence(__ATOMIC_RELEASE);
        struct ghfs_doorbell rdb = {
            .token = db.token, .len = oh.len, .error = 0,
            .slot = db.slot, .kind = 2 /* GHFS_DB_REP */, .flags = 0, .aux = 0,
        };
        if (!write_all(&rdb, sizeof(rdb))) return 20;
    }
    return 0;
}
"#;
        std::fs::write(&src, code).expect("write mock_fsd.c");
        let out = Command::new("/usr/bin/clang")
            .args(["-O2", "-Wall", "-Wextra", "-Werror"])
            .arg(&src)
            .arg("-o")
            .arg(&bin)
            .output()
            .expect("compile mock_fsd");
        assert!(
            out.status.success(),
            "clang mock_fsd failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        bin
    }

    #[test]
    fn pshm_fd_is_prox_fdtype_pshm_and_headers_initialized() {
        let dir = TempDir::new("pshm");
        let msix = MsixLog::new();
        let m = Arc::clone(&msix);
        let cfg = FsConfig {
            share_path: PathBuf::new(),
            fsd_bin: None,
            tag: "kosmtest".to_owned(),
            cache_ms: 2500,
            writable: true,
            project: true,
            noflush: true,
            quarantine: false,
        };
        let svc = FsService::start(
            dir.path(),
            &cfg,
            Arc::new(HostCallbacks {
                raise_msix: RaiseMsixHandler::Rust(Arc::new(move |v| m.raise(v))),
                ..HostCallbacks::default()
            }),
        )
        .expect("start FsService");

        let fd = svc.shm_fd();
        assert!(fd > GHFS_SHM_FD);

        // Verify fstat size is exact 26 MiB BAR 4 FS slice.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(fd, &mut st) }, 0);
        assert_eq!(st.st_size as u64, KOSM_BUS_BAR4_FS_SIZE);

        // Verify Darwin kernel classifies `fd` as PROX_FDTYPE_PSHM (required by guesthouse-fsd).
        let mut infos = vec![ProcFdInfo::default(); 512];
        let bytes = unsafe {
            proc_pidinfo(
                libc::getpid(),
                PROC_PIDLISTFDS,
                0,
                infos.as_mut_ptr().cast(),
                (infos.len() * size_of::<ProcFdInfo>()) as c_int,
            )
        };
        assert!(bytes > 0);
        let count = (bytes as usize) / size_of::<ProcFdInfo>();
        let found = infos[..count].iter().find(|i| i.proc_fd == fd).expect("shm fd in fdtable");
        assert_eq!(found.proc_fdtype, PROX_FDTYPE_PSHM, "FS SHM FD must be PROX_FDTYPE_PSHM");

        let view = MappedFs::map(fd, KOSM_BUS_BAR4_FS_SIZE as usize);
        let ghfs = view.ghfs_hdr();
        assert_eq!(ghfs.magic.load(Ordering::Acquire), KOSM_FS_GHFS_SHM_MAGIC);
        assert_eq!(ghfs.version.load(Ordering::Relaxed), KOSM_FS_GHFS_SHM_VERSION);
        assert_eq!(ghfs.depth.load(Ordering::Relaxed), KOSM_FS_DEPTH);
        assert_eq!(ghfs.slot_bytes.load(Ordering::Relaxed), KOSM_FS_SLOT_BYTES);
        assert_eq!(ghfs.jumbo_bytes.load(Ordering::Relaxed), KOSM_FS_JUMBO_BYTES);

        let ctrl = view.ctrl_hdr();
        assert_eq!(ctrl.magic.load(Ordering::Acquire), KOSM_FS_CTRL_MAGIC);
        assert_eq!(ctrl.cache_ms.load(Ordering::Relaxed), 2500);
        assert_eq!(ctrl.fsd_epoch.load(Ordering::Relaxed), 1);
        assert_eq!(ctrl.req_ring_off.load(Ordering::Relaxed), KOSM_FS_REQ_RING_OFF);
        assert_eq!(ctrl.rep_ring_off.load(Ordering::Relaxed), KOSM_FS_REP_RING_OFF);
        assert_eq!(ctrl.notify_ring_off.load(Ordering::Relaxed), KOSM_FS_NOTIFY_RING_OFF);
        assert_eq!(&ctrl.tag_bytes()[..9], b"kosmtest\0");

        let req_ring = view.ring_hdr(KOSM_FS_REQ_RING_OFF);
        let rep_ring = view.ring_hdr(KOSM_FS_REP_RING_OFF);
        let notify_ring = view.ring_hdr(KOSM_FS_NOTIFY_RING_OFF);
        assert_eq!(req_ring.magic.load(Ordering::Acquire), KOSM_BUS_RING_MAGIC);
        assert_eq!(req_ring.capacity.load(Ordering::Relaxed), KOSM_FS_RING_CAPACITY);
        assert_eq!(rep_ring.magic.load(Ordering::Acquire), KOSM_BUS_RING_MAGIC);
        assert_eq!(rep_ring.msix_vector.load(Ordering::Relaxed), u32::from(KOSM_BUS_MSIX_FS_REP));
        assert_eq!(notify_ring.magic.load(Ordering::Acquire), KOSM_BUS_RING_MAGIC);
        assert_eq!(
            notify_ring.msix_vector.load(Ordering::Relaxed),
            u32::from(KOSM_BUS_MSIX_FS_NOTIFY)
        );
    }

    #[test]
    fn mock_fsd_req_rep_notify_msix8_fsevents_and_crash_recovery() {
        let work = TempDir::new("e2e");
        let share = work.path().join("share");
        std::fs::create_dir_all(&share).expect("create share dir");
        let mock_bin = build_mock_fsd(work.path());

        let msix = MsixLog::new();
        let m = Arc::clone(&msix);
        let cfg = FsConfig {
            share_path: share.clone(),
            fsd_bin: Some(mock_bin),
            tag: "hostshare".to_owned(),
            cache_ms: 5000,
            writable: true,
            project: false,
            noflush: true,
            quarantine: false,
        };
        let svc = FsService::start(
            work.path(),
            &cfg,
            Arc::new(HostCallbacks {
                raise_msix: RaiseMsixHandler::Rust(Arc::new(move |v| m.raise(v))),
                ..HostCallbacks::default()
            }),
        )
        .expect("start FsService with mock_fsd");

        let view = MappedFs::map(svc.shm_fd(), KOSM_BUS_BAR4_FS_SIZE as usize);

        // 1. Standard REQ -> REP roundtrip over BAR 4 slot 3 with MSI-X 6.
        let payload = b"zero-vmm-copy-kosm-fs";
        view.push_req(3, 0x1001, 1 /* FUSE_LOOKUP */, payload);
        svc.kick_doorbell(KOSM_FS_QUEUE_REQ);

        let rep = view.pop_rep(Duration::from_secs(3)).expect("REP received");
        assert_eq!(rep.token, 0x1001);
        assert_eq!(rep.slot, 3);
        assert_eq!(rep.error, 0);
        assert_eq!(rep.len, FUSE_OUT_HEADER_LEN + payload.len() as u32);
        assert_eq!(
            view.slot_bytes(3, FUSE_OUT_HEADER_LEN as usize, payload.len()),
            payload
        );
        assert!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_FS_REP), 1, Duration::from_secs(2)) >= 1
        );

        // 2. Async GHFS_DB_NOTIFY -> KosmFsNotifyDesc + MSI-X 8 + notify_consumed ack.
        view.push_req(4, 0x2002, 9001, b"trigger-notify");
        svc.kick_doorbell(KOSM_FS_QUEUE_REQ);

        let notify = view.pop_notify(Duration::from_secs(3)).expect("NOTIFY received");
        assert_eq!(notify.notify_code, 2);
        assert_eq!(notify.len, 40);
        assert!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_FS_NOTIFY), 1, Duration::from_secs(2)) >= 1
        );
        // Verify payload at ghfs_shm.notify_bufs[notify.slot] contains inode 42.
        let n_off = fs_notify_buf_offset(notify.slot).unwrap() as usize;
        let ino = unsafe {
            std::ptr::read_unaligned(
                view.ptr.add(n_off + FUSE_OUT_HEADER_LEN as usize).cast::<u64>(),
            )
        };
        assert_eq!(ino, 42);

        // Kick queue 1 (NOTIFY ack) and confirm ghfs_shm.hdr.notify_consumed advances.
        svc.kick_doorbell(KOSM_FS_QUEUE_NOTIFY);
        let deadline = Instant::now() + Duration::from_secs(2);
        while view.ghfs_hdr().notify_consumed.load(Ordering::Acquire) < 1 {
            assert!(Instant::now() < deadline, "notify_consumed did not advance");
            thread::sleep(Duration::from_millis(5));
        }

        let rep2 = view.pop_rep(Duration::from_secs(3)).expect("REP #2 received");
        assert_eq!(rep2.token, 0x2002);
        assert_eq!(rep2.error, 0);

        // 3. Native macOS FSEvents host file edit -> GHFS_DB_INVAL -> mock_fsd -> MSI-X 8.
        let prev_notify_irqs = msix.wait_at_least(
            u32::from(KOSM_BUS_MSIX_FS_NOTIFY),
            1,
            Duration::from_millis(10),
        );
        std::fs::write(share.join("live_edit.txt"), b"hello-from-macos").expect("write host file");
        assert!(
            msix.wait_at_least(
                u32::from(KOSM_BUS_MSIX_FS_NOTIFY),
                prev_notify_irqs + 1,
                Duration::from_secs(5),
            ) > prev_notify_irqs,
            "FSEvents did not trigger MSI-X 8 notification"
        );
        assert!(view.ghfs_hdr().host_epoch.load(Ordering::Acquire) >= 1);
        // Drain any FSEvents notifications and ack them.
        while view.pop_notify(Duration::from_millis(20)).is_some() {}
        svc.kick_doorbell(KOSM_FS_QUEUE_NOTIFY);

        // 4. Crash recovery: trigger mock_fsd _exit(42) with slot 7 in flight.
        let epoch_before = view.ctrl_hdr().fsd_epoch.load(Ordering::Acquire);
        let restarts_before = view.ctrl_hdr().host_restarts.load(Ordering::Acquire);
        view.push_req(7, 0xdead, 9999, b"crash-now");
        svc.kick_doorbell(KOSM_FS_QUEUE_REQ);

        let crash_rep = view.pop_rep(Duration::from_secs(3)).expect("in-flight -ECONNRESET rep");
        assert_eq!(crash_rep.token, 0xdead);
        assert_eq!(crash_rep.slot, 7);
        assert_eq!(crash_rep.error, LINUX_ECONNRESET);
        assert!(
            msix.wait_at_least(u32::from(KOSM_BUS_MSIX_ADMIN), 1, Duration::from_secs(2)) >= 1
        );
        assert_eq!(view.ctrl_hdr().fsd_epoch.load(Ordering::Acquire), epoch_before + 1);
        assert_eq!(view.ctrl_hdr().host_restarts.load(Ordering::Acquire), restarts_before + 1);

        // 5. After respawn on the SAME SHM FD, a fresh request succeeds cleanly!
        view.push_req(2, 0x3003, 1, b"after-respawn");
        svc.kick_doorbell(KOSM_FS_QUEUE_REQ);
        let post_rep = view.pop_rep(Duration::from_secs(3)).expect("post-respawn REP");
        assert_eq!(post_rep.token, 0x3003);
        assert_eq!(post_rep.slot, 2);
        assert_eq!(post_rep.error, 0);
        assert_eq!(
            view.slot_bytes(2, FUSE_OUT_HEADER_LEN as usize, b"after-respawn".len()),
            b"after-respawn"
        );

        // 6. Malformed slot/len returns immediate -EINVAL without crashing mock_fsd.
        let bad_epoch = view.ctrl_hdr().fsd_epoch.load(Ordering::Acquire);
        let req_hdr = view.ring_hdr(KOSM_FS_REQ_RING_OFF);
        let h = req_hdr.head.load(Ordering::Relaxed);
        let idx = (h & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
        let desc_off = KOSM_FS_REQ_RING_OFF as usize
            + KOSM_FS_RING_DESC_OFF as usize
            + idx * size_of::<KosmFsReqDesc>();
        unsafe {
            std::ptr::write_volatile(
                view.ptr.add(desc_off).cast::<KosmFsReqDesc>(),
                KosmFsReqDesc {
                    token: 0xbad1,
                    len: 10, // < 40 (FUSE_IN_HEADER_LEN)
                    aux: 0,
                    slot: 1,
                    flags: 0,
                    _pad: 0,
                    _reserved: 0,
                },
            );
        }
        req_hdr.head.store(h.wrapping_add(1), Ordering::Release);
        svc.kick_doorbell(KOSM_FS_QUEUE_REQ);
        let bad_rep = view.pop_rep(Duration::from_secs(2)).expect("bad req -EINVAL rep");
        assert_eq!(bad_rep.token, 0xbad1);
        assert_eq!(bad_rep.error, LINUX_EINVAL);
        assert_eq!(view.ctrl_hdr().fsd_epoch.load(Ordering::Acquire), bad_epoch);

        // 7. Explicit host reset() bumps fsd_epoch and cleanly restarts fsd on same SHM.
        let epoch_pre_reset = view.ctrl_hdr().fsd_epoch.load(Ordering::Acquire);
        svc.reset();
        assert_eq!(view.ctrl_hdr().fsd_epoch.load(Ordering::Acquire), epoch_pre_reset + 1);
        view.push_req(5, 0x4004, 1, b"post-reset-ok");
        svc.kick_doorbell(KOSM_FS_QUEUE_REQ);
        let reset_rep = view.pop_rep(Duration::from_secs(3)).expect("post-reset REP");
        assert_eq!(reset_rep.token, 0x4004);
        assert_eq!(reset_rep.error, 0);
        assert_eq!(
            view.slot_bytes(5, FUSE_OUT_HEADER_LEN as usize, b"post-reset-ok".len()),
            b"post-reset-ok"
        );
    }

    #[test]
    fn dry_mode_returns_enodev_cleanly() {
        let dir = TempDir::new("dry");
        let msix = MsixLog::new();
        let m = Arc::clone(&msix);
        let cfg = FsConfig {
            share_path: PathBuf::new(),
            fsd_bin: None,
            tag: "dry".to_owned(),
            cache_ms: 0,
            writable: false,
            project: false,
            noflush: false,
            quarantine: false,
        };
        let svc = FsService::start(
            dir.path(),
            &cfg,
            Arc::new(HostCallbacks {
                raise_msix: RaiseMsixHandler::Rust(Arc::new(move |v| m.raise(v))),
                ..HostCallbacks::default()
            }),
        )
        .expect("start dry FsService");

        let view = MappedFs::map(svc.shm_fd(), KOSM_BUS_BAR4_FS_SIZE as usize);
        view.push_req(0, 0x5555, 26 /* FUSE_INIT */, b"init");
        svc.kick_doorbell(KOSM_FS_QUEUE_REQ);
        let rep = view.pop_rep(Duration::from_secs(2)).expect("dry ENODEV rep");
        assert_eq!(rep.token, 0x5555);
        assert_eq!(rep.error, LINUX_ENODEV);
    }
}
