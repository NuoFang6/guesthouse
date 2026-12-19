// SPDX-License-Identifier: GPL-2.0-or-later
//! Lock-free shared-memory SPSC binary input ring writer for both:
//! 1. **Kosm-Bus Direct BAR 4** (`<run_dir>/kosm-input.shm` + `<run_dir>/kosm-input.wake`, preferred):
//!    512-byte `KosmRingHdr` (`"KRNG"`, `service_id = 2`, `desc_offset = 4096`, 64-bit `head`/`tail`,
//!    3-state `irq_state` `ALWAYS`/`ARMED`/`FIRED`, and `svc_state` capabilities at offset 384).
//! 2. **Legacy QEMU `guesthouse-input-ring`** (`<run_dir>/input.ring` + `<run_dir>/input.wake`):
//!    Matches `include/ui/kosm-input-ring.h` (qemu/mac/patches/0031-kosm-input.patch) with `"KINP"`.
//!
//! Both formats carry identical 16-byte `RingEvent` entries at offset 4096.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

pub const KOSM_INPUT_MAGIC: u32 = 0x4B49_4E50; // "KINP"
pub const KOSM_INPUT_VERSION: u32 = 1;
pub const KOSM_INPUT_HEADER_SIZE: usize = 4096;
pub const KOSM_INPUT_ENTRY_SIZE: usize = 16;
pub const KOSM_INPUT_DEFAULT_CAPACITY: u32 = 4096;
pub const KOSM_INPUT_MIN_CAPACITY: u32 = 64;
pub const KOSM_INPUT_MAX_CAPACITY: u32 = 65536;

// Kosm-Bus Direct BAR 4 input ring constants (matching shared/kosm-bus-proto)
pub const KOSM_BUS_RING_MAGIC: u32 = 0x4B52_4E47; // "KRNG"
pub const KOSM_BUS_RING_VERSION: u32 = 1;
pub const KOSM_BUS_SVC_INPUT: u32 = 2;
pub const KOSM_BUS_INPUT_DESC_OFFSET: usize = 4096;
pub const KOSM_BUS_INPUT_DEFAULT_CAPACITY: u32 = 2048;
pub const KOSM_BUS_INPUT_SHM_FILE: &str = "kosm-input.shm";
pub const KOSM_BUS_INPUT_WAKE_FILE: &str = "kosm-input.wake";

// 3-state IRQ coalescing protocol (KosmRingHdr.irq_state)
pub const KOSM_IRQ_ALWAYS: u32 = 0;
pub const KOSM_IRQ_ARMED: u32 = 1;
pub const KOSM_IRQ_FIRED: u32 = 2;

// Capability bits advertised in RingHeader.flags
pub const KOSM_INPUT_CAP_MOUSE: u32 = 1 << 0;
pub const KOSM_INPUT_CAP_TABLET: u32 = 1 << 1;
pub const KOSM_INPUT_CAP_KBD: u32 = 1 << 2;
pub const KOSM_INPUT_CAP_VIRTIO: u32 = 1 << 3;

// Event flags (RingEvent.flags)
pub const KOSM_INPUT_FLAG_SYNC: u8 = 1 << 0;
pub const KOSM_INPUT_FLAG_NO_COALESCE: u8 = 1 << 1;

// Pointer targets for KIND_POINTER_TARGET
pub const KOSM_INPUT_POINTER_TABLET: u32 = 0;
pub const KOSM_INPUT_POINTER_MOUSE: u32 = 1;

// Axes
pub const KOSM_INPUT_AXIS_X: u32 = 0;
pub const KOSM_INPUT_AXIS_Y: u32 = 1;
pub const KOSM_INPUT_WHEEL_VERTICAL: u32 = 0;
pub const KOSM_INPUT_WHEEL_HORIZONTAL: u32 = 1;

// Event kinds
pub const KIND_NOP: u8 = 0;
pub const KIND_KEY: u8 = 1;
pub const KIND_BTN: u8 = 2;
pub const KIND_REL: u8 = 3;
pub const KIND_ABS: u8 = 4;
pub const KIND_WHEEL: u8 = 5;
pub const KIND_POINTER_TARGET: u8 = 6;
pub const KIND_SYNC: u8 = 7;
pub const KIND_REL_XY: u8 = 8;
pub const KIND_ABS_XY: u8 = 9;

// Button codes (match QEMU InputButton)
pub const BTN_LEFT: u32 = 0;
pub const BTN_MIDDLE: u32 = 1;
pub const BTN_RIGHT: u32 = 2;
pub const BTN_WHEEL_UP: u32 = 3;
pub const BTN_WHEEL_DOWN: u32 = 4;
pub const BTN_SIDE: u32 = 5;
pub const BTN_EXTRA: u32 = 6;
pub const BTN_WHEEL_LEFT: u32 = 7;
pub const BTN_WHEEL_RIGHT: u32 = 8;

/// Fixed 16-byte binary input event stored in the shared-memory ring.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingEvent {
    pub kind: u8,
    pub flags: u8,
    pub pad: u16,
    pub code: u32,
    pub value: i32,
    pub seq_or_ts: u32,
}

/// Shared-memory ring header (4096 bytes), aligned to 128-byte cache lines.
#[repr(C)]
pub struct RingHeader {
    // Cache line 0 (bytes 0..128): setup metadata and live capabilities
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub capacity: AtomicU32,
    pub entry_size: AtomicU32,
    pub flags: AtomicU32,
    pub qemu_pid: AtomicU32,
    pub generation: AtomicU64,
    _pad0: [u8; 96],

    // Cache line 1 (bytes 128..256): producer-owned
    pub head: AtomicU32,
    pub writer_epoch: AtomicU32,
    pub dropped_full: AtomicU64,
    pub wakes_sent: AtomicU64,
    _pad1: [u8; 104],

    // Cache line 2 (bytes 256..384): consumer-owned
    pub tail: AtomicU32,
    pub reader_sleeping: AtomicU32,
    pub active_pointer: AtomicU32,
    _reserved2: AtomicU32,
    pub events_consumed: AtomicU64,
    pub batches_drained: AtomicU64,
    _pad2: [u8; 96],

    // Pad header to 4096 bytes
    _pad_page: [u8; KOSM_INPUT_HEADER_SIZE - 384],
}

const _: () = {
    assert!(std::mem::size_of::<RingEvent>() == KOSM_INPUT_ENTRY_SIZE);
    assert!(std::mem::size_of::<RingHeader>() == KOSM_INPUT_HEADER_SIZE);
    assert!(std::mem::offset_of!(RingHeader, head) == 128);
    assert!(std::mem::offset_of!(RingHeader, tail) == 256);
};

