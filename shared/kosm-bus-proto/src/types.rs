// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Core `#[repr(C)]` Kosm-Bus wire structures matching `include/kosm_bus_proto.h`:
//! service directory entries, shared-memory SPSC ring headers, generic
//! descriptors, and the shared Admin Page with its clock seqlock.

use core::mem::{align_of, offset_of, size_of};
use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering, fence};

use crate::constants::*;
use crate::ring::{RingGeometry, validate_bar4_layout};

/// Service Directory entry (64 bytes, 16 entries at BAR 0 `0x1000..0x13FF`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmSvcDesc {
    pub service_id: u32,
    pub version: u32,
    pub flags: u32,
    pub state: u32,
    pub num_queues: u16,
    pub msix_base: u16,
    pub msix_count: u16,
    pub doorbell_page: u16,
    pub shm_offset: u64,
    pub shm_size: u64,
    pub features: u64,
    pub epoch: u32,
    pub doorbell_stride: u32,
    pub max_ring_entries: u32,
    pub reserved: u32,
}

/// Shared-memory SPSC ring header (512 bytes = 4 × 128 B cache lines).
///
/// All runtime-shared fields use atomic types so concurrent access across
/// guest/host shared memory is race-free under the Rust memory model.
#[repr(C)]
pub struct KosmRingHdr {
    // Line 0 (0..128): Geometry & identity (immutable after bind)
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
    _pad0: [AtomicU8; 72],

    // Line 1 (128..256): Producer-owned hot cache line
    pub head: AtomicU64,
    pub prod_sleeping: AtomicU32,
    pub prod_epoch: AtomicU32,
    pub prod_kicks: AtomicU64,
    pub prod_full: AtomicU64,
    _pad1: [AtomicU8; 96],

    // Line 2 (256..384): Consumer-owned hot cache line
    pub tail: AtomicU64,
    pub cons_sleeping: AtomicU32,
    pub irq_state: AtomicU32,
    pub epoch: AtomicU32,
    pub cons_flags: AtomicU32,
    pub cons_irqs: AtomicU64,
    pub cons_batches: AtomicU64,
    _pad2: [AtomicU8; 88],

    // Line 3 (384..512): Service-private state
    pub svc_state: [AtomicU8; 128],
}

