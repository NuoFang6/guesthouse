// SPDX-License-Identifier: GPL-2.0-or-later
//! Anonymous unlinked POSIX SHM (`PROX_FDTYPE_PSHM`), `ghfs_shm` wire layout,
//! and Kosm-FS ring initialization.

use crate::shm::set_cloexec;
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR4_FS_SIZE, KOSM_BUS_MSIX_FS_NOTIFY, KOSM_BUS_MSIX_FS_REP, KOSM_BUS_MSIX_NONE,
    KOSM_BUS_PAGE_SIZE, KOSM_BUS_RING_F_GUEST_TO_HOST, KOSM_BUS_RING_F_HOST_TO_GUEST,
    KOSM_BUS_RING_F_IRQ_COALESCE, KOSM_BUS_RING_MAGIC, KOSM_BUS_RING_VERSION, KOSM_BUS_SVC_FS,
    KOSM_FS_CTRL_OFF, KOSM_FS_DEPTH, KOSM_FS_GHFS_HDR_OFF, KOSM_FS_GHFS_SHM_MAGIC, KOSM_FS_GHFS_SHM_VERSION,
    KOSM_FS_INVAL_PATH_MAX, KOSM_FS_JUMBO_BYTES, KOSM_FS_MAX_WRITE, KOSM_FS_NOTIFY_RING_OFF,
    KOSM_FS_QUEUE_NOTIFY, KOSM_FS_QUEUE_REQ, KOSM_FS_REP_RING_OFF, KOSM_FS_REQ_RING_OFF,
    KOSM_FS_RING_CAPACITY, KOSM_FS_RING_DESC_OFF, KOSM_FS_RING_REGION_SIZE, KOSM_FS_SLOT_BYTES,
    KOSM_IRQ_ALWAYS, KOSM_IRQ_ARMED, KosmFsCtrlHeader, KosmFsNotifyDesc, KosmFsRepDesc, KosmFsReqDesc,
    KosmRingHdr, RingGeometry, doorbell_offset, fs_inval_path_offset, fs_slot_offset,
};
use std::ffi::{CString, c_int};
use std::io;
use std::mem::{align_of, offset_of, size_of};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

// ---------------------------------------------------------------------------
// Wire constants mirroring qemu/mac/virtiofs/wire.h
// ---------------------------------------------------------------------------

pub(super) const GHFS_SHM_FD: c_int = 3;
pub(super) const GHFS_MAX_CACHE_MS: u32 = 5_000;

pub(super) const FUSE_IN_HEADER_LEN: u32 = 40;
pub(super) const FUSE_OUT_HEADER_LEN: u32 = 16;
const FUSE_WRITE_IN_LEN: u32 = 40;
/// Exact `sizeof(struct ghfs_request)` from `qemu/mac/virtiofs/wire.h`.
pub(super) const GHFS_MAX_REQ_LEN: u32 = FUSE_IN_HEADER_LEN + FUSE_WRITE_IN_LEN + KOSM_FS_MAX_WRITE;

pub(super) const GHFS_DB_REQ: u8 = 1;
pub(super) const GHFS_DB_REP: u8 = 2;
pub(super) const GHFS_DB_INVAL: u8 = 3;
pub(super) const GHFS_DB_NOTIFY: u8 = 4;

pub(super) const GHFS_DB_FLAG_JUMBO: u8 = 1 << 0;
pub(super) const GHFS_DB_FLAG_FORGET: u8 = 1 << 1;
pub(super) const GHFS_DB_FLAG_FULL_INVAL: u8 = 1 << 2;
pub(super) const GHFS_DB_FLAG_REMOVED: u8 = 1 << 3;

// Linux wire errnos (negative values returned in KosmFsRepDesc::error).
pub(super) const LINUX_EBUSY: i32 = -16;
pub(super) const LINUX_ENODEV: i32 = -19;
pub(super) const LINUX_EINVAL: i32 = -22;
pub(super) const LINUX_ECONNRESET: i32 = -104;

/// Exact mirror of `struct ghfs_doorbell` in `qemu/mac/virtiofs/wire.h` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct GhfsDoorbell {
    pub(super) token: u64,
    pub(super) len: u32,
    pub(super) error: i32,
    pub(super) slot: u16,
    pub(super) kind: u8,
    pub(super) flags: u8,
    pub(super) aux: u32,
}

/// Exact mirror of `struct ghfs_shm_header` at offset 0 of `struct ghfs_shm`.
#[repr(C)]
pub(super) struct GhfsShmHeader {
    pub(super) magic: AtomicU64,
    pub(super) version: AtomicU32,
    pub(super) depth: AtomicU32,
    pub(super) slot_bytes: AtomicU32,
    pub(super) jumbo_bytes: AtomicU32,
    pub(super) host_epoch: AtomicU64,
    pub(super) fsd_epoch: AtomicU64,
    pub(super) inval_consumed: AtomicU64,
    pub(super) inval_dropped: AtomicU64,
    pub(super) notify_consumed: AtomicU64,
    pub(super) notify_emitted: AtomicU64,
    pub(super) notify_dropped: AtomicU64,
}

/// Exact mirror of `struct fuse_out_header` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FuseOutHeader {
    pub(super) len: u32,
    pub(super) error: i32,
    pub(super) unique: u64,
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
// Anonymous Unlinked POSIX SHM (PROX_FDTYPE_PSHM)
// ---------------------------------------------------------------------------