/// Kosm-Bus BAR 4 SPSC ring header (512 bytes = 4 × 128 B cache lines), matching
/// `struct kosm_ring_hdr` in `shared/kosm-bus-proto/include/kosm_bus_proto.h`.
#[repr(C)]
pub struct KosmRingHdr {
    // Line 0 (0..128): Geometry & identity
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub service_id: AtomicU32,
    pub queue_id: AtomicU32,
    pub capacity: AtomicU32,
    pub entry_size: AtomicU32,
    pub desc_offset: AtomicU32,
    pub data_offset: AtomicU32,
    pub data_size: AtomicU32,
    pub flags: AtomicU32,
    pub msix_vector: AtomicU32,
    pub doorbell_offset: AtomicU32,
    pub region_size: AtomicU64,
    _pad0: [u8; 72],

    // Line 1 (128..256): Producer-owned hot cache line
    pub head: AtomicU64,
    pub prod_sleeping: AtomicU32,
    pub prod_epoch: AtomicU32,
    pub prod_kicks: AtomicU64,
    pub prod_full: AtomicU64,
    _pad1: [u8; 96],

    // Line 2 (256..384): Consumer-owned hot cache line
    pub tail: AtomicU64,
    pub cons_sleeping: AtomicU32,
    pub irq_state: AtomicU32,
    pub epoch: AtomicU32,
    pub cons_flags: AtomicU32,
    pub cons_irqs: AtomicU64,
    pub cons_batches: AtomicU64,
    _pad2: [u8; 88],

    // Line 3 (384..512): Service-private state (`active_pointer@384`, `caps@388`)
    pub active_pointer: AtomicU32,
    pub caps: AtomicU32,
    _svc_rest: [u8; 120],
}

const _: () = {
    assert!(std::mem::size_of::<KosmRingHdr>() == 512);
    assert!(std::mem::offset_of!(KosmRingHdr, region_size) == 48);
    assert!(std::mem::offset_of!(KosmRingHdr, head) == 128);
    assert!(std::mem::offset_of!(KosmRingHdr, prod_sleeping) == 136);
    assert!(std::mem::offset_of!(KosmRingHdr, prod_epoch) == 140);
    assert!(std::mem::offset_of!(KosmRingHdr, prod_kicks) == 144);
    assert!(std::mem::offset_of!(KosmRingHdr, prod_full) == 152);
    assert!(std::mem::offset_of!(KosmRingHdr, tail) == 256);
    assert!(std::mem::offset_of!(KosmRingHdr, cons_sleeping) == 264);
    assert!(std::mem::offset_of!(KosmRingHdr, irq_state) == 268);
    assert!(std::mem::offset_of!(KosmRingHdr, epoch) == 272);
    assert!(std::mem::offset_of!(KosmRingHdr, cons_batches) == 288);
    assert!(std::mem::offset_of!(KosmRingHdr, active_pointer) == 384);
    assert!(std::mem::offset_of!(KosmRingHdr, caps) == 388);
};

impl RingEvent {
    pub const fn key(linux_code: u16, down: bool, sync: bool) -> Self {
        Self {
            kind: KIND_KEY,
            flags: if sync { KOSM_INPUT_FLAG_SYNC } else { 0 },
            pad: 0,
            code: linux_code as u32,
            value: if down { 1 } else { 0 },
            seq_or_ts: 0,
        }
    }

    pub const fn button(button_code: u32, down: bool, sync: bool) -> Self {
        Self {
            kind: KIND_BTN,
            flags: if sync { KOSM_INPUT_FLAG_SYNC } else { 0 },
            pad: 0,
            code: button_code,
            value: if down { 1 } else { 0 },
            seq_or_ts: 0,
        }
    }

    pub const fn rel_xy(dx: i32, dy: i32) -> Self {
        Self {
            kind: KIND_REL_XY,
            flags: KOSM_INPUT_FLAG_SYNC,
            pad: 0,
            code: dx as u32,
            value: dy,
            seq_or_ts: 0,
        }
    }

    pub const fn abs_xy(x: u32, y: u32) -> Self {
        Self {
            kind: KIND_ABS_XY,
            flags: KOSM_INPUT_FLAG_SYNC,
            pad: 0,
            code: x,
            value: y as i32,
            seq_or_ts: 0,
        }
    }

    pub const fn wheel(axis: u32, notches: i32) -> Self {
        Self {
            kind: KIND_WHEEL,
            flags: KOSM_INPUT_FLAG_SYNC,
            pad: 0,
            code: axis,
            value: notches,
            seq_or_ts: 0,
        }
    }

    pub const fn pointer_target(mouse: bool) -> Self {
        Self {
            kind: KIND_POINTER_TARGET,
            flags: 0,
            pad: 0,
            code: if mouse { KOSM_INPUT_POINTER_MOUSE } else { KOSM_INPUT_POINTER_TABLET },
            value: 0,
            seq_or_ts: 0,
        }
    }

    pub const fn sync() -> Self {
        Self { kind: KIND_SYNC, flags: 0, pad: 0, code: 0, value: 0, seq_or_ts: 0 }
    }

    pub const fn with_ts(mut self, seq_or_ts: u32) -> Self {
        self.seq_or_ts = seq_or_ts;
        self
    }
}

pub const fn capacity_valid(cap: u32) -> bool {
    cap >= KOSM_INPUT_MIN_CAPACITY && cap <= KOSM_INPUT_MAX_CAPACITY && cap.is_power_of_two()
}

pub const fn ring_bytes(cap: u32) -> usize {
    KOSM_INPUT_HEADER_SIZE + (cap as usize) * KOSM_INPUT_ENTRY_SIZE
}

/// Derives `<run_dir>/input.ring` from a standard `<run_dir>/input.sock` QMP path.
pub fn ring_path_for_qmp(qmp_path: &Path) -> Option<PathBuf> {
    if qmp_path.file_name().and_then(|n| n.to_str()) == Some(crate::launch::INPUT_SOCKET_FILE) {
        Some(qmp_path.with_file_name(crate::launch::INPUT_RING_FILE))
    } else {
        None
    }
}

/// Derives the sibling Kosm-Bus `<run_dir>/kosm-input.shm` path when given `<run_dir>/input.ring`.
pub fn kosm_bus_shm_path_for(ring_path: &Path) -> Option<PathBuf> {
    if ring_path.file_name().and_then(|n| n.to_str()) == Some(crate::launch::INPUT_RING_FILE) {
        Some(ring_path.with_file_name(KOSM_BUS_INPUT_SHM_FILE))
    } else {
        None
    }
}

