// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Safe bounds checking, ring geometry and BAR 4 slice validation, Dekker wake
//! signaling, and 3-state self-negotiating IRQ coalescing atomic helpers.

use core::fmt;
use core::mem::size_of;
use core::ops::Range;
use core::sync::atomic::{AtomicU32, Ordering, fence};

use crate::constants::*;
use crate::stream::KOSM_STREAM_RING_ENTRY_SIZE;
use crate::types::{KosmDesc, KosmRingHdr};

// ---------------------------------------------------------------------------
// Safe Bounds, Ring Geometry, and BAR 4 Layout Validation
// ---------------------------------------------------------------------------

/// Validates a `(offset, len)` byte range inside a slice of `slice_size` bytes
/// without integer overflow, returning `Some(start..end)` iff `start <= end <= slice_size`.
#[must_use]
pub fn validate_slice_range(offset: u32, len: u32, slice_size: usize) -> Option<Range<usize>> {
    let start = usize::try_from(offset).ok()?;
    let length = usize::try_from(len).ok()?;
    let end = start.checked_add(length)?;
    if end <= slice_size { Some(start..end) } else { None }
}

/// Snapshot of Line 0 of `KosmRingHdr` for TOCTOU-free validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingGeometry {
    pub magic: u32,
    pub version: u32,
    pub service_id: u32,
    pub queue_id: u32,
    pub capacity: u32,
    pub entry_size: u32,
    pub desc_offset: u32,
    pub data_offset: u32,
    pub data_size: u32,
    pub flags: u32,
    pub msix_vector: u32,
    pub doorbell_offset: u32,
    pub region_size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingGeometryError {
    BadMagic,
    UnsupportedVersion,
    ServiceIdOutOfRange,
    QueueIdOutOfRange,
    InvalidCapacity,
    InvalidEntrySize,
    InvalidDescOffset,
    DescArrayOverflow,
    DescArrayOutOfBounds,
    InvalidDataOffset,
    DataArenaOverflow,
    DataArenaOutOfBounds,
    DescDataOverlap,
    RegionTooSmall,
    MsixVectorOutOfRange,
}

impl fmt::Display for RingGeometryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::BadMagic => "ring header magic mismatch",
            Self::UnsupportedVersion => "unsupported ring header version",
            Self::ServiceIdOutOfRange => "service_id out of range",
            Self::QueueIdOutOfRange => "queue_id out of range",
            Self::InvalidCapacity => "capacity must be power-of-two within [2, 65536]",
            Self::InvalidEntrySize => "entry_size must be 8-byte aligned within [8, 16384]",
            Self::InvalidDescOffset => "desc_offset must be >= 512 and 8-byte aligned",
            Self::DescArrayOverflow => "descriptor array size overflow",
            Self::DescArrayOutOfBounds => "descriptor array exceeds region_size",
            Self::InvalidDataOffset => "data_offset overlaps ring header",
            Self::DataArenaOverflow => "data arena end overflow",
            Self::DataArenaOutOfBounds => "data arena exceeds region_size",
            Self::DescDataOverlap => "descriptor array and data arena overlap",
            Self::RegionTooSmall => "region_size smaller than ring header",
            Self::MsixVectorOutOfRange => "msix_vector out of range",
        };
        f.write_str(msg)
    }
}

impl core::error::Error for RingGeometryError {}

