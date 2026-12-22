// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Shared-memory input ring ABI definitions, wire constants, and header validators for both
//! Kosm-Bus Direct BAR 4 (`KosmRingHdr`) and legacy QEMU `guesthouse-input-ring` (`RingHeader`).

use std::io;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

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