/// Derives `<path>.wake` (replacing a `.ring` or `.shm` extension when present).
pub fn wake_path_for_ring(ring_path: &Path) -> PathBuf {
    if matches!(ring_path.extension().and_then(|e| e.to_str()), Some("ring" | "shm")) {
        ring_path.with_extension("wake")
    } else {
        let mut os = ring_path.as_os_str().to_os_string();
        os.push(".wake");
        PathBuf::from(os)
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains nul"))
}

/// Validates a mapped legacy `RingHeader` against `file_len` and returns its slot capacity.
pub fn validate_header(hdr: &RingHeader, file_len: usize) -> io::Result<u32> {
    if file_len < KOSM_INPUT_HEADER_SIZE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "input ring truncated"));
    }
    let magic = hdr.magic.load(Ordering::Acquire);
    let version = hdr.version.load(Ordering::Relaxed);
    let cap = hdr.capacity.load(Ordering::Relaxed);
    let entry_size = hdr.entry_size.load(Ordering::Relaxed);

    if magic != KOSM_INPUT_MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid input ring magic"));
    }
    if version != KOSM_INPUT_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unsupported input ring version"));
    }
    if entry_size as usize != KOSM_INPUT_ENTRY_SIZE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid input ring entry size"));
    }
    if !capacity_valid(cap) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid input ring capacity"));
    }
    if file_len < ring_bytes(cap) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "input ring shorter than declared capacity"));
    }
    Ok(cap)
}

/// Validates a mapped Kosm-Bus BAR 4 `KosmRingHdr` against `file_len` and returns `(capacity, desc_offset)`.
pub fn validate_kosm_bus_header(hdr: &KosmRingHdr, file_len: usize) -> io::Result<(u32, usize)> {
    if file_len < KOSM_BUS_INPUT_DESC_OFFSET {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "kosm-bus input ring truncated"));
    }
    let magic = hdr.magic.load(Ordering::Acquire);
    let version = hdr.version.load(Ordering::Relaxed);
    let service_id = hdr.service_id.load(Ordering::Relaxed);
    let cap = hdr.capacity.load(Ordering::Relaxed);
    let entry_size = hdr.entry_size.load(Ordering::Relaxed);
    let desc_offset = hdr.desc_offset.load(Ordering::Relaxed) as usize;

    if magic != KOSM_BUS_RING_MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid kosm-bus ring magic"));
    }
    if version != KOSM_BUS_RING_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unsupported kosm-bus ring version"));
    }
    if service_id != KOSM_BUS_SVC_INPUT {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected kosm-bus service_id"));
    }
    if entry_size as usize != KOSM_INPUT_ENTRY_SIZE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid kosm-bus input entry size"));
    }
    if desc_offset != KOSM_BUS_INPUT_DESC_OFFSET {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid kosm-bus input desc_offset"));
    }
    if !capacity_valid(cap) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid kosm-bus input capacity"));
    }
    let needed = desc_offset
        .checked_add((cap as usize).saturating_mul(KOSM_INPUT_ENTRY_SIZE))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "kosm-bus input ring size overflow"))?;
    if file_len < needed {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kosm-bus input ring shorter than declared capacity",
        ));
    }
    Ok((cap, desc_offset))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RingFormat {
    Legacy,
    KosmBus,
}

/// Producer handle to either Kosm-Bus Direct BAR 4 (`kosm-input.shm`) or legacy QEMU
/// `guesthouse-input-ring` (`input.ring`).
pub struct InputRingWriter {
    format: RingFormat,
    base: NonNull<u8>,
    map_size: usize,
    desc_offset: usize,
    capacity: u32,
    mask: u32,
    generation: u64,
    epoch: u32,
    qemu_pid: u32,
    dev: u64,
    ino: u64,
    ring_path: PathBuf,
    wake_fd: OwnedFd,
    seq: u32,
}

// SAFETY: `InputRingWriter` owns its mmap and fd exclusively; concurrent access is serialized by `&mut self`.
unsafe impl Send for InputRingWriter {}

impl InputRingWriter {
    /// Opens an existing input ring at `ring_path` and its sibling wake FIFO.
    ///
    /// When `ring_path` names `<run_dir>/input.ring`, prefers the Kosm-Bus Direct BAR 4 ring
    /// `<run_dir>/kosm-input.shm` + `<run_dir>/kosm-input.wake` if present and valid, falling back
    /// seamlessly to legacy `input.ring`.
    pub fn open(ring_path: &Path) -> io::Result<Self> {
        if let Some(shm_path) = kosm_bus_shm_path_for(ring_path)
            && let Ok(writer) = Self::open_with_wake(&shm_path, &wake_path_for_ring(&shm_path))
        {
            return Ok(writer);
        }
        Self::open_with_wake(ring_path, &wake_path_for_ring(ring_path))
    }

    /// Opens the preferred input ring in the same run folder as `qmp_path` (`kosm-input.shm` first,
    /// then legacy `input.ring`).
    pub fn open_for_qmp(qmp_path: &Path) -> io::Result<Self> {
        let ring_path = ring_path_for_qmp(qmp_path)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not an input QMP socket path"))?;
        Self::open(&ring_path)
    }