impl KosmRingHdr {
    /// Creates a zero-initialized ring header.
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            magic: AtomicU32::new(0),
            version: AtomicU32::new(0),
            service_id: AtomicU32::new(0),
            queue_id: AtomicU32::new(0),
            capacity: AtomicU32::new(0),
            entry_size: AtomicU32::new(0),
            desc_offset: AtomicU32::new(0),
            data_offset: AtomicU32::new(0),
            data_size: AtomicU32::new(0),
            flags: AtomicU32::new(0),
            msix_vector: AtomicU32::new(KOSM_BUS_MSIX_NONE),
            doorbell_offset: AtomicU32::new(0),
            region_size: AtomicU64::new(0),
            _pad0: [const { AtomicU8::new(0) }; 72],
            head: AtomicU64::new(0),
            prod_sleeping: AtomicU32::new(0),
            prod_epoch: AtomicU32::new(0),
            prod_kicks: AtomicU64::new(0),
            prod_full: AtomicU64::new(0),
            _pad1: [const { AtomicU8::new(0) }; 96],
            tail: AtomicU64::new(0),
            cons_sleeping: AtomicU32::new(0),
            irq_state: AtomicU32::new(KOSM_IRQ_ALWAYS),
            epoch: AtomicU32::new(0),
            cons_flags: AtomicU32::new(0),
            cons_irqs: AtomicU64::new(0),
            cons_batches: AtomicU64::new(0),
            _pad2: [const { AtomicU8::new(0) }; 88],
            svc_state: [const { AtomicU8::new(0) }; 128],
        }
    }

    /// Atomically snapshots Line 0 geometry fields to eliminate TOCTOU races
    /// when validating a shared-memory ring header.
    #[must_use]
    pub fn snapshot_geometry(&self) -> RingGeometry {
        RingGeometry {
            magic: self.magic.load(Ordering::Acquire),
            version: self.version.load(Ordering::Relaxed),
            service_id: self.service_id.load(Ordering::Relaxed),
            queue_id: self.queue_id.load(Ordering::Relaxed),
            capacity: self.capacity.load(Ordering::Relaxed),
            entry_size: self.entry_size.load(Ordering::Relaxed),
            desc_offset: self.desc_offset.load(Ordering::Relaxed),
            data_offset: self.data_offset.load(Ordering::Relaxed),
            data_size: self.data_size.load(Ordering::Relaxed),
            flags: self.flags.load(Ordering::Relaxed),
            msix_vector: self.msix_vector.load(Ordering::Relaxed),
            doorbell_offset: self.doorbell_offset.load(Ordering::Relaxed),
            region_size: self.region_size.load(Ordering::Relaxed),
        }
    }

    /// Writes geometry fields to Line 0 and publishes `magic` last with
    /// release ordering.
    pub fn publish_geometry(&self, geom: &RingGeometry) {
        self.version.store(geom.version, Ordering::Relaxed);
        self.service_id.store(geom.service_id, Ordering::Relaxed);
        self.queue_id.store(geom.queue_id, Ordering::Relaxed);
        self.capacity.store(geom.capacity, Ordering::Relaxed);
        self.entry_size.store(geom.entry_size, Ordering::Relaxed);
        self.desc_offset.store(geom.desc_offset, Ordering::Relaxed);
        self.data_offset.store(geom.data_offset, Ordering::Relaxed);
        self.data_size.store(geom.data_size, Ordering::Relaxed);
        self.flags.store(geom.flags, Ordering::Relaxed);
        self.msix_vector.store(geom.msix_vector, Ordering::Relaxed);
        self.doorbell_offset.store(geom.doorbell_offset, Ordering::Relaxed);
        self.region_size.store(geom.region_size, Ordering::Relaxed);
        self.magic.store(geom.magic, Ordering::Release);
    }

    /// Atomically loads a 4-byte-aligned little-endian `u32` from Line 3 `svc_state`.
    ///
    /// # Panics
    /// Panics if `byte_offset` is not 4-byte aligned or `byte_offset + 4 > 128`.
    #[inline]
    #[must_use]
    pub fn svc_state_load_u32(&self, byte_offset: usize, order: Ordering) -> u32 {
        assert!(byte_offset.is_multiple_of(4) && byte_offset + 4 <= self.svc_state.len());
        let ptr = core::ptr::addr_of!(self.svc_state[byte_offset]).cast::<u32>().cast_mut();
        // SAFETY: `KosmRingHdr` is 8-byte aligned, `svc_state` is at offset 384 (multiple of 8),
        // `byte_offset` is a multiple of 4 and within bounds, and all accesses to this 4-byte
        // slot use atomic operations via `AtomicU32` on little-endian targets.
        unsafe { AtomicU32::from_ptr(ptr).load(order) }
    }

    /// Atomically stores a 4-byte-aligned little-endian `u32` into Line 3 `svc_state`.
    ///
    /// # Panics
    /// Panics if `byte_offset` is not 4-byte aligned or `byte_offset + 4 > 128`.
    #[inline]
    pub fn svc_state_store_u32(&self, byte_offset: usize, val: u32, order: Ordering) {
        assert!(byte_offset.is_multiple_of(4) && byte_offset + 4 <= self.svc_state.len());
        let ptr = core::ptr::addr_of!(self.svc_state[byte_offset]).cast::<u32>().cast_mut();
        // SAFETY: `KosmRingHdr` is 8-byte aligned, `svc_state` is at offset 384 (multiple of 8),
        // `byte_offset` is a multiple of 4 and within bounds, and `AtomicU8` uses `UnsafeCell`.
        unsafe { AtomicU32::from_ptr(ptr).store(val, order) }
    }
}

/// Generic 32-byte ring descriptor.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmDesc {
    pub cookie: u64,
    pub offset: u32,
    pub len: u32,
    pub opcode: u16,
    pub flags: u16,
    pub status_or_aux: i32,
    pub meta: u64,
}