impl RingGeometry {
    /// Validates ring geometry invariants against integer overflows,
    /// out-of-bounds offsets, and header/descriptor/data overlaps.
    pub const fn validate(&self) -> Result<(), RingGeometryError> {
        let hdr_size = size_of::<KosmRingHdr>() as u64;
        if self.magic != KOSM_BUS_RING_MAGIC {
            return Err(RingGeometryError::BadMagic);
        }
        if self.version != KOSM_BUS_RING_VERSION {
            return Err(RingGeometryError::UnsupportedVersion);
        }
        if self.service_id >= KOSM_BUS_MAX_SERVICES {
            return Err(RingGeometryError::ServiceIdOutOfRange);
        }
        if self.queue_id >= KOSM_BUS_MAX_QUEUES_PER_SVC {
            return Err(RingGeometryError::QueueIdOutOfRange);
        }
        if self.capacity < KOSM_BUS_RING_MIN_CAPACITY
            || self.capacity > KOSM_BUS_RING_MAX_CAPACITY
            || !self.capacity.is_power_of_two()
        {
            return Err(RingGeometryError::InvalidCapacity);
        }
        if self.entry_size < 8 || self.entry_size > KOSM_BUS_PAGE_SIZE || !self.entry_size.is_multiple_of(8) {
            return Err(RingGeometryError::InvalidEntrySize);
        }
        if self.region_size < hdr_size {
            return Err(RingGeometryError::RegionTooSmall);
        }
        if (self.desc_offset as u64) < hdr_size || !self.desc_offset.is_multiple_of(8) {
            return Err(RingGeometryError::InvalidDescOffset);
        }

        let Some(desc_bytes) = (self.capacity as u64).checked_mul(self.entry_size as u64) else {
            return Err(RingGeometryError::DescArrayOverflow);
        };
        let Some(desc_end) = (self.desc_offset as u64).checked_add(desc_bytes) else {
            return Err(RingGeometryError::DescArrayOverflow);
        };
        if desc_end > self.region_size {
            return Err(RingGeometryError::DescArrayOutOfBounds);
        }

        if self.data_size > 0 {
            if (self.data_offset as u64) < hdr_size {
                return Err(RingGeometryError::InvalidDataOffset);
            }
            let Some(data_end) = (self.data_offset as u64).checked_add(self.data_size as u64) else {
                return Err(RingGeometryError::DataArenaOverflow);
            };
            if data_end > self.region_size {
                return Err(RingGeometryError::DataArenaOutOfBounds);
            }
            let desc_start = self.desc_offset as u64;
            let data_start = self.data_offset as u64;
            if data_start < desc_end && desc_start < data_end {
                return Err(RingGeometryError::DescDataOverlap);
            }
        }

        if self.msix_vector != KOSM_BUS_MSIX_NONE && self.msix_vector >= KOSM_BUS_MSIX_VECTORS_MAX {
            return Err(RingGeometryError::MsixVectorOutOfRange);
        }

        Ok(())
    }

    /// Validates geometry and verifies that `region_size <= slice_size`.
    pub const fn validate_in_slice(&self, slice_size: u64) -> Result<(), RingGeometryError> {
        if let Err(err) = self.validate() {
            return Err(err);
        }
        if self.region_size > slice_size {
            return Err(RingGeometryError::DescArrayOutOfBounds);
        }
        Ok(())
    }

    /// Validates geometry and requires standard 32-byte `KosmDesc` entries.
    pub const fn validate_standard_desc(&self) -> Result<(), RingGeometryError> {
        if let Err(err) = self.validate() {
            return Err(err);
        }
        if self.entry_size != size_of::<KosmDesc>() as u32 {
            return Err(RingGeometryError::InvalidEntrySize);
        }
        Ok(())
    }

    /// Validates byte-stream SPSC ring geometry (`entry_size == 1`,
    /// `capacity == data_size`, power-of-two `data_size`, 16 KiB-aligned
    /// `data_offset >= 512`, `data_offset + data_size <= region_size`).
    pub const fn validate_byte_stream(&self) -> Result<(), RingGeometryError> {
        let hdr_size = size_of::<KosmRingHdr>() as u64;
        if self.magic != KOSM_BUS_RING_MAGIC {
            return Err(RingGeometryError::BadMagic);
        }
        if self.version != KOSM_BUS_RING_VERSION {
            return Err(RingGeometryError::UnsupportedVersion);
        }
        if self.service_id >= KOSM_BUS_MAX_SERVICES {
            return Err(RingGeometryError::ServiceIdOutOfRange);
        }
        if self.queue_id >= KOSM_BUS_MAX_QUEUES_PER_SVC {
            return Err(RingGeometryError::QueueIdOutOfRange);
        }
        if self.entry_size != KOSM_STREAM_RING_ENTRY_SIZE {
            return Err(RingGeometryError::InvalidEntrySize);
        }
        if self.data_size == 0 || !self.data_size.is_power_of_two() || self.capacity != self.data_size {
            return Err(RingGeometryError::InvalidCapacity);
        }
        if self.region_size < hdr_size {
            return Err(RingGeometryError::RegionTooSmall);
        }
        if (self.data_offset as u64) < hdr_size || !self.data_offset.is_multiple_of(KOSM_BUS_PAGE_SIZE) {
            return Err(RingGeometryError::InvalidDataOffset);
        }
        if self.desc_offset != 0 && self.desc_offset != self.data_offset {
            return Err(RingGeometryError::InvalidDescOffset);
        }
        let Some(data_end) = (self.data_offset as u64).checked_add(self.data_size as u64) else {
            return Err(RingGeometryError::DataArenaOverflow);
        };
        if data_end > self.region_size {
            return Err(RingGeometryError::DataArenaOutOfBounds);
        }
        if self.msix_vector != KOSM_BUS_MSIX_NONE && self.msix_vector >= KOSM_BUS_MSIX_VECTORS_MAX {
            return Err(RingGeometryError::MsixVectorOutOfRange);
        }
        Ok(())
    }