    pub fn open_with_wake(ring_path: &Path, wake_path: &Path) -> io::Result<Self> {
        let c_ring = c_path(ring_path)?;
        // SAFETY: `c_ring` is nul-terminated; fd is wrapped immediately in OwnedFd on success.
        let raw_fd =
            unsafe { libc::open(c_ring.as_ptr(), libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let ring_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(ring_fd.as_raw_fd(), &mut st) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "input ring is not a regular file"));
        }
        let file_len = usize::try_from(st.st_size)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "negative ring file size"))?;
        if file_len < KOSM_INPUT_HEADER_SIZE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "input ring shorter than header"));
        }

        // Map the header page first to detect format and validate declared capacity.
        let hdr_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                KOSM_INPUT_HEADER_SIZE,
                libc::PROT_READ,
                libc::MAP_SHARED,
                ring_fd.as_raw_fd(),
                0,
            )
        };
        if hdr_ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let probe_res = {
            // SAFETY: `hdr_ptr` is page-aligned and mapped for KOSM_INPUT_HEADER_SIZE bytes.
            let magic = unsafe { &*(hdr_ptr as *const AtomicU32) }.load(Ordering::Acquire);
            if magic == KOSM_BUS_RING_MAGIC {
                let hdr = unsafe { &*(hdr_ptr as *const KosmRingHdr) };
                validate_kosm_bus_header(hdr, file_len)
                    .map(|(cap, desc_offset)| (RingFormat::KosmBus, cap, desc_offset))
            } else {
            let hdr = unsafe { &*(hdr_ptr as *const RingHeader) };
            validate_header(hdr, file_len)
                    .map(|cap| (RingFormat::Legacy, cap, KOSM_INPUT_HEADER_SIZE))
            }
        };
        unsafe { libc::munmap(hdr_ptr, KOSM_INPUT_HEADER_SIZE) };
        let (format, capacity, desc_offset) = probe_res?;
        let map_size = desc_offset + (capacity as usize) * KOSM_INPUT_ENTRY_SIZE;

        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                ring_fd.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(mapped.cast::<u8>()).ok_or_else(|| io::Error::other("mmap returned null"))?;

        // Open wake FIFO non-blocking with F_SETNOSIGPIPE so a dead QEMU yields EPIPE instead of SIGPIPE.
        let c_wake = c_path(wake_path)?;
        let raw_wake = unsafe {
            libc::open(
                c_wake.as_ptr(),
                libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_wake < 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
            return Err(err);
        }
        let wake_fd = unsafe { OwnedFd::from_raw_fd(raw_wake) };
        unsafe {
            libc::fcntl(wake_fd.as_raw_fd(), libc::F_SETNOSIGPIPE, 1);
        }

        // Re-validate after opening the wake FIFO (protects against racing QEMU shutdown/restart).
        let (generation, epoch, qemu_pid) = match format {
            RingFormat::Legacy => {
            // SAFETY: `base` is page-aligned and valid for `map_size` bytes.
            let hdr = unsafe { &*(base.as_ptr() as *const RingHeader) };
            if validate_header(hdr, map_size).is_err() {
                unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
                return Err(io::Error::new(io::ErrorKind::InvalidData, "input ring became invalid"));
            }
            hdr.writer_epoch.fetch_add(1, Ordering::Relaxed);
                (hdr.generation.load(Ordering::Relaxed), 0, hdr.qemu_pid.load(Ordering::Relaxed))
            }
            RingFormat::KosmBus => {
                // SAFETY: `base` is page-aligned and valid for `map_size` bytes.
                let hdr = unsafe { &*(base.as_ptr() as *const KosmRingHdr) };
                if validate_kosm_bus_header(hdr, map_size).is_err() {
                    unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "kosm-bus input ring became invalid",
                    ));
                }
                hdr.prod_epoch.fetch_add(1, Ordering::Relaxed);
                (0, hdr.epoch.load(Ordering::Acquire), 0)
            }
        };

        Ok(Self {
            format,
            base,
            map_size,
            desc_offset,
            capacity,
            mask: capacity - 1,
            generation,
            epoch,
            qemu_pid,
            dev: st.st_dev as u64,
            ino: st.st_ino,
            ring_path: ring_path.to_path_buf(),
            wake_fd,
            seq: 1,
        })
    }

    /// True when attached to a Kosm-Bus Direct BAR 4 `kosm-input.shm` ring.
    pub fn is_kosm_bus(&self) -> bool {
        self.format == RingFormat::KosmBus
    }

    #[inline]
    fn header(&self) -> &RingHeader {
        debug_assert_eq!(self.format, RingFormat::Legacy);
        // SAFETY: `self.base` is page-aligned and mapped for at least KOSM_INPUT_HEADER_SIZE bytes.
        unsafe { &*(self.base.as_ptr() as *const RingHeader) }
    }

    #[inline]
    fn kosm_header(&self) -> &KosmRingHdr {
        debug_assert_eq!(self.format, RingFormat::KosmBus);
        // SAFETY: `self.base` is page-aligned and mapped for at least 4096 bytes (>= 512 B).
        unsafe { &*(self.base.as_ptr() as *const KosmRingHdr) }
    }

    #[inline]
    fn entry_ptr(&self, idx: u32) -> *mut RingEvent {
        let slot = (idx & self.mask) as usize;
        // SAFETY: `slot < self.capacity`, and `self.map_size == self.desc_offset + capacity * 16`.
        unsafe { self.base.as_ptr().add(self.desc_offset).cast::<RingEvent>().add(slot) }
    }

    /// Live capability flags published by QEMU or the Kosm-Bus input service.
    pub fn capabilities(&self) -> u32 {
        match self.format {
            RingFormat::Legacy => self.header().flags.load(Ordering::Acquire),
            RingFormat::KosmBus => self.kosm_header().caps.load(Ordering::Acquire),
        }
    }

    /// True if QEMU advertises a relative mouse device alongside the tablet.
    pub fn has_mouse(&self) -> bool {
        (self.capabilities() & KOSM_INPUT_CAP_MOUSE) != 0
    }

    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    pub fn events_consumed(&self) -> u64 {
        match self.format {
            RingFormat::Legacy => self.header().events_consumed.load(Ordering::Acquire),
            RingFormat::KosmBus => self.kosm_header().tail.load(Ordering::Acquire),
        }
    }

    pub fn batches_drained(&self) -> u64 {
        match self.format {
            RingFormat::Legacy => self.header().batches_drained.load(Ordering::Acquire),
            RingFormat::KosmBus => self.kosm_header().cons_batches.load(Ordering::Acquire),
        }
    }

    pub fn wakes_sent(&self) -> u64 {
        match self.format {
            RingFormat::Legacy => self.header().wakes_sent.load(Ordering::Relaxed),
            RingFormat::KosmBus => self.kosm_header().prod_kicks.load(Ordering::Relaxed),
        }
    }

    pub fn dropped_full(&self) -> u64 {
        match self.format {
            RingFormat::Legacy => self.header().dropped_full.load(Ordering::Relaxed),
            RingFormat::KosmBus => self.kosm_header().prod_full.load(Ordering::Relaxed),
        }
    }

    /// Checks whether the mapped ring still belongs to the same live QEMU instance.
    pub fn is_alive(&self) -> bool {
        match self.format {
            RingFormat::Legacy => {
        let hdr = self.header();
        if hdr.magic.load(Ordering::Acquire) != KOSM_INPUT_MAGIC
            || hdr.generation.load(Ordering::Relaxed) != self.generation
        {
            return false;
        }
        if self.qemu_pid > 0 {
            let rc = unsafe { libc::kill(self.qemu_pid as libc::pid_t, 0) };
            if rc != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
                return false;
            }
        }
            }
            RingFormat::KosmBus => {
                let hdr = self.kosm_header();
                if hdr.magic.load(Ordering::Acquire) != KOSM_BUS_RING_MAGIC
                    || hdr.epoch.load(Ordering::Acquire) != self.epoch
                {
                    return false;
                }
            }
        }
        if let Ok(c_ring) = c_path(&self.ring_path) {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::lstat(c_ring.as_ptr(), &mut st) } != 0
                || st.st_dev as u64 != self.dev
                || st.st_ino != self.ino
            {
                return false;
            }
        }
        true
    }

    /// Pushes a single event into the ring with Dekker / IRQ-coalescing wake suppression.
    pub fn push(&mut self, event: RingEvent) -> io::Result<bool> {
        Ok(self.push_batch(&[event])? == 1)
    }

    /// Pushes up to `events.len()` events in one atomic `head` advance and at most one wake byte.
    pub fn push_batch(&mut self, events: &[RingEvent]) -> io::Result<usize> {
        if events.is_empty() {
            return Ok(0);
        }
        match self.format {
            RingFormat::Legacy => self.push_batch_legacy(events),
            RingFormat::KosmBus => self.push_batch_kosm_bus(events),
        }
    }

    fn push_batch_legacy(&mut self, events: &[RingEvent]) -> io::Result<usize> {
        let hdr = self.header();
        if hdr.magic.load(Ordering::Acquire) != KOSM_INPUT_MAGIC {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "input ring closed by QEMU"));
        }

        let head = hdr.head.load(Ordering::Relaxed);
        let tail = hdr.tail.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);
        if used > self.capacity {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "corrupt input ring indices"));
        }
        let free = (self.capacity - used) as usize;
        let to_write = events.len().min(free);
        if to_write < events.len() {
            hdr.dropped_full.fetch_add((events.len() - to_write) as u64, Ordering::Relaxed);
        }
        if to_write == 0 {
            // Even when full, wake the consumer if it is somehow parked.
            fence(Ordering::SeqCst);
            if hdr.reader_sleeping.compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                self.ring_doorbell()?;
            }
            return Ok(0);
        }

        let mut seq = self.seq;
        for (i, &orig) in events[..to_write].iter().enumerate() {
            let mut ev = orig;
            if ev.seq_or_ts == 0 {
                ev.seq_or_ts = seq;
                seq = seq.wrapping_add(1).max(1);
            }
            // SAFETY: slot is owned by producer because `used + i < capacity`.
            unsafe {
                std::ptr::write(self.entry_ptr(head.wrapping_add(i as u32)), ev);
            }
        }

        // Publish written entries, then Dekker SeqCst fence before checking reader_sleeping.
        // Atomically claim the 1 -> 0 sleep transition so burst events arriving before QEMU
        // wakes up do not issue redundant wake syscalls.
        hdr.head.store(head.wrapping_add(to_write as u32), Ordering::Release);
        fence(Ordering::SeqCst);
        let should_wake =
            hdr.reader_sleeping.compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire).is_ok();
        self.seq = seq;
        if should_wake {
            self.ring_doorbell()?;
        }
        Ok(to_write)
    }

    fn push_batch_kosm_bus(&mut self, events: &[RingEvent]) -> io::Result<usize> {
        let hdr = self.kosm_header();
        if hdr.magic.load(Ordering::Acquire) != KOSM_BUS_RING_MAGIC {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "kosm-bus input ring closed"));
        }

        let head = hdr.head.load(Ordering::Relaxed);
        let tail = hdr.tail.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);
        if used > u64::from(self.capacity) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "corrupt kosm-bus input ring indices"));
        }
        let free = (u64::from(self.capacity) - used) as usize;
        let to_write = events.len().min(free);
        if to_write < events.len() {
            hdr.prod_full.fetch_add((events.len() - to_write) as u64, Ordering::Relaxed);
        }
        if to_write == 0 {
            fence(Ordering::SeqCst);
            self.maybe_wake_kosm_bus()?;
            return Ok(0);
        }

        let mut seq = self.seq;
        for (i, &orig) in events[..to_write].iter().enumerate() {
            let mut ev = orig;
            if ev.seq_or_ts == 0 {
                ev.seq_or_ts = seq;
                seq = seq.wrapping_add(1).max(1);
            }
            // SAFETY: slot is owned by producer because `used + i < capacity`.
            unsafe {
                std::ptr::write(self.entry_ptr((head.wrapping_add(i as u64)) as u32), ev);
            }
        }

        hdr.head.store(head.wrapping_add(to_write as u64), Ordering::Release);
        fence(Ordering::SeqCst);
        self.seq = seq;
        self.maybe_wake_kosm_bus()?;
        Ok(to_write)
    }

    fn maybe_wake_kosm_bus(&self) -> io::Result<()> {
        let hdr = self.kosm_header();
        let irq = hdr.irq_state.load(Ordering::Acquire);
        let should_wake = if irq == KOSM_IRQ_ALWAYS {
            true
        } else if irq == KOSM_IRQ_ARMED {
            hdr.irq_state
                .compare_exchange(KOSM_IRQ_ARMED, KOSM_IRQ_FIRED, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        } else {
            false
        };
        if should_wake {
            self.ring_doorbell()?;
        }
        Ok(())
    }

    fn ring_doorbell(&self) -> io::Result<()> {
        let byte: u8 = 1;
        // SAFETY: valid 1-byte buffer and non-blocking wake_fd with F_SETNOSIGPIPE.
        let rc = unsafe { libc::write(self.wake_fd.as_raw_fd(), (&byte as *const u8).cast(), 1) };
        if rc == 1 {
            match self.format {
                RingFormat::Legacy => {
            self.header().wakes_sent.fetch_add(1, Ordering::Relaxed);
                }
                RingFormat::KosmBus => {
                    self.kosm_header().prod_kicks.fetch_add(1, Ordering::Relaxed);
                }
            }
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            // EAGAIN means the FIFO already has unread wake bytes queued for QEMU.
            Some(libc::EAGAIN) | Some(libc::EINTR) => Ok(()),
            _ => Err(err),
        }
    }
}