/// Shared Admin Page (4096 bytes), carrying host identity, clock seqlock,
/// host memory pressure telemetry, and per-service live epochs/states.
#[repr(C)]
pub struct KosmAdminPage {
    // Line 0 (0..128): Hub identity and negotiated features
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub host_epoch: AtomicU32,
    pub host_state: AtomicU32,
    pub active_features: AtomicU64,
    pub num_services: AtomicU32,
    pub reserved0: AtomicU32,
    _pad0: [AtomicU8; 96],

    // Line 1 (128..256): Clock seqlock (odd clock_seq while updating)
    pub clock_seq: AtomicU32,
    pub clock_flags: AtomicU32,
    pub vtimer_offset: AtomicU64,
    pub host_counter: AtomicU64,
    pub counter_frequency: AtomicU64,
    pub host_wall_ns: AtomicU64,
    _pad1: [AtomicU8; 88],

    // Line 2 (256..384): Host memory pressure & MemCtrl telemetry
    pub host_pressure_level: AtomicU32,
    pub memctrl_flags: AtomicU32,
    pub host_available_bytes: AtomicU64,
    pub guest_target_bytes: AtomicU64,
    pub hostmem_used_bytes: AtomicU64,
    _pad2: [AtomicU8; 96],

    // Line 3 (384..512): Per-service live epochs and states
    pub service_epochs: [AtomicU32; KOSM_BUS_MAX_SERVICES as usize],
    pub service_states: [AtomicU32; KOSM_BUS_MAX_SERVICES as usize],

    // Lines 4..31 (512..4096): Reserved for v1.x extensions
    pub(crate) _reserved_tail: [AtomicU8; KOSM_BUS_ADMIN_PAGE_SIZE as usize - 512],
}

/// Consistent snapshot read from `KosmAdminPage`'s clock seqlock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockSnapshot {
    pub vtimer_offset: u64,
    pub host_counter: u64,
    pub counter_frequency: u64,
    pub host_wall_ns: u64,
}