    /// Validates byte-stream ring geometry and verifies `region_size <= slice_size`.
    pub const fn validate_byte_stream_in_slice(&self, slice_size: u64) -> Result<(), RingGeometryError> {
        if let Err(err) = self.validate_byte_stream() {
            return Err(err);
        }
        if self.region_size > slice_size {
            return Err(RingGeometryError::DataArenaOutOfBounds);
        }
        Ok(())
    }

    /// Returns the bitmask `capacity - 1` for indexing a power-of-two ring.
    #[must_use]
    pub const fn mask(&self) -> u64 {
        (self.capacity as u64).saturating_sub(1)
    }

    /// Returns the byte offset of descriptor `index` inside the ring region,
    /// wrapping modulo `capacity`.
    #[must_use]
    pub const fn desc_byte_offset(&self, index: u64) -> u64 {
        let slot = index & self.mask();
        self.desc_offset as u64 + slot * self.entry_size as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar4LayoutError {
    BarSizeNotAligned,
    EmptySlice { index: usize },
    SliceNotAligned { index: usize },
    SliceOverflow { index: usize },
    SliceOutOfBounds { index: usize },
    SliceOverlap { first: usize, second: usize },
    FsSliceTooSmall { size: u64, min: u64 },
}

impl fmt::Display for Bar4LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::BarSizeNotAligned => write!(f, "BAR 4 size must be non-zero and 16 KiB aligned"),
            Self::EmptySlice { index } => write!(f, "BAR 4 slice {index} has zero size"),
            Self::SliceNotAligned { index } => {
                write!(f, "BAR 4 slice {index} offset or size is not 16 KiB aligned")
            }
            Self::SliceOverflow { index } => write!(f, "BAR 4 slice {index} offset + size overflow"),
            Self::SliceOutOfBounds { index } => write!(f, "BAR 4 slice {index} exceeds BAR 4 size"),
            Self::SliceOverlap { first, second } => {
                write!(f, "BAR 4 slices {first} and {second} overlap")
            }
            Self::FsSliceTooSmall { size, min } => {
                write!(f, "BAR 4 FS slice ({size} B) is smaller than ghfs_shm ({min} B)")
            }
        }
    }
}

impl core::error::Error for Bar4LayoutError {}