impl Drop for InputRingWriter {
    fn drop(&mut self) {
        // SAFETY: `self.base` was returned by `mmap(..., self.map_size, ...)`.
        unsafe {
            libc::munmap(self.base.as_ptr().cast(), self.map_size);
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Stand-in QEMU consumer for unit and integration tests.
    pub struct FakeRingServer {
        base: NonNull<u8>,
        map_size: usize,
        capacity: u32,
        mask: u32,
        wake_fd: OwnedFd,
        pub ring_path: PathBuf,
        pub wake_path: PathBuf,
    }

    unsafe impl Send for FakeRingServer {}

    impl FakeRingServer {
        pub fn create(ring_path: PathBuf, capacity: u32, caps: u32) -> io::Result<Self> {
            assert!(capacity_valid(capacity));
            let wake_path = wake_path_for_ring(&ring_path);
            let map_size = ring_bytes(capacity);
            let _ = std::fs::remove_file(&ring_path);
            let _ = std::fs::remove_file(&wake_path);

            let c_ring = c_path(&ring_path)?;
            let raw_fd = unsafe {
                libc::open(
                    c_ring.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                    0o600,
                )
            };
            if raw_fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let ring_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            if unsafe { libc::ftruncate(ring_fd.as_raw_fd(), map_size as libc::off_t) } < 0 {
                return Err(io::Error::last_os_error());
            }
            let mapped = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    map_size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    ring_fd.as_raw_fd(),
                    0,
                )
            };
            if mapped == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let base = NonNull::new(mapped.cast::<u8>()).unwrap();
            unsafe { std::ptr::write_bytes(base.as_ptr(), 0, map_size) };

            let hdr = unsafe { &*(base.as_ptr() as *const RingHeader) };
            hdr.version.store(KOSM_INPUT_VERSION, Ordering::Relaxed);
            hdr.capacity.store(capacity, Ordering::Relaxed);
            hdr.entry_size.store(KOSM_INPUT_ENTRY_SIZE as u32, Ordering::Relaxed);
            hdr.flags.store(caps, Ordering::Relaxed);
            hdr.qemu_pid.store(std::process::id(), Ordering::Relaxed);
            hdr.generation.store(0x1234_5678_9ABC_DEF0, Ordering::Relaxed);
            hdr.reader_sleeping.store(1, Ordering::Relaxed);

            let c_wake = c_path(&wake_path)?;
            if unsafe { libc::mkfifo(c_wake.as_ptr(), 0o600) } < 0 {
                unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
                return Err(io::Error::last_os_error());
            }
            let raw_wake =
                unsafe { libc::open(c_wake.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
            if raw_wake < 0 {
                let err = io::Error::last_os_error();
                unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
                return Err(err);
            }
            let wake_fd = unsafe { OwnedFd::from_raw_fd(raw_wake) };

            hdr.magic.store(KOSM_INPUT_MAGIC, Ordering::Release);
            Ok(Self { base, map_size, capacity, mask: capacity - 1, wake_fd, ring_path, wake_path })
        }

        pub fn header(&self) -> &RingHeader {
            unsafe { &*(self.base.as_ptr() as *const RingHeader) }
        }

        /// Waits up to `timeout_ms` on the wake FIFO and drains all available events with Dekker protocol.
        pub fn drain(&self, timeout_ms: i32) -> Vec<RingEvent> {
            let hdr = self.header();
            let mut out = Vec::new();
            let mut pfd = libc::pollfd { fd: self.wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            if hdr.head.load(Ordering::Acquire) == hdr.tail.load(Ordering::Relaxed) && timeout_ms != 0 {
                unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            }
            let mut sink = [0u8; 64];
            while unsafe { libc::read(self.wake_fd.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) } > 0 {}

            loop {
                hdr.reader_sleeping.store(0, Ordering::Release);
                let mut tail = hdr.tail.load(Ordering::Acquire);
                let head = hdr.head.load(Ordering::Acquire);
                let avail = head.wrapping_sub(tail);
                if avail > 0 && avail <= self.capacity {
                    for i in 0..avail {
                        let slot = ((tail.wrapping_add(i)) & self.mask) as usize;
                        let ev = unsafe {
                            std::ptr::read(
                                self.base.as_ptr().add(KOSM_INPUT_HEADER_SIZE).cast::<RingEvent>().add(slot),
                            )
                        };
                        out.push(ev);
                    }
                    tail = tail.wrapping_add(avail);
                    hdr.tail.store(tail, Ordering::Release);
                    hdr.events_consumed.fetch_add(avail as u64, Ordering::Relaxed);
                    hdr.batches_drained.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                hdr.reader_sleeping.store(1, Ordering::Relaxed);
                fence(Ordering::SeqCst);
                if hdr.head.load(Ordering::Acquire) == tail {
                    break;
                }
            }
            out
        }
    }

    impl Drop for FakeRingServer {
        fn drop(&mut self) {
            self.header().magic.store(0, Ordering::Release);
            unsafe { libc::munmap(self.base.as_ptr().cast(), self.map_size) };
            let _ = std::fs::remove_file(&self.wake_path);
            let _ = std::fs::remove_file(&self.ring_path);
        }
    }

    /// Stand-in Kosm-Bus BAR 4 (`kosm-input.shm` + `kosm-input.wake`) guest consumer for tests.
    pub struct FakeKosmInputServer {
        base: NonNull<u8>,
        map_size: usize,
        capacity: u32,
        mask: u32,
        wake_fd: OwnedFd,
        pub shm_path: PathBuf,
        pub wake_path: PathBuf,
    }

    unsafe impl Send for FakeKosmInputServer {}

    impl FakeKosmInputServer {
        pub fn create(shm_path: PathBuf, capacity: u32, caps: u32) -> io::Result<Self> {
            assert!(capacity_valid(capacity));
            let wake_path = wake_path_for_ring(&shm_path);
            let map_size = (KOSM_BUS_INPUT_DESC_OFFSET + (capacity as usize) * KOSM_INPUT_ENTRY_SIZE)
                .max(64 * 1024);
            let _ = std::fs::remove_file(&shm_path);
            let _ = std::fs::remove_file(&wake_path);

            let c_shm = c_path(&shm_path)?;
            let raw_fd = unsafe {
                libc::open(
                    c_shm.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                    0o600,
                )
            };
            if raw_fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let shm_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            if unsafe { libc::ftruncate(shm_fd.as_raw_fd(), map_size as libc::off_t) } < 0 {
                return Err(io::Error::last_os_error());
            }
            let mapped = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    map_size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    shm_fd.as_raw_fd(),
                    0,
                )
            };
            if mapped == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let base = NonNull::new(mapped.cast::<u8>()).unwrap();
            unsafe { std::ptr::write_bytes(base.as_ptr(), 0, map_size) };

            let hdr = unsafe { &*(base.as_ptr() as *const KosmRingHdr) };
            hdr.version.store(KOSM_BUS_RING_VERSION, Ordering::Relaxed);
            hdr.service_id.store(KOSM_BUS_SVC_INPUT, Ordering::Relaxed);
            hdr.capacity.store(capacity, Ordering::Relaxed);
            hdr.entry_size.store(KOSM_INPUT_ENTRY_SIZE as u32, Ordering::Relaxed);
            hdr.desc_offset.store(KOSM_BUS_INPUT_DESC_OFFSET as u32, Ordering::Relaxed);
            hdr.region_size.store(map_size as u64, Ordering::Relaxed);
            hdr.irq_state.store(KOSM_IRQ_ARMED, Ordering::Relaxed);
            hdr.caps.store(caps, Ordering::Relaxed);

            let c_wake = c_path(&wake_path)?;
            if unsafe { libc::mkfifo(c_wake.as_ptr(), 0o600) } < 0 {
                unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
                return Err(io::Error::last_os_error());
            }
            let raw_wake =
                unsafe { libc::open(c_wake.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
            if raw_wake < 0 {
                let err = io::Error::last_os_error();
                unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
                return Err(err);
            }
            let wake_fd = unsafe { OwnedFd::from_raw_fd(raw_wake) };

            hdr.magic.store(KOSM_BUS_RING_MAGIC, Ordering::Release);
            Ok(Self { base, map_size, capacity, mask: capacity - 1, wake_fd, shm_path, wake_path })
        }

        pub fn header(&self) -> &KosmRingHdr {
            unsafe { &*(self.base.as_ptr() as *const KosmRingHdr) }
        }

        pub fn read_wake_bytes(&self) -> usize {
            let mut total = 0usize;
            let mut buf = [0u8; 64];
            loop {
                let n = unsafe {
                    libc::read(self.wake_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                };
                if n > 0 {
                    total += n as usize;
                } else {
                    break;
                }
            }
            total
        }

        pub fn read_event_at(&self, slot: usize) -> RingEvent {
            assert!(slot < self.capacity as usize);
            unsafe {
                std::ptr::read(
                    self.base.as_ptr().add(KOSM_BUS_INPUT_DESC_OFFSET).cast::<RingEvent>().add(slot),
                )
            }
        }

        pub fn drain(&self) -> Vec<RingEvent> {
            let hdr = self.header();
            let mut out = Vec::new();
            let mut tail = hdr.tail.load(Ordering::Acquire);
            let head = hdr.head.load(Ordering::Acquire);
            let avail = head.wrapping_sub(tail);
            if avail > 0 && avail <= u64::from(self.capacity) {
                for i in 0..avail {
                    let slot = ((tail.wrapping_add(i)) as u32 & self.mask) as usize;
                    out.push(self.read_event_at(slot));
                }
                tail = tail.wrapping_add(avail);
                hdr.tail.store(tail, Ordering::Release);
                hdr.cons_batches.fetch_add(1, Ordering::Relaxed);
            }
            out
        }
    }

    impl Drop for FakeKosmInputServer {
        fn drop(&mut self) {
            self.header().magic.store(0, Ordering::Release);
            unsafe { libc::munmap(self.base.as_ptr().cast(), self.map_size) };
            let _ = std::fs::remove_file(&self.wake_path);
            let _ = std::fs::remove_file(&self.shm_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{FakeKosmInputServer, FakeRingServer};
    use super::*;
    use std::fs;
    use std::thread;

    #[test]
    fn round_trip_events_wrap_around_and_dekker_wake() {
        let dir = tempfile::tempdir().unwrap();
        let ring_path = dir.path().join("input.ring");
        let server = FakeRingServer::create(
            ring_path.clone(),
            64,
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD | KOSM_INPUT_CAP_VIRTIO,
        )
        .unwrap();

        let mut writer = InputRingWriter::open(&ring_path).unwrap();
        assert!(writer.has_mouse());
        assert!(writer.is_alive());
        assert_eq!(writer.capacity(), 64);

        // Push 200 events across multiple wrap-arounds of the 64-slot ring.
        let mut received = Vec::new();
        for i in 0..200i32 {
            assert!(writer.push(RingEvent::rel_xy(i, -i)).unwrap());
            if i % 32 == 31 || i == 199 {
                received.extend(server.drain(100));
            }
        }
        assert_eq!(received.len(), 200);
        for (i, ev) in received.iter().enumerate() {
            assert_eq!(ev.kind, KIND_REL_XY);
            assert_eq!(ev.code as i32, i as i32);
            assert_eq!(ev.value, -(i as i32));
        }
        assert_eq!(writer.dropped_full(), 0);
        assert_eq!(writer.events_consumed(), 200);
        // Only the first event in each burst while sleeping should have needed a wake byte.
        assert!(writer.wakes_sent() <= 20, "too many wakes: {}", writer.wakes_sent());
    }

    #[test]
    fn dekker_suppresses_wakes_while_consumer_is_awake() {
        let dir = tempfile::tempdir().unwrap();
        let ring_path = dir.path().join("input.ring");
        let server = FakeRingServer::create(ring_path.clone(), 256, KOSM_INPUT_CAP_MOUSE).unwrap();
        let mut writer = InputRingWriter::open(&ring_path).unwrap();

        // Mark consumer awake (reader_sleeping = 0): producer must emit zero wake syscalls.
        server.header().reader_sleeping.store(0, Ordering::Release);
        for i in 0..100 {
            assert!(writer.push(RingEvent::abs_xy(i, i)).unwrap());
        }
        assert_eq!(writer.wakes_sent(), 0);
        assert_eq!(server.drain(0).len(), 100);
    }

    #[test]
    fn full_ring_drops_gracefully_without_overwriting_unread_slots() {
        let dir = tempfile::tempdir().unwrap();
        let ring_path = dir.path().join("input.ring");
        let server = FakeRingServer::create(ring_path.clone(), 64, KOSM_INPUT_CAP_MOUSE).unwrap();
        let mut writer = InputRingWriter::open(&ring_path).unwrap();

        for i in 0..64 {
            assert!(writer.push(RingEvent::abs_xy(i, i)).unwrap());
        }
        assert!(!writer.push(RingEvent::abs_xy(999, 999)).unwrap());
        assert_eq!(writer.dropped_full(), 1);

        let drained = server.drain(0);
        assert_eq!(drained.len(), 64);
        assert_eq!(drained[0].code, 0);
        assert_eq!(drained[63].code, 63);
    }

    #[test]
    fn malformed_ring_headers_are_rejected() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Truncated file
        let p = dir.path().join("short.ring");
        fs::write(&p, vec![0u8; 128]).unwrap();
        assert!(InputRingWriter::open(&p).is_err());

        // 2. Bad magic
        let mut buf = vec![0u8; ring_bytes(64)];
        buf[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_ne_bytes());
        buf[4..8].copy_from_slice(&KOSM_INPUT_VERSION.to_ne_bytes());
        buf[8..12].copy_from_slice(&64u32.to_ne_bytes());
        buf[12..16].copy_from_slice(&(KOSM_INPUT_ENTRY_SIZE as u32).to_ne_bytes());
        let p = dir.path().join("bad_magic.ring");
        fs::write(&p, &buf).unwrap();
        assert!(InputRingWriter::open(&p).is_err());

        // 3. Non-power-of-two capacity
        buf[0..4].copy_from_slice(&KOSM_INPUT_MAGIC.to_ne_bytes());
        buf[8..12].copy_from_slice(&100u32.to_ne_bytes());
        let p = dir.path().join("bad_cap.ring");
        fs::write(&p, &buf).unwrap();
        assert!(InputRingWriter::open(&p).is_err());

        // 4. Capacity larger than file size
        buf[8..12].copy_from_slice(&4096u32.to_ne_bytes());
        let p = dir.path().join("trunc_cap.ring");
        fs::write(&p, &buf).unwrap();
        assert!(InputRingWriter::open(&p).is_err());

        // 5. Wrong entry size
        buf[8..12].copy_from_slice(&64u32.to_ne_bytes());
        buf[12..16].copy_from_slice(&32u32.to_ne_bytes());
        let p = dir.path().join("bad_esize.ring");
        fs::write(&p, &buf).unwrap();
        assert!(InputRingWriter::open(&p).is_err());
    }

    #[test]
    fn dead_server_is_detected_cleanly_without_sigpipe() {
        let dir = tempfile::tempdir().unwrap();
        let ring_path = dir.path().join("input.ring");
        let server = FakeRingServer::create(ring_path.clone(), 64, KOSM_INPUT_CAP_MOUSE).unwrap();
        let mut writer = InputRingWriter::open(&ring_path).unwrap();
        assert!(writer.is_alive());
        drop(server);
        assert!(!writer.is_alive());
        assert!(writer.push(RingEvent::rel_xy(1, 2)).is_err());
    }

    #[test]
    fn concurrent_producer_consumer_loses_zero_events_across_threads() {
        let dir = tempfile::tempdir().unwrap();
        let ring_path = dir.path().join("input.ring");
        let server = FakeRingServer::create(ring_path.clone(), 512, KOSM_INPUT_CAP_MOUSE).unwrap();
        let mut writer = InputRingWriter::open(&ring_path).unwrap();

        let consumer = thread::spawn(move || {
            let mut got = 0usize;
            let mut sum_x = 0i64;
            let mut sum_y = 0i64;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while got < 10_000 && std::time::Instant::now() < deadline {
                for ev in server.drain(20) {
                    if ev.kind == KIND_REL_XY {
                        got += 1;
                        sum_x += ev.code as i32 as i64;
                        sum_y += ev.value as i64;
                    }
                }
            }
            (got, sum_x, sum_y)
        });

        for i in 1..=10_000i32 {
            while !writer.push(RingEvent::rel_xy(1, -2).with_ts(i as u32)).unwrap() {
                thread::yield_now();
            }
        }
        let (got, sum_x, sum_y) = consumer.join().unwrap();
        assert_eq!(got, 10_000);
        assert_eq!(sum_x, 10_000);
        assert_eq!(sum_y, -20_000);
    }

    #[test]
    fn derives_ring_and_wake_paths() {
        assert_eq!(
            ring_path_for_qmp(Path::new("/s/Run/vm/input.sock")),
            Some(PathBuf::from("/s/Run/vm/input.ring"))
        );
        assert_eq!(ring_path_for_qmp(Path::new("/s/Run/vm/rmhost-qmp.sock")), None);
        assert_eq!(
            wake_path_for_ring(Path::new("/s/Run/vm/input.ring")),
            PathBuf::from("/s/Run/vm/input.wake")
        );
        assert_eq!(
            wake_path_for_ring(Path::new("/s/Run/vm/kosm-input.shm")),
            PathBuf::from("/s/Run/vm/kosm-input.wake")
        );
    }

    #[test]
    fn prefers_kosm_bus_shm_ahead_of_legacy_ring_and_coalesces_irq_state() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("input.ring");
        let shm_path = dir.path().join(KOSM_BUS_INPUT_SHM_FILE);
        let qmp_path = dir.path().join("input.sock");

        // Both legacy input.ring and kosm-input.shm exist in the same run_dir.
        let _legacy = FakeRingServer::create(legacy_path.clone(), 64, 0).unwrap();
        let server = FakeKosmInputServer::create(
            shm_path.clone(),
            KOSM_BUS_INPUT_DEFAULT_CAPACITY,
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD,
        )
        .unwrap();

        let mut writer = InputRingWriter::open(&legacy_path).unwrap();
        assert!(writer.is_kosm_bus(), "must prefer kosm-input.shm ahead of input.ring");
        assert!(writer.has_mouse(), "has_mouse must read caps bit 0 from svc_state[4..8]");
        assert!(writer.is_alive());
        assert_eq!(writer.capacity(), KOSM_BUS_INPUT_DEFAULT_CAPACITY);

        // open_for_qmp also picks kosm-input.shm directly.
        let writer_qmp = InputRingWriter::open_for_qmp(&qmp_path).unwrap();
        assert!(writer_qmp.is_kosm_bus());
        drop(writer_qmp);

        // Initial irq_state is ARMED (1): first push transitions ARMED -> FIRED (2) and fires 1 wake byte.
        assert_eq!(server.header().irq_state.load(Ordering::Acquire), KOSM_IRQ_ARMED);
        assert!(writer.push(RingEvent::rel_xy(17, -9)).unwrap());
        assert_eq!(server.header().irq_state.load(Ordering::Acquire), KOSM_IRQ_FIRED);
        assert_eq!(writer.wakes_sent(), 1);
        assert_eq!(server.read_wake_bytes(), 1);

        // Verify exact 16-byte RingEvent written at offset 4096 (slot 0).
        let ev0 = server.read_event_at(0);
        assert_eq!(ev0.kind, KIND_REL_XY);
        assert_eq!(ev0.code as i32, 17);
        assert_eq!(ev0.value, -9);

        // Subsequent pushes while irq_state == FIRED (2) must emit ZERO duplicate wake bytes.
        for i in 1..50i32 {
            assert!(writer.push(RingEvent::abs_xy(i as u32, (i * 2) as u32)).unwrap());
        }
        assert_eq!(writer.wakes_sent(), 1);
        assert_eq!(server.read_wake_bytes(), 0);

        let drained = server.drain();
        assert_eq!(drained.len(), 50);
        assert_eq!(writer.events_consumed(), 50);
        assert_eq!(writer.batches_drained(), 1);

        // Re-arming to ALWAYS (0) fires a wake on every push.
        server.header().irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
        assert!(writer.push(RingEvent::key(30, true, true)).unwrap());
        assert!(writer.push(RingEvent::key(30, false, true)).unwrap());
        assert_eq!(writer.wakes_sent(), 3);
        assert_eq!(server.read_wake_bytes(), 2);

        // Clearing mouse bit in svc_state[4..8] updates has_mouse() live.
        server.header().caps.store(KOSM_INPUT_CAP_TABLET, Ordering::Release);
        assert!(!writer.has_mouse());

        // Dropping server zeroes magic and unlinks kosm-input.shm -> is_alive() becomes false.
        drop(server);
        assert!(!writer.is_alive());
        assert!(writer.push(RingEvent::sync()).is_err());
    }
}