impl KosmAdminPage {
    /// Creates a zero-initialized admin page.
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            magic: AtomicU32::new(0),
            version: AtomicU32::new(0),
            host_epoch: AtomicU32::new(0),
            host_state: AtomicU32::new(KOSM_BUS_HOST_STARTING),
            active_features: AtomicU64::new(0),
            num_services: AtomicU32::new(0),
            reserved0: AtomicU32::new(0),
            _pad0: [const { AtomicU8::new(0) }; 96],
            clock_seq: AtomicU32::new(0),
            clock_flags: AtomicU32::new(0),
            vtimer_offset: AtomicU64::new(0),
            host_counter: AtomicU64::new(0),
            counter_frequency: AtomicU64::new(0),
            host_wall_ns: AtomicU64::new(0),
            _pad1: [const { AtomicU8::new(0) }; 88],
            host_pressure_level: AtomicU32::new(KOSM_BUS_PRESSURE_NORMAL),
            memctrl_flags: AtomicU32::new(0),
            host_available_bytes: AtomicU64::new(0),
            guest_target_bytes: AtomicU64::new(0),
            hostmem_used_bytes: AtomicU64::new(0),
            _pad2: [const { AtomicU8::new(0) }; 96],
            service_epochs: [const { AtomicU32::new(0) }; KOSM_BUS_MAX_SERVICES as usize],
            service_states: [const { AtomicU32::new(0) }; KOSM_BUS_MAX_SERVICES as usize],
            _reserved_tail: [const { AtomicU8::new(0) }; KOSM_BUS_ADMIN_PAGE_SIZE as usize - 512],
        }
    }

    /// Publishes a clock sample using a host-private `seq` counter so the writer
    /// never trusts or reloads `clock_seq` from shared memory.
    ///
    /// Single-writer only (host hub). Advances `seq` through odd (in-progress) to
    /// a non-zero even sequence number with release ordering (skipping `0` on wrap).
    pub fn write_clock_with_seq(&self, seq: &mut u32, sample: ClockSnapshot) {
        let base = *seq & !1;
        let (odd, even) = if base >= u32::MAX - 1 { (1u32, 2u32) } else { (base + 1, base + 2) };
        self.clock_seq.store(odd, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        self.vtimer_offset.store(sample.vtimer_offset, Ordering::Relaxed);
        self.host_counter.store(sample.host_counter, Ordering::Relaxed);
        self.counter_frequency.store(sample.counter_frequency, Ordering::Relaxed);
        self.host_wall_ns.store(sample.host_wall_ns, Ordering::Relaxed);
        self.clock_seq.store(even, Ordering::Release);
        *seq = even;
    }

    /// Publishes a clock sample using the Line 1 seqlock protocol.
    ///
    /// Single-writer only (host hub). Prefer [`Self::write_clock_with_seq`] with a
    /// host-private counter when the page is mapped into untrusted guest memory.
    pub fn write_clock(&self, sample: ClockSnapshot) {
        let mut seq = self.clock_seq.load(Ordering::Relaxed);
        self.write_clock_with_seq(&mut seq, sample);
    }

    /// Attempts up to `max_retries` times to read a consistent clock sample
    /// from the Line 1 seqlock. Returns `None` if no sample has been published
    /// (`clock_seq == 0`) or retries are exhausted while a writer is active.
    #[must_use]
    pub fn read_clock(&self, max_retries: u32) -> Option<ClockSnapshot> {
        for _ in 0..max_retries {
            let s1 = self.clock_seq.load(Ordering::Acquire);
            if s1 == 0 || (s1 & 1) != 0 {
                core::hint::spin_loop();
                continue;
            }
            let vtimer_offset = self.vtimer_offset.load(Ordering::Relaxed);
            let host_counter = self.host_counter.load(Ordering::Relaxed);
            let counter_frequency = self.counter_frequency.load(Ordering::Relaxed);
            let host_wall_ns = self.host_wall_ns.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            let s2 = self.clock_seq.load(Ordering::Relaxed);
            if s1 == s2 {
                return Some(ClockSnapshot { vtimer_offset, host_counter, counter_frequency, host_wall_ns });
            }
            core::hint::spin_loop();
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Compile-Time Core ABI & BAR 0 / BAR 4 / MSI-X Assertions
// ---------------------------------------------------------------------------

const _: () = {
    // KosmSvcDesc (64 B)
    assert!(size_of::<KosmSvcDesc>() == 64);
    assert!(align_of::<KosmSvcDesc>() == 8);
    assert!(offset_of!(KosmSvcDesc, service_id) == 0);
    assert!(offset_of!(KosmSvcDesc, version) == 4);
    assert!(offset_of!(KosmSvcDesc, flags) == 8);
    assert!(offset_of!(KosmSvcDesc, state) == 12);
    assert!(offset_of!(KosmSvcDesc, num_queues) == 16);
    assert!(offset_of!(KosmSvcDesc, msix_base) == 18);
    assert!(offset_of!(KosmSvcDesc, msix_count) == 20);
    assert!(offset_of!(KosmSvcDesc, doorbell_page) == 22);
    assert!(offset_of!(KosmSvcDesc, shm_offset) == 24);
    assert!(offset_of!(KosmSvcDesc, shm_size) == 32);
    assert!(offset_of!(KosmSvcDesc, features) == 40);
    assert!(offset_of!(KosmSvcDesc, epoch) == 48);
    assert!(offset_of!(KosmSvcDesc, doorbell_stride) == 52);
    assert!(offset_of!(KosmSvcDesc, max_ring_entries) == 56);
    assert!(offset_of!(KosmSvcDesc, reserved) == 60);

    // KosmRingHdr (512 B, 4 x 128 B cache lines)
    assert!(size_of::<KosmRingHdr>() == 512);
    assert!(size_of::<KosmRingHdr>() == 4 * KOSM_BUS_CACHE_LINE as usize);
    assert!(align_of::<KosmRingHdr>() == 8);
    assert!(offset_of!(KosmRingHdr, magic) == 0);
    assert!(offset_of!(KosmRingHdr, region_size) == 48);
    assert!(offset_of!(KosmRingHdr, head) == 128);
    assert!(offset_of!(KosmRingHdr, prod_sleeping) == 136);
    assert!(offset_of!(KosmRingHdr, prod_epoch) == 140);
    assert!(offset_of!(KosmRingHdr, prod_kicks) == 144);
    assert!(offset_of!(KosmRingHdr, prod_full) == 152);
    assert!(offset_of!(KosmRingHdr, tail) == 256);
    assert!(offset_of!(KosmRingHdr, cons_sleeping) == 264);
    assert!(offset_of!(KosmRingHdr, irq_state) == 268);
    assert!(offset_of!(KosmRingHdr, epoch) == 272);
    assert!(offset_of!(KosmRingHdr, cons_flags) == 276);
    assert!(offset_of!(KosmRingHdr, cons_irqs) == 280);
    assert!(offset_of!(KosmRingHdr, cons_batches) == 288);
    assert!(offset_of!(KosmRingHdr, svc_state) == 384);

    // KosmDesc (32 B)
    assert!(size_of::<KosmDesc>() == 32);
    assert!(align_of::<KosmDesc>() == 8);
    assert!(offset_of!(KosmDesc, cookie) == 0);
    assert!(offset_of!(KosmDesc, offset) == 8);
    assert!(offset_of!(KosmDesc, len) == 12);
    assert!(offset_of!(KosmDesc, opcode) == 16);
    assert!(offset_of!(KosmDesc, flags) == 18);
    assert!(offset_of!(KosmDesc, status_or_aux) == 20);
    assert!(offset_of!(KosmDesc, meta) == 24);

    // KosmAdminPage (4096 B)
    assert!(size_of::<KosmAdminPage>() == KOSM_BUS_ADMIN_PAGE_SIZE as usize);
    assert!(size_of::<KosmAdminPage>() <= KOSM_BUS_PAGE_SIZE as usize);
    assert!(align_of::<KosmAdminPage>() == 8);
    assert!(offset_of!(KosmAdminPage, magic) == 0);
    assert!(offset_of!(KosmAdminPage, active_features) == 16);
    assert!(offset_of!(KosmAdminPage, clock_seq) == 128);
    assert!(offset_of!(KosmAdminPage, vtimer_offset) == 136);
    assert!(offset_of!(KosmAdminPage, host_counter) == 144);
    assert!(offset_of!(KosmAdminPage, counter_frequency) == 152);
    assert!(offset_of!(KosmAdminPage, host_wall_ns) == 160);
    assert!(offset_of!(KosmAdminPage, host_pressure_level) == 256);
    assert!(offset_of!(KosmAdminPage, service_epochs) == 384);
    assert!(offset_of!(KosmAdminPage, service_states) == 448);
    assert!(offset_of!(KosmAdminPage, _reserved_tail) == 512);

    // BAR 0 layout invariants
    assert!(
        KOSM_BUS_REG_SVC_DIR_BASE + KOSM_BUS_MAX_SERVICES * size_of::<KosmSvcDesc>() as u32
            == KOSM_BUS_REG_SVC_DIR_END
    );
    assert!(KOSM_BUS_REG_SVC_DIR_END <= KOSM_BUS_PAGE_SIZE);
    assert!(KOSM_BUS_DOORBELL_BASE + KOSM_BUS_MAX_SERVICES * KOSM_BUS_PAGE_SIZE == KOSM_BUS_DOORBELL_END);
    assert!(KOSM_BUS_DOORBELL_END == KOSM_BUS_MSIX_TABLE_OFFSET);
    assert!(KOSM_BUS_MSIX_TABLE_OFFSET + KOSM_BUS_PAGE_SIZE == KOSM_BUS_MSIX_PBA_OFFSET);
    assert!(KOSM_BUS_MSIX_PBA_OFFSET + KOSM_BUS_PAGE_SIZE <= KOSM_BUS_BAR0_SIZE);
    assert!(KOSM_BUS_BAR0_PAGES * KOSM_BUS_PAGE_SIZE == KOSM_BUS_BAR0_SIZE);

    // BAR 4 layout invariants
    assert!(KOSM_BUS_BAR4_INPUT_OFFSET + KOSM_BUS_BAR4_INPUT_SIZE == KOSM_BUS_BAR4_FS_OFFSET);
    assert!(KOSM_BUS_BAR4_FS_OFFSET + KOSM_BUS_BAR4_FS_SIZE == KOSM_BUS_BAR4_VDEC_OFFSET);
    assert!(KOSM_BUS_BAR4_VDEC_OFFSET + KOSM_BUS_BAR4_VDEC_SIZE == KOSM_BUS_BAR4_STREAM_OFFSET);
    assert!(KOSM_BUS_BAR4_STREAM_OFFSET + KOSM_BUS_BAR4_STREAM_SIZE == KOSM_BUS_BAR4_NET_OFFSET);
    assert!(KOSM_BUS_BAR4_NET_OFFSET + KOSM_BUS_BAR4_NET_SIZE == KOSM_BUS_BAR4_AUDIO_OFFSET);
    assert!(KOSM_BUS_BAR4_AUDIO_OFFSET + KOSM_BUS_BAR4_AUDIO_SIZE == KOSM_BUS_BAR4_ADMIN_OFFSET);
    assert!(KOSM_BUS_BAR4_ADMIN_OFFSET + KOSM_BUS_BAR4_ADMIN_SIZE == KOSM_BUS_BAR4_USED_SIZE);
    assert!(KOSM_BUS_BAR4_USED_SIZE <= KOSM_BUS_BAR4_DEFAULT_SIZE);
    assert!(KOSM_BUS_BAR4_FS_SIZE >= KOSM_BUS_GHFS_SHM_MIN_SIZE);
    assert!(validate_bar4_layout(&DEFAULT_BAR4_SLICES, KOSM_BUS_BAR4_DEFAULT_SIZE).is_ok());

    // MSI-X 0..31 partition invariants
    assert!(KOSM_BUS_MSIX_ADMIN + 1 == KOSM_BUS_MSIX_GPU_BASE);
    assert!(KOSM_BUS_MSIX_GPU_BASE + KOSM_BUS_MSIX_GPU_COUNT == KOSM_BUS_MSIX_INPUT_BASE);
    assert!(KOSM_BUS_MSIX_INPUT_BASE + KOSM_BUS_MSIX_INPUT_COUNT == KOSM_BUS_MSIX_FS_BASE);
    assert!(
        KOSM_BUS_MSIX_FS_FSEVENTS >= KOSM_BUS_MSIX_FS_BASE
            && KOSM_BUS_MSIX_FS_FSEVENTS < KOSM_BUS_MSIX_FS_BASE + KOSM_BUS_MSIX_FS_COUNT
    );
    assert!(KOSM_BUS_MSIX_FS_BASE + KOSM_BUS_MSIX_FS_COUNT == KOSM_BUS_MSIX_STREAM_BASE);
    assert!(KOSM_BUS_MSIX_STREAM_BASE + KOSM_BUS_MSIX_STREAM_COUNT == KOSM_BUS_MSIX_NET_BASE);
    assert!(KOSM_BUS_MSIX_NET_RX_BASE == KOSM_BUS_MSIX_NET_BASE);
    assert!(KOSM_BUS_MSIX_NET_RX_BASE + KOSM_BUS_MSIX_NET_RX_COUNT == KOSM_BUS_MSIX_NET_TX_BASE);
    assert!(KOSM_BUS_MSIX_NET_RX_COUNT + KOSM_BUS_MSIX_NET_TX_COUNT == KOSM_BUS_MSIX_NET_COUNT);
    assert!(KOSM_BUS_MSIX_NET_BASE + KOSM_BUS_MSIX_NET_COUNT == KOSM_BUS_MSIX_AUDIO_BASE);
    assert!(KOSM_BUS_MSIX_AUDIO_BASE + KOSM_BUS_MSIX_AUDIO_COUNT == KOSM_BUS_MSIX_MEMCTRL);
    assert!(KOSM_BUS_MSIX_MEMCTRL + 1 == KOSM_BUS_MSIX_RESERVE_BASE);
    assert!(KOSM_BUS_MSIX_RESERVE_BASE + KOSM_BUS_MSIX_RESERVE_COUNT == KOSM_BUS_MSIX_VECTORS_DEFAULT as u16);
};