/// Validates a BAR 4 slice table:
/// - `bar4_size` is non-zero and 16 KiB aligned;
/// - every slice is non-empty, 16 KiB aligned in both offset and size, and fits inside `bar4_size`;
/// - no two slices overlap;
/// - any `KOSM_BUS_SVC_FS` slice is at least `KOSM_BUS_GHFS_SHM_MIN_SIZE` bytes
///   so the full `struct ghfs_shm` (including the lazy 8 MiB jumbo buffer) fits without truncation.
pub const fn validate_bar4_layout(slices: &[Bar4Slice], bar4_size: u64) -> Result<(), Bar4LayoutError> {
    let page = KOSM_BUS_PAGE_SIZE as u64;
    if bar4_size == 0 || !bar4_size.is_multiple_of(page) {
        return Err(Bar4LayoutError::BarSizeNotAligned);
    }

    let mut i = 0;
    while i < slices.len() {
        let s = slices[i];
        if s.size == 0 {
            return Err(Bar4LayoutError::EmptySlice { index: i });
        }
        if !s.offset.is_multiple_of(page) || !s.size.is_multiple_of(page) {
            return Err(Bar4LayoutError::SliceNotAligned { index: i });
        }
        let Some(end_i) = s.offset.checked_add(s.size) else {
            return Err(Bar4LayoutError::SliceOverflow { index: i });
        };
        if end_i > bar4_size {
            return Err(Bar4LayoutError::SliceOutOfBounds { index: i });
        }
        if s.service_id == KOSM_BUS_SVC_FS && s.size < KOSM_BUS_GHFS_SHM_MIN_SIZE {
            return Err(Bar4LayoutError::FsSliceTooSmall { size: s.size, min: KOSM_BUS_GHFS_SHM_MIN_SIZE });
        }

        let mut j = i + 1;
        while j < slices.len() {
            let t = slices[j];
            let Some(end_j) = t.offset.checked_add(t.size) else {
                return Err(Bar4LayoutError::SliceOverflow { index: j });
            };
            if s.offset < end_j && t.offset < end_i {
                return Err(Bar4LayoutError::SliceOverlap { first: i, second: j });
            }
            j += 1;
        }
        i += 1;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Dekker Wake & 3-State IRQ Coalescing Atomic Helpers
// ---------------------------------------------------------------------------

/// Marks a waiter (producer or consumer) as about to sleep, issuing a full
/// memory fence so the subsequent re-check of `head`/`tail` cannot be reordered
/// before the sleep store (Dekker protocol).
#[inline]
pub fn dekker_mark_sleeping(sleeping: &AtomicU32) {
    sleeping.store(1, Ordering::Release);
    fence(Ordering::SeqCst);
}

/// Clears the sleeping flag once the waiter resumes or decides not to sleep.
#[inline]
pub fn dekker_clear_sleeping(sleeping: &AtomicU32) {
    sleeping.store(0, Ordering::Release);
}

/// Waker-side check after advancing `head`/`tail` with release ordering.
/// Issues a full memory fence and returns `true` iff the peer is marked
/// sleeping and requires a doorbell/wakeup signal.
#[inline]
#[must_use]
pub fn dekker_should_wake(sleeping: &AtomicU32) -> bool {
    fence(Ordering::SeqCst);
    sleeping.load(Ordering::Acquire) != 0
}

/// One-shot waker-side transition: atomically consumes `1 -> 0` after a full
/// fence so at most one concurrent waker issues a doorbell for a parked peer.
#[inline]
#[must_use]
pub fn dekker_try_wake(sleeping: &AtomicU32) -> bool {
    fence(Ordering::SeqCst);
    sleeping.compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

/// Receiver-side IRQ arm: stores `KOSM_IRQ_ARMED` followed by a full fence.
/// The receiver MUST re-check the ring's `head`/`tail` after calling this
/// before parking or returning from its drain handler.
#[inline]
pub fn irq_arm(irq_state: &AtomicU32) {
    irq_state.store(KOSM_IRQ_ARMED, Ordering::Release);
    fence(Ordering::SeqCst);
}

/// Switches a ring's IRQ state to `KOSM_IRQ_ALWAYS` (uncoalesced notifications).
#[inline]
pub fn irq_set_always(irq_state: &AtomicU32) {
    irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
    fence(Ordering::SeqCst);
}

/// Marks a ring's IRQ state as `KOSM_IRQ_FIRED` to suppress further interrupts
/// while the receiver is actively draining in a polling loop.
#[inline]
pub fn irq_suppress(irq_state: &AtomicU32) {
    irq_state.store(KOSM_IRQ_FIRED, Ordering::Release);
}

/// Notifier-side 3-state IRQ coalescing transition, called after publishing
/// work (`head`/`tail` release store).
///
/// - `KOSM_IRQ_ALWAYS` (0): returns `true` (always raise MSI-X).
/// - `KOSM_IRQ_ARMED` (1): atomically transitions `ARMED -> FIRED`; returns
///   `true` only for the caller that wins the CAS (coalesces concurrent/subsequent raises).
/// - `KOSM_IRQ_FIRED` (2) or any unrecognized value: returns `false`.
#[inline]
#[must_use]
pub fn irq_try_fire(irq_state: &AtomicU32) -> bool {
    fence(Ordering::SeqCst);
    match irq_state.load(Ordering::Acquire) {
        KOSM_IRQ_ALWAYS => true,
        KOSM_IRQ_ARMED => match irq_state.compare_exchange(
            KOSM_IRQ_ARMED,
            KOSM_IRQ_FIRED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) | Err(KOSM_IRQ_ALWAYS) => true,
            Err(_) => false,
        },
        _ => false,
    }
}