/// Moves `fd` to an available descriptor `>= min_fd` with `FD_CLOEXEC` set and
/// closes the original descriptor.
pub(super) fn move_fd_above(fd: OwnedFd, min_fd: c_int) -> io::Result<OwnedFd> {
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
pub(super) struct PshmRegion {
    fd: OwnedFd,
    base: NonNull<u8>,
    size: usize,
}

// SAFETY: `PshmRegion` owns its POSIX shm mapping and FD; shared headers and ring
// indices use atomic operations or SPSC acquire/release synchronization.
unsafe impl Send for PshmRegion {}
unsafe impl Sync for PshmRegion {}

impl PshmRegion {
    pub(super) fn create_unlinked(size: usize) -> io::Result<Self> {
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
    pub(super) fn as_raw_fd(&self) -> RawFd {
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

    pub(super) fn zero_range(&self, offset: usize, len: usize) {
        let ptr = self.ptr_at(offset, len).expect("zero_range offset+len exceeds FS SHM region");
        // SAFETY: `ptr` is valid for `len` writable bytes inside this mapping.
        unsafe { std::ptr::write_bytes(ptr, 0, len) };
    }

    #[inline]
    pub(super) fn ghfs_hdr(&self) -> &GhfsShmHeader {
        let ptr = self
            .ptr_at(KOSM_FS_GHFS_HDR_OFF as usize, size_of::<GhfsShmHeader>())
            .expect("FS SHM smaller than GhfsShmHeader");
        // SAFETY: offset 0 is page-aligned (>= 8 B), stays mapped for `&self`, fields are atomic.
        unsafe { &*ptr.cast::<GhfsShmHeader>() }
    }

    #[inline]
    pub(super) fn ctrl_hdr(&self) -> &KosmFsCtrlHeader {
        let ptr = self
            .ptr_at(KOSM_FS_CTRL_OFF as usize, size_of::<KosmFsCtrlHeader>())
            .expect("FS SHM smaller than KosmFsCtrlHeader");
        // SAFETY: `KOSM_FS_CTRL_OFF` is 16 KiB aligned (>= 8 B), stays mapped for `&self`.
        unsafe { &*ptr.cast::<KosmFsCtrlHeader>() }
    }

    #[inline]
    pub(super) fn ring_hdr_at(&self, offset: u32) -> &KosmRingHdr {
        let off = offset as usize;
        assert!(off.is_multiple_of(align_of::<KosmRingHdr>()));
        let ptr = self.ptr_at(off, size_of::<KosmRingHdr>()).expect("FS ring header offset out of bounds");
        // SAFETY: `offset` is 16 KiB aligned (>= 8 B), stays mapped for `&self`.
        unsafe { &*ptr.cast::<KosmRingHdr>() }
    }

    #[inline]
    pub(super) fn req_desc_at(&self, idx: u64) -> *const KosmFsReqDesc {
        let slot = (idx & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
        let off = KOSM_FS_REQ_RING_OFF as usize
            + KOSM_FS_RING_DESC_OFF as usize
            + slot * size_of::<KosmFsReqDesc>();
        self.ptr_at(off, size_of::<KosmFsReqDesc>()).expect("req desc out of bounds").cast()
    }

    #[inline]
    pub(super) fn rep_desc_at(&self, idx: u64) -> *mut KosmFsRepDesc {
        let slot = (idx & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
        let off = KOSM_FS_REP_RING_OFF as usize
            + KOSM_FS_RING_DESC_OFF as usize
            + slot * size_of::<KosmFsRepDesc>();
        self.ptr_at(off, size_of::<KosmFsRepDesc>()).expect("rep desc out of bounds").cast()
    }

    #[inline]
    pub(super) fn notify_desc_at(&self, idx: u64) -> *mut KosmFsNotifyDesc {
        let slot = (idx & u64::from(KOSM_FS_RING_CAPACITY - 1)) as usize;
        let off = KOSM_FS_NOTIFY_RING_OFF as usize
            + KOSM_FS_RING_DESC_OFF as usize
            + slot * size_of::<KosmFsNotifyDesc>();
        self.ptr_at(off, size_of::<KosmFsNotifyDesc>()).expect("notify desc out of bounds").cast()
    }

    #[inline]
    pub(super) fn slot_ptr(&self, slot: u16) -> Option<*mut u8> {
        let off = fs_slot_offset(slot)? as usize;
        self.ptr_at(off, KOSM_FS_SLOT_BYTES as usize)
    }

    #[inline]
    pub(super) fn inval_path_ptr(&self, slot: u16) -> Option<*mut u8> {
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
// Header & Ring Initialization Helpers
// ---------------------------------------------------------------------------

pub(super) fn init_ghfs_shm_header(shm: &PshmRegion) {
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

pub(super) fn reset_ghfs_shm_counters(shm: &PshmRegion) {
    let hdr = shm.ghfs_hdr();
    hdr.fsd_epoch.store(0, Ordering::Relaxed);
    hdr.inval_consumed.store(0, Ordering::Relaxed);
    hdr.inval_dropped.store(0, Ordering::Relaxed);
    hdr.notify_consumed.store(0, Ordering::Relaxed);
    hdr.notify_emitted.store(0, Ordering::Relaxed);
    hdr.notify_dropped.store(0, Ordering::Relaxed);
    hdr.magic.store(KOSM_FS_GHFS_SHM_MAGIC, Ordering::Release);
}

pub(super) fn init_fs_rings(shm: &PshmRegion) {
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
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_FS, KOSM_FS_QUEUE_REQ).expect("fs req doorbell offset"),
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
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_FS, KOSM_FS_QUEUE_REQ).expect("fs rep doorbell offset"),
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
