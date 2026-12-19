// SPDX-License-Identifier: GPL-2.0-or-later
//! High-performance Multi-Queue NVMe 1.4 PCIe Controller (`1b36:0010`, class `01:08:02`)
//! backed by [`crate::virtio::blk::BlockBackend`].
//!
//! Designed for native boot and high-IOPS storage on EDK2 `NvmExpressDxe`, Linux `nvme`,
//! and Windows 11 ARM64 `stornvme.sys`, with:
//! - Standard PCIe Type 0 header, Power Management (`0x40`), PCIe v2 Endpoint (`0x50`),
//!   and 16-vector MSI-X (`0x90`) capabilities;
//! - Legacy INTx level-triggered fallback with `INTMS`/`INTMC` and `PCI_COMMAND_INTX_DISABLE`
//!   gating, plus lock-free MSI-X delivery;
//! - Full PRP1 / PRP2 / chained PRP list walker with contiguous run coalescing for zero-copy
//!   `preadv`/`pwritev` directly against [`GuestMemory`];
//! - Dedicated per-I/O-SQ worker threads parked on `Mutex`/`Condvar` (zero idle wakeups/s).

use std::io;
use std::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence,
};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};

use crate::layout::INTID_PCIE_INTA;
use crate::mem::GuestMemory;
use crate::pci::bus::{BarDef, BarKind, PCI_COMMAND_INTX_DISABLE, PciBdf, PciDevice};
use crate::pci::msix::{MSIX_CAP_SIZE, MsixState};
use crate::traits::IrqSink;
use crate::virtio::blk::BlockBackend;

// ---------------------------------------------------------------------------
// PCI Identity, BAR Layout, and Capability Offsets
// ---------------------------------------------------------------------------

const PCI_VENDOR_REDHAT: u16 = 0x1b36;
const PCI_DEVICE_NVME: u16 = 0x0010;
const PCI_REVISION_NVME: u8 = 0x02;
const PCI_SUBSYS_VENDOR_VIRTIO: u16 = 0x1af4;
const PCI_SUBSYS_DEVICE_QEMU: u16 = 0x1100;

const PCI_CLASS_MASS_STORAGE: u8 = 0x01;
const PCI_SUBCLASS_NVM: u8 = 0x08;
const PCI_PROGIF_NVME: u8 = 0x02;

const PCI_STATUS_INTERRUPT: u16 = 1 << 3;
const PCI_STATUS_CAP_LIST: u16 = 1 << 4;

const PCI_CAP_ID_PM: u8 = 0x01;
const PCI_CAP_ID_EXP: u8 = 0x10;

const CAP_PM_OFF: u16 = 0x40;
const CAP_PCIE_OFF: u16 = 0x50;
const CAP_MSIX_OFF: u16 = 0x90;

const BAR0_SIZE: u64 = 16 * 1024;
const BAR2_SIZE: u64 = 16 * 1024;
const BAR2_MSIX_TABLE_OFF: u32 = 0x0000;
const BAR2_MSIX_PBA_OFF: u32 = 0x2000;
const MSIX_VECTORS: u16 = 16;

// PCI PM constants.
const PCI_PM_CAP_VER_1_2: u16 = 0x0003;
const PCI_PM_CTRL_NO_SOFT_RESET: u16 = 1 << 3;
const PCI_PM_CTRL_STATE_MASK: u16 = 0x0003;

// PCIe v2 Endpoint capability constants.
// Root Complex Integrated Endpoint (type 0x9) on bus 0, PCIe cap v2 (`0x0092`):
// Windows `pci.sys` rejects a regular PCIe Endpoint (type 0x0) directly on the
// Root Complex with Code 10 before starting `stornvme.sys` (matching QEMU `pcie.c`).
const PCI_EXP_FLAGS_V2_RC_END: u16 = (0x9 << 4) | 0x2;
const PCI_EXP_DEVCAP_MPS_256: u32 = 0x0001;
const PCI_EXP_DEVCAP_RBER: u32 = 1 << 15;
const PCI_EXP_DEVCAP_FLR: u32 = 1 << 28;
const PCI_EXP_DEVCTL_DEFAULT: u16 = 0x2810; // Relaxed Ordering + MRRS 512B + No Snoop
const PCI_EXP_DEVCTL_BCR_FLR: u16 = 1 << 15;
const PCI_EXP_LNKCAP_GEN3_X4: u32 = (4 << 4) | 3; // x4 width, 8.0 GT/s, no ASPM
const PCI_EXP_LNKSTA_GEN3_X4: u16 = (4 << 4) | 3;
const PCI_EXP_DEVCAP2_CTD: u32 = 1 << 4; // Completion Timeout Disable Supported
const PCI_EXP_LNKCAP2_GEN3: u32 = 0x0000_000e; // 2.5, 5.0, 8.0 GT/s
const PCI_EXP_LNKCTL2_DEFAULT: u16 = 0x0003; // Target link speed 8.0 GT/s

// ---------------------------------------------------------------------------
// NVMe 1.4 Controller Registers, Constants, Opcodes, and Status Codes
// ---------------------------------------------------------------------------

const NVME_SPEC_VER_1_4: u32 = 0x0001_0400;
const NVME_MQES: u16 = 255; // 256 entries max per I/O queue (0-based)
const NVME_MPSMIN: u32 = 0; // 4 KiB
const NVME_MPSMAX: u32 = 4; // 64 KiB
const NVME_MDTS: u8 = 7; // 2^7 * 4 KiB = 512 KiB max recommended transfer
const NVME_SECTOR_SIZE: u64 = 512;
const NVME_MAX_IO_QUEUES_HARD: u16 = 8;
const NVME_MAX_QUEUES_SLOTS: usize = (NVME_MAX_IO_QUEUES_HARD as usize) + 1;
const NVME_MAX_AERS: usize = 4; // AERL = 3 (0-based)
const NVME_MAX_TRANSFER_BYTES: usize = 4 * 1024 * 1024; // 4 MiB safety cap for PRP walker
const NVME_NSID_PRIMARY: u32 = 1;
const NVME_NSID_BROADCAST: u32 = 0xffff_ffff;
const NVME_TEMP_DEFAULT_K: u16 = 300; // 27 C
const NVME_TEMP_WARN_K: u16 = 343; // 70 C
const NVME_TEMP_CRIT_K: u16 = 353; // 80 C

// CAP register value:
// MQES=255, CQR=1, AMS=0, TO=20 (10s), DSTRD=0, NSSRS=0, CSS=1<<0 (NVM), MPSMIN=0, MPSMAX=4.
const NVME_CAP_VALUE: u64 = (NVME_MQES as u64)
    | (1u64 << 16) // CQR
    | (20u64 << 24) // TO = 20 * 500ms = 10s
    | (1u64 << 37) // CSS = NVM command set
    | ((NVME_MPSMIN as u64) << 48)
    | ((NVME_MPSMAX as u64) << 52);

// Register offsets inside BAR 0 (0x0000..0x0FFF).
const REG_CAP: u64 = 0x00;
const REG_VS: u64 = 0x08;
const REG_INTMS: u64 = 0x0c;
const REG_INTMC: u64 = 0x10;
const REG_CC: u64 = 0x14;
const REG_CSTS: u64 = 0x1c;
const REG_AQA: u64 = 0x24;
const REG_ASQ: u64 = 0x28;
const REG_ASQ_HI: u64 = 0x2c;
const REG_ACQ: u64 = 0x30;
const REG_ACQ_HI: u64 = 0x34;
const REG_DOORBELL_BASE: u64 = 0x1000;

// CC bitfields.
const CC_EN: u32 = 1 << 0;
const CC_CSS_SHIFT: u32 = 4;
const CC_CSS_MASK: u32 = 0x7;
const CC_MPS_SHIFT: u32 = 7;
const CC_MPS_MASK: u32 = 0xf;
const CC_SHN_SHIFT: u32 = 14;
const CC_SHN_MASK: u32 = 0x3;
const CC_IOSQES_SHIFT: u32 = 16;
const CC_IOSQES_MASK: u32 = 0xf;
const CC_IOCQES_SHIFT: u32 = 20;
const CC_IOCQES_MASK: u32 = 0xf;

// CSTS bitfields.
const CSTS_RDY: u32 = 1 << 0;
const CSTS_CFS: u32 = 1 << 1;
const CSTS_SHST_MASK: u32 = 0x3 << 2;
const CSTS_SHST_COMPLETE: u32 = 0x2 << 2;

// Admin Command Opcodes.
const ADM_DELETE_IO_SQ: u8 = 0x00;
const ADM_CREATE_IO_SQ: u8 = 0x01;
const ADM_GET_LOG_PAGE: u8 = 0x02;
const ADM_DELETE_IO_CQ: u8 = 0x04;
const ADM_CREATE_IO_CQ: u8 = 0x05;
const ADM_IDENTIFY: u8 = 0x06;
const ADM_ABORT: u8 = 0x08;
const ADM_SET_FEATURES: u8 = 0x09;
const ADM_GET_FEATURES: u8 = 0x0a;
const ADM_ASYNC_EVENT_REQ: u8 = 0x0c;

// NVM I/O Command Opcodes.
const IO_FLUSH: u8 = 0x00;
const IO_WRITE: u8 = 0x01;
const IO_READ: u8 = 0x02;
const IO_WRITE_ZEROES: u8 = 0x08;
const IO_DATASET_MANAGEMENT: u8 = 0x09;

// Identify CNS codes.
const CNS_IDENTIFY_NS: u8 = 0x00;
const CNS_IDENTIFY_CTRL: u8 = 0x01;
const CNS_ACTIVE_NS_LIST: u8 = 0x02;
const CNS_NS_DESCR_LIST: u8 = 0x03;

// Feature IDs.
const FID_ARBITRATION: u8 = 0x01;
const FID_POWER_MANAGEMENT: u8 = 0x02;
const FID_TEMPERATURE_THRESHOLD: u8 = 0x04;
const FID_ERROR_RECOVERY: u8 = 0x05;
const FID_VOLATILE_WRITE_CACHE: u8 = 0x06;
const FID_NUMBER_OF_QUEUES: u8 = 0x07;
const FID_INTERRUPT_COALESCING: u8 = 0x08;
const FID_INTERRUPT_VECTOR_CONF: u8 = 0x09;
const FID_WRITE_ATOMICITY: u8 = 0x0a;
const FID_ASYNC_EVENT_CONF: u8 = 0x0b;
const FID_SW_PROGRESS_MARKER: u8 = 0x80;

// Log Page Identifiers.
const LID_ERROR_INFO: u8 = 0x01;
const LID_SMART_HEALTH: u8 = 0x02;
const LID_FW_SLOT_INFO: u8 = 0x03;
const LID_CHANGED_NS_LIST: u8 = 0x04;
const LID_CMD_EFFECTS: u8 = 0x05;

// NVMe Status Codes (unshifted; shifted << 1 when placed in CQE DW3[31:16]).
const NVME_SUCCESS: u16 = 0x0000;
const NVME_INVALID_OPCODE: u16 = 0x0001;
const NVME_INVALID_FIELD: u16 = 0x0002;
const NVME_DATA_TRAS_ERROR: u16 = 0x0004;
const NVME_CMD_ABORT_REQ: u16 = 0x0007;
const NVME_INVALID_NSID: u16 = 0x000b;
const NVME_CMD_SEQ_ERROR: u16 = 0x000c;
const NVME_INVALID_PRP_OFFSET: u16 = 0x0013;
const NVME_LBA_RANGE: u16 = 0x0080;
const NVME_INVALID_CQID: u16 = 0x0100;
const NVME_INVALID_QID: u16 = 0x0101;
const NVME_MAX_QSIZE_EXCEEDED: u16 = 0x0102;
const NVME_AER_LIMIT_EXCEEDED: u16 = 0x0105;
const NVME_INVALID_IRQ_VECTOR: u16 = 0x0108;
const NVME_INVALID_LOG_ID: u16 = 0x0109;
const NVME_INVALID_QUEUE_DEL: u16 = 0x010c;
const NVME_FID_NOT_SAVEABLE: u16 = 0x010d;
const NVME_WRITE_TO_RO: u16 = 0x0182;
const NVME_WRITE_FAULT: u16 = 0x0280;
const NVME_UNRECOVERED_READ: u16 = 0x0281;
const NVME_DNR: u16 = 0x4000;

// ---------------------------------------------------------------------------
// Public Configuration
// ---------------------------------------------------------------------------

/// Configuration for creating a Multi-Queue [`NvmePci`] controller.
#[derive(Clone, Debug)]
pub struct NvmePciConfig {
    pub bdf: PciBdf,
    pub serial: String,
    pub max_io_queues: u16, // clamped 1..=8 (default 4)
    pub intx_intid: u32,    // e.g. layout::INTID_PCIE_INTA (swizzled for BDF)
}

impl Default for NvmePciConfig {
    fn default() -> Self {
        let bdf = PciBdf::new(0, 1, 0);
        Self {
            bdf,
            serial: "GH-NVME-0".to_string(),
            max_io_queues: 4,
            intx_intid: INTID_PCIE_INTA + (u32::from(bdf.dev) % 4),
        }
    }
}

// ---------------------------------------------------------------------------
// Decoded NVMe Submission Queue Entry (64 bytes)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug)]
struct NvmeCmd {
    opcode: u8,
    cid: u16,
    nsid: u32,
    prp1: u64,
    prp2: u64,
    dw10: u32,
    dw11: u32,
    dw12: u32,
    dw13: u32,
}

fn read_nvme_cmd(mem: &GuestMemory, base_gpa: u64, idx: u16) -> Option<NvmeCmd> {
    let entry_gpa = base_gpa.checked_add(u64::from(idx) * 64)?;
    let mut raw = [0u8; 64];
    fence(Ordering::Acquire);
    mem.read_bytes(entry_gpa, &mut raw)?;
    let dw0 = u32::from_le_bytes(raw[0..4].try_into().unwrap());
    Some(NvmeCmd {
        opcode: (dw0 & 0xff) as u8,
        cid: (dw0 >> 16) as u16,
        nsid: u32::from_le_bytes(raw[4..8].try_into().unwrap()),
        prp1: u64::from_le_bytes(raw[24..32].try_into().unwrap()),
        prp2: u64::from_le_bytes(raw[32..40].try_into().unwrap()),
        dw10: u32::from_le_bytes(raw[40..44].try_into().unwrap()),
        dw11: u32::from_le_bytes(raw[44..48].try_into().unwrap()),
        dw12: u32::from_le_bytes(raw[48..52].try_into().unwrap()),
        dw13: u32::from_le_bytes(raw[52..56].try_into().unwrap()),
    })
}

// ---------------------------------------------------------------------------
// PRP1 / PRP2 / Chained PRP List Walker (Zero-Copy Coalesced Host Slices)
// ---------------------------------------------------------------------------

/// Push `[gpa, gpa + len)` onto `slices`, coalescing adjacent contiguous guest RAM runs.
fn push_coalesced_slice(
    mem: &GuestMemory,
    slices: &mut Vec<(*mut u8, usize)>,
    gpa: u64,
    len: usize,
) -> Result<(), u16> {
    if len == 0 {
        return Ok(());
    }
    let Some((ptr, resolved_len)) = mem.resolve_slices(gpa, len) else {
        return Err(NVME_DATA_TRAS_ERROR | NVME_DNR);
    };
    if let Some((last_ptr, last_len)) = slices.last_mut() {
        // SAFETY: `last_ptr` and `ptr` both lie within the single contiguous `GuestMemory` mmap,
        // and `last_ptr + last_len` was bounds-checked against `mem.size()`.
        let last_end = unsafe { (*last_ptr).add(*last_len) };
        if last_end == ptr {
            *last_len += resolved_len;
            return Ok(());
        }
    }
    slices.push((ptr, resolved_len));
    Ok(())
}

/// Reusable per-I/O-worker PRP scratch buffers eliminating per-command heap allocations.
struct IoScratch {
    slices: Vec<(*mut u8, usize)>,
    const_slices: Vec<(*const u8, usize)>,
    raw_list: Vec<u8>,
}

impl IoScratch {
    fn new() -> Self {
        Self {
            slices: Vec::with_capacity(64),
            const_slices: Vec::with_capacity(64),
            raw_list: Vec::with_capacity(4096),
        }
    }
}

/// Walk NVMe PRP1 / PRP2 / chained PRP lists for `total_len` bytes using controller `page_size`,
/// populating `slices` with validated, coalesced zero-copy host RAM slices while reusing `raw_list`.
fn walk_prp_into(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    total_len: usize,
    slices: &mut Vec<(*mut u8, usize)>,
    raw_list: &mut Vec<u8>,
) -> Result<(), u16> {
    slices.clear();
    if total_len == 0 {
        return Ok(());
    }
    if total_len > NVME_MAX_TRANSFER_BYTES {
        return Err(NVME_INVALID_FIELD | NVME_DNR);
    }

    let page_mask = page_size - 1;
    let first_off = prp1 & page_mask;
    let first_len = ((page_size - first_off) as usize).min(total_len);

    push_coalesced_slice(mem, slices, prp1, first_len)?;
    let mut remaining = total_len - first_len;
    if remaining == 0 {
        return Ok(());
    }

    if remaining <= page_size as usize {
        if (prp2 & page_mask) != 0 {
            return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
        }
        push_coalesced_slice(mem, slices, prp2, remaining)?;
        return Ok(());
    }

    // `prp2` points to a PRP list in guest RAM (may start at an 8-byte aligned offset in a page).
    if (prp2 & 0x7) != 0 {
        return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
    }

    let mut list_gpa = prp2;
    let max_chain_pages = (NVME_MAX_TRANSFER_BYTES as u64 / page_size) + 4;
    let mut chain_pages = 0u64;

    while remaining > 0 {
        chain_pages += 1;
        if chain_pages > max_chain_pages {
            return Err(NVME_DATA_TRAS_ERROR | NVME_DNR);
        }

        let off_in_page = list_gpa & page_mask;
        let avail_entries = ((page_size - off_in_page) / 8) as usize;
        if avail_entries == 0 {
            return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
        }

        let pages_needed = (remaining as u64).div_ceil(page_size) as usize;
        let to_read = avail_entries.min(pages_needed);
        let read_bytes = to_read * 8;
        raw_list.resize(read_bytes, 0);
        if mem.read_bytes(list_gpa, raw_list).is_none() {
            return Err(NVME_DATA_TRAS_ERROR | NVME_DNR);
        }

        let mut chained = false;
        for i in 0..to_read {
            let entry = u64::from_le_bytes(raw_list[i * 8..(i + 1) * 8].try_into().unwrap());
            // The final 8-byte slot of a PRP list page chains to the next PRP list page whenever
            // more than one page of data remains.
            if i == avail_entries - 1 && remaining > page_size as usize {
                if (entry & page_mask) != 0 {
                    return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
                }
                list_gpa = entry;
                chained = true;
                break;
            }
            if (entry & page_mask) != 0 {
                return Err(NVME_INVALID_PRP_OFFSET | NVME_DNR);
            }
            let chunk = remaining.min(page_size as usize);
            push_coalesced_slice(mem, slices, entry, chunk)?;
            remaining -= chunk;
            if remaining == 0 {
                break;
            }
        }

        if remaining > 0 && !chained {
            return Err(NVME_DATA_TRAS_ERROR | NVME_DNR);
        }
    }

    Ok(())
}

/// Walk NVMe PRP1 / PRP2 / chained PRP lists for `total_len` bytes using controller `page_size`,
/// returning validated, coalesced zero-copy host RAM slices.
fn walk_prp(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    total_len: usize,
) -> Result<Vec<(*mut u8, usize)>, u16> {
    let est_pages = (total_len / page_size as usize).saturating_add(2);
    let mut slices = Vec::with_capacity(est_pages.min(64));
    let mut raw_list = Vec::new();
    walk_prp_into(mem, page_size, prp1, prp2, total_len, &mut slices, &mut raw_list)?;
    Ok(slices)
}

fn prp_copy_to_guest(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    src: &[u8],
) -> Result<(), u16> {
    let slices = walk_prp(mem, page_size, prp1, prp2, src.len())?;
    let mut off = 0usize;
    for (dst, len) in slices {
        // SAFETY: `walk_prp` validated every `(dst, len)` slice against `GuestMemory`, and `src`
        // is non-overlapping host stack/heap memory of total length `sum(len)`.
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr().add(off), dst, len);
        }
        off += len;
    }
    Ok(())
}

fn prp_copy_from_guest(
    mem: &GuestMemory,
    page_size: u64,
    prp1: u64,
    prp2: u64,
    dst: &mut [u8],
) -> Result<(), u16> {
    let slices = walk_prp(mem, page_size, prp1, prp2, dst.len())?;
    let mut off = 0usize;
    for (src, len) in slices {
        // SAFETY: `walk_prp` validated every `(src, len)` slice against `GuestMemory`, and `dst`
        // is non-overlapping host memory of total length `sum(len)`.
        unsafe {
            core::ptr::copy_nonoverlapping(src.cast_const(), dst.as_mut_ptr().add(off), len);
        }
        off += len;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Interrupt Coordinator (Lock-Free MSI-X + Level-Triggered Legacy INTx)
// ---------------------------------------------------------------------------

struct IntxState {
    cq_pending_mask: u32,
    asserted: bool,
}

struct IrqCoordinator {
    msix: Arc<MsixState>,
    irq_sink: Arc<dyn IrqSink>,
    intx_intid: u32,
    intx_disabled: AtomicBool,
    intms: AtomicU32,
    pending_hint: AtomicU32,
    intx_lock: Mutex<IntxState>,
}

impl IrqCoordinator {
    fn new(msix: Arc<MsixState>, irq_sink: Arc<dyn IrqSink>, intx_intid: u32) -> Self {
        Self {
            msix,
            irq_sink,
            intx_intid,
            intx_disabled: AtomicBool::new(false),
            intms: AtomicU32::new(0),
            pending_hint: AtomicU32::new(0),
            intx_lock: Mutex::new(IntxState { cq_pending_mask: 0, asserted: false }),
        }
    }

    #[inline]
    fn intms(&self) -> u32 {
        self.intms.load(Ordering::Acquire)
    }

    fn set_intms(&self, bits: u32) {
        self.intms.fetch_or(bits, Ordering::AcqRel);
        self.reconcile_intx();
    }

    fn clear_intms(&self, bits: u32) {
        self.intms.fetch_and(!bits, Ordering::AcqRel);
        self.reconcile_intx();
    }

    fn set_intx_disabled(&self, disabled: bool) {
        self.intx_disabled.store(disabled, Ordering::Release);
        self.reconcile_intx();
    }

    #[inline]
    fn has_pending_intx(&self) -> bool {
        self.pending_hint.load(Ordering::Acquire) != 0
    }

    #[inline]
    fn is_pci_interrupt_status_set(&self) -> bool {
        !self.msix.is_enabled() && self.pending_hint.load(Ordering::Acquire) != 0
    }

    /// Set or clear the legacy INTx pending bit for `cqid` and reconcile the SPI line.
    ///
    /// Callers in legacy INTx mode hold `CompletionQueue::inner` so `cq_pending_mask` stays
    /// strictly synchronized with `cq.tail != cq.head` without races.
    #[inline]
    fn set_cq_intx_pending(&self, cqid: u16, pending: bool) {
        let bit = 1u32 << (cqid & 31);
        let mut st = self.intx_lock.lock().unwrap();
        if pending {
            st.cq_pending_mask |= bit;
        } else {
            st.cq_pending_mask &= !bit;
        }
        self.pending_hint.store(st.cq_pending_mask, Ordering::Release);
        self.reconcile_locked(&mut st);
    }

    /// Notify completion on CQ `cqid` (`ien` must be checked by caller).
    /// Returns `true` if delivered via lock-free MSI-X, `false` if legacy INTx applies.
    #[inline]
    fn try_raise_msix(&self, vector: u16) -> bool {
        if self.msix.is_enabled() {
            self.msix.raise(vector, self.irq_sink.as_ref());
            true
        } else {
            false
        }
    }

    /// Clear pending legacy INTx bit for `cqid` once `cq.tail == cq.head` (or on CQ deletion).
    #[inline]
    fn clear_cq_pending(&self, cqid: u16) {
        if !self.has_pending_intx() {
            return;
        }
        self.set_cq_intx_pending(cqid, false);
    }

    /// Re-evaluate legacy INTx line after MSI-X enable/disable, `INTMS`/`INTMC`, or `PCI_COMMAND`.
    fn reconcile_intx(&self) {
        let mut st = self.intx_lock.lock().unwrap();
        self.reconcile_locked(&mut st);
    }

    /// Clear all pending INTx state, reset `INTMS` to 0, and deassert the SPI line.
    fn reset_intx(&self) {
        self.intms.store(0, Ordering::Release);
        let mut st = self.intx_lock.lock().unwrap();
        st.cq_pending_mask = 0;
        self.pending_hint.store(0, Ordering::Release);
        if st.asserted {
            st.asserted = false;
            let _ = self.irq_sink.set_spi(self.intx_intid, false);
        }
    }

    fn reconcile_locked(&self, st: &mut IntxState) {
        let want = !self.msix.is_enabled()
            && !self.intx_disabled.load(Ordering::Acquire)
            && (self.intms.load(Ordering::Acquire) & 1) == 0
            && st.cq_pending_mask != 0;
        if want != st.asserted {
            st.asserted = want;
            let _ = self.irq_sink.set_spi(self.intx_intid, want);
        }
    }
}

// ---------------------------------------------------------------------------
// Completion Queue & Submission Queue Worker Primitives
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug)]
struct CqePayload {
    sq_head: u16,
    sq_id: u16,
    cid: u16,
    dw0: u32,
    status: u16,
}

struct AdminExecOutcome {
    primary: Option<(u32, u16)>,
    extra_cqe: Option<(u16, u32, u16)>,
    join_handle: Option<JoinHandle<()>>,
}

struct AbortOutcome {
    primary: (u32, u16),
    aborted_aer: Option<(u16, u32, u16)>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PostCqeOutcome {
    Closed,
    Posted { nearly_full: bool },
}

struct CqInner {
    tail: u16,
    phase: u16,
}

struct CompletionQueue {
    cqid: u16,
    base_gpa: u64,
    size: u16,
    vector: u16,
    ien: bool,
    attached_sqs: AtomicUsize,
    closing: AtomicBool,
    /// Guest-updated CQ head pointer; stored with `SeqCst` for lock-free I/O head doorbells.
    head: AtomicU16,
    /// Number of I/O SQ workers currently blocked on `cv_space` (Dekker pair with `head`).
    blocked_waiters: AtomicU32,
    inner: Mutex<CqInner>,
    cv_space: Condvar,
}

impl CompletionQueue {
    fn new(cqid: u16, base_gpa: u64, size: u16, vector: u16, ien: bool) -> Self {
        Self {
            cqid,
            base_gpa,
            size,
            vector,
            ien,
            attached_sqs: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
            head: AtomicU16::new(0),
            blocked_waiters: AtomicU32::new(0),
            inner: Mutex::new(CqInner { tail: 0, phase: 1 }),
            cv_space: Condvar::new(),
        }
    }

    fn is_full(&self) -> bool {
        let st = self.inner.lock().unwrap();
        (st.tail + 1) % self.size == self.head.load(Ordering::Acquire)
    }

    fn wake_waiters(&self) {
        let _g = self.inner.lock().unwrap();
        self.cv_space.notify_all();
    }

    fn mark_closing(&self) {
        self.closing.store(true, Ordering::Release);
        self.wake_waiters();
    }

    fn write_cqe_to_mem(&self, mem: &GuestMemory, tail: u16, phase: u16, cqe: CqePayload) -> bool {
        let Some(entry_gpa) = self.base_gpa.checked_add(u64::from(tail) * 16) else {
            return false;
        };
        let mut head_bytes = [0u8; 12];
        head_bytes[0..4].copy_from_slice(&cqe.dw0.to_le_bytes());
        head_bytes[4..8].copy_from_slice(&0u32.to_le_bytes());
        head_bytes[8..10].copy_from_slice(&cqe.sq_head.to_le_bytes());
        head_bytes[10..12].copy_from_slice(&cqe.sq_id.to_le_bytes());
        if mem.write_bytes(entry_gpa, &head_bytes).is_none() {
            return false;
        }
        // Publish DW0..DW2 before flipping the phase tag in DW3 so a polling guest vCPU
        // never observes a partial CQE on weakly-ordered ARM64.
        fence(Ordering::Release);
        let status_phase = (cqe.status << 1) | (phase & 1);
        let dw3 = (u32::from(status_phase) << 16) | u32::from(cqe.cid);
        if mem.write_u32_le(entry_gpa + 12, dw3).is_none() {
            return false;
        }
        fence(Ordering::SeqCst);
        true
    }

    /// Non-blocking CQE post (used by Admin CQ on the vCPU thread).
    /// Returns `false` if CQ is full or memory write fails.
    fn try_post_cqe(&self, mem: &GuestMemory, cqe: CqePayload, irq: &IrqCoordinator) -> bool {
        let mut raise_msix = false;
        {
            let mut st = self.inner.lock().unwrap();
            let head = self.head.load(Ordering::Acquire);
            if (st.tail + 1) % self.size == head {
                return false;
            }
            if !self.write_cqe_to_mem(mem, st.tail, st.phase, cqe) {
                return false;
            }
            st.tail += 1;
            if st.tail >= self.size {
                st.tail = 0;
                st.phase ^= 1;
            }
            if self.ien {
                if irq.msix.is_enabled() {
                    raise_msix = true;
                } else {
                    irq.set_cq_intx_pending(self.cqid, st.tail != self.head.load(Ordering::Acquire));
                }
            }
        }
        if raise_msix {
            let _ = irq.try_raise_msix(self.vector);
        }
        true
    }

    /// Post a CQE from an I/O SQ worker thread under a single `cq.inner` acquisition, blocking on
    /// `cv_space` if CQ is temporarily full (notifying the guest before waiting so it can reap
    /// pending CQEs). Returns whether the CQ is at least half full after posting.
    fn post_cqe_io_no_irq(
        &self,
        mem: &GuestMemory,
        cqe: CqePayload,
        irq: &IrqCoordinator,
        stop: &AtomicBool,
    ) -> PostCqeOutcome {
        let mut st = self.inner.lock().unwrap();
        let next_tail = if st.tail + 1 >= self.size { 0 } else { st.tail + 1 };
        loop {
            let head = self.head.load(Ordering::Acquire);
            if next_tail != head {
                break;
            }
            if self.closing.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
                return PostCqeOutcome::Closed;
            }
            // Dekker step 1: publish blocked waiter BEFORE re-checking `head` so a concurrent
            // lock-free `update_head_io` cannot skip waking us.
            self.blocked_waiters.fetch_add(1, Ordering::SeqCst);
            if next_tail != self.head.load(Ordering::SeqCst) {
                self.blocked_waiters.fetch_sub(1, Ordering::Release);
                break;
            }
            if self.ien && !irq.try_raise_msix(self.vector) {
                // Lock order: `cq.inner` -> `irq.intx_lock`.
                irq.set_cq_intx_pending(self.cqid, true);
            }
            st = self.cv_space.wait(st).unwrap();
            self.blocked_waiters.fetch_sub(1, Ordering::Release);
        }
        if !self.write_cqe_to_mem(mem, st.tail, st.phase, cqe) {
            return PostCqeOutcome::Closed;
        }
        st.tail = next_tail;
        if st.tail == 0 {
            st.phase ^= 1;
        }
        let head = self.head.load(Ordering::Acquire);
        let used = if st.tail >= head {
            st.tail - head
        } else {
            self.size - head + st.tail
        };
        let nearly_full = usize::from(used) * 2 >= usize::from(self.size);
        PostCqeOutcome::Posted { nearly_full }
    }

    #[inline]
    fn notify_irq(&self, irq: &IrqCoordinator) {
        if !self.ien {
            return;
        }
        if irq.try_raise_msix(self.vector) {
            return;
        }
        // Synchronize INTx assertion with `update_head` under `cq.inner` so a fast polling
        // guest that already caught up cannot leave INTx stuck high.
        let st = self.inner.lock().unwrap();
        irq.set_cq_intx_pending(self.cqid, st.tail != self.head.load(Ordering::Acquire));
    }

    /// Lock-free I/O CQ Head doorbell fast path (eliminates `cq.inner` mutex contention and
    /// priority inversion between high-priority vCPU threads and I/O SQ workers under MSI-X).
    #[inline]
    fn update_head_io(&self, new_head: u16, irq: &IrqCoordinator) {
        if new_head >= self.size {
            return;
        }
        // Dekker step 2: publish `head` with `SeqCst`, then observe `blocked_waiters` with `SeqCst`.
        self.head.store(new_head, Ordering::SeqCst);
        if self.blocked_waiters.load(Ordering::SeqCst) == 0
            && irq.msix.is_enabled()
            && !irq.has_pending_intx()
        {
            return;
        }
        let st = self.inner.lock().unwrap();
        if self.blocked_waiters.load(Ordering::Acquire) != 0 {
            self.cv_space.notify_all();
        }
        if st.tail == self.head.load(Ordering::Acquire) && irq.has_pending_intx() {
            irq.set_cq_intx_pending(self.cqid, false);
        }
    }

    /// Handle an Admin CQ Head doorbell write. Returns `true` if space opened up.
    fn update_head(&self, new_head: u16, irq: &IrqCoordinator) -> bool {
        if new_head >= self.size {
            return false;
        }
        let st = self.inner.lock().unwrap();
        let old_head = self.head.swap(new_head, Ordering::SeqCst);
        let was_full = (st.tail + 1) % self.size == old_head;
        if was_full || self.blocked_waiters.load(Ordering::Acquire) != 0 {
            self.cv_space.notify_all();
        }
        if st.tail == new_head && irq.has_pending_intx() {
            irq.set_cq_intx_pending(self.cqid, false);
        }
        was_full
    }
}

/// Quiescent per-I/O-SQ wakeup controller (zero idle wakeups/s).
struct SqWake {
    tail: AtomicU16,
    sleeping: AtomicBool,
    stop: AtomicBool,
    mu: Mutex<()>,
    cv: Condvar,
}

impl SqWake {
    fn new() -> Self {
        Self {
            tail: AtomicU16::new(0),
            sleeping: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            mu: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    #[inline]
    fn kick(&self, new_tail: u16) {
        self.tail.store(new_tail, Ordering::Release);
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

    #[inline]
    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn wait_for_work(&self, head: u16) -> Option<u16> {
        if self.stop.load(Ordering::Acquire) {
            return None;
        }
        let t = self.tail.load(Ordering::Acquire);
        if t != head {
            return Some(t);
        }
        let mut g = self.mu.lock().unwrap();
        loop {
            if self.stop.load(Ordering::Acquire) {
                return None;
            }
            self.sleeping.store(true, Ordering::Release);
            fence(Ordering::SeqCst);
            let t = self.tail.load(Ordering::Acquire);
            if t != head {
                self.sleeping.store(false, Ordering::Relaxed);
                return Some(t);
            }
            g = self.cv.wait(g).unwrap();
            self.sleeping.store(false, Ordering::Relaxed);
        }
    }
}

struct IoSqEntry {
    size: u16,
    cq: Arc<CompletionQueue>,
    wake: Arc<SqWake>,
    worker: Option<JoinHandle<()>>,
}

struct DoorbellSqSlot {
    size: u16,
    wake: Arc<SqWake>,
}

/// Immutable doorbell routing snapshot published on Admin queue create/delete/reset and read
/// lock-free on every I/O SQ/CQ doorbell MMIO write.
struct DoorbellSnapshot {
    cqs: [Option<Arc<CompletionQueue>>; NVME_MAX_QUEUES_SLOTS],
    io_sqs: [Option<DoorbellSqSlot>; NVME_MAX_QUEUES_SLOTS],
}

impl DoorbellSnapshot {
    fn empty() -> Self {
        Self {
            cqs: std::array::from_fn(|_| None),
            io_sqs: std::array::from_fn(|_| None),
        }
    }
}

struct DoorbellTable {
    cqs: [Option<Arc<CompletionQueue>>; NVME_MAX_QUEUES_SLOTS],
    io_sqs: [Option<IoSqEntry>; NVME_MAX_QUEUES_SLOTS],
    retired_snapshots: Vec<usize>,
}

impl DoorbellTable {
    fn new() -> Self {
        Self {
            cqs: std::array::from_fn(|_| None),
            io_sqs: std::array::from_fn(|_| None),
            retired_snapshots: Vec::new(),
        }
    }

    fn publish_snapshot(&mut self, slot: &AtomicPtr<DoorbellSnapshot>) {
        let cqs = std::array::from_fn(|i| self.cqs[i].as_ref().map(Arc::clone));
        let io_sqs = std::array::from_fn(|i| {
            self.io_sqs[i].as_ref().map(|sq| DoorbellSqSlot {
                size: sq.size,
                wake: Arc::clone(&sq.wake),
            })
        });
        let next = Box::into_raw(Box::new(DoorbellSnapshot { cqs, io_sqs }));
        let prev = slot.swap(next, Ordering::AcqRel);
        if !prev.is_null() {
            self.retired_snapshots.push(prev as usize);
        }
    }
}

// ---------------------------------------------------------------------------
// Controller Feature State, Admin SQ State, and PCIe Config Registers
// ---------------------------------------------------------------------------

struct NvmeFeatures {
    arbitration: u32,
    power_mgmt: u32,
    temp_thresh_hi: u16,
    temp_thresh_low: u16,
    err_recovery: u32,
    vwc: u32,
    int_coalescing: u32,
    int_vector_cd: [bool; MSIX_VECTORS as usize],
    write_atomicity: u32,
    async_event_cfg: u32,
    sw_progress_marker: u8,
}

impl Default for NvmeFeatures {
    fn default() -> Self {
        let mut int_vector_cd = [false; MSIX_VECTORS as usize];
        int_vector_cd[0] = true; // Admin vector defaults to no coalescing
        Self {
            arbitration: 0x0000_0007, // AB = no limit
            power_mgmt: 0,
            temp_thresh_hi: NVME_TEMP_WARN_K,
            temp_thresh_low: 0,
            err_recovery: 0,
            vwc: 1,
            int_coalescing: 0,
            int_vector_cd,
            write_atomicity: 0,
            async_event_cfg: 0,
            sw_progress_marker: 0,
        }
    }
}

struct AdminSqState {
    base_gpa: u64,
    size: u16,
    head: u16,
    tail: u16,
}

struct CtrlState {
    cc: u32,
    csts: u32,
    aqa: u32,
    asq: u64,
    acq: u64,
    page_size: u64,
    admin_sq: Option<AdminSqState>,
    qs_created: bool,
    outstanding_aers: Vec<u16>,
    features: NvmeFeatures,
}

impl CtrlState {
    fn new() -> Self {
        Self {
            cc: 0,
            csts: 0,
            aqa: 0,
            asq: 0,
            acq: 0,
            page_size: 4096,
            admin_sq: None,
            qs_created: false,
            outstanding_aers: Vec::new(),
            features: NvmeFeatures::default(),
        }
    }
}

struct PciConfigRegs {
    interrupt_line: u8,
    pm_csr: u16,
    pcie_devctl: u16,
    pcie_devsta: u16,
    pcie_lnkctl: u16,
    pcie_devctl2: u16,
    pcie_lnkctl2: u16,
}

impl Default for PciConfigRegs {
    fn default() -> Self {
        Self {
            interrupt_line: 0,
            pm_csr: PCI_PM_CTRL_NO_SOFT_RESET,
            pcie_devctl: PCI_EXP_DEVCTL_DEFAULT,
            pcie_devsta: 0,
            pcie_lnkctl: 0,
            pcie_devctl2: 0,
            pcie_lnkctl2: PCI_EXP_LNKCTL2_DEFAULT,
        }
    }
}

// ---------------------------------------------------------------------------
// NVMe PCIe Device Implementation
// ---------------------------------------------------------------------------

/// Multi-Queue NVMe 1.4 PCIe Controller (`1b36:0010`, class `01:08:02`).
pub struct NvmePci {
    bdf: PciBdf,
    serial: String,
    max_io_queues: u16,
    bars: [BarDef; 2],
    backend: Arc<dyn BlockBackend>,
    mem: Arc<GuestMemory>,
    msix: Arc<MsixState>,
    irq: Arc<IrqCoordinator>,
    rd_bytes: Arc<AtomicU64>,
    wr_bytes: Arc<AtomicU64>,
    /// Serializes Admin queue execution, `CC` enable/reset/shutdown, and device reset.
    admin_lock: Mutex<()>,
    ctrl: Mutex<CtrlState>,
    doorbells: RwLock<DoorbellTable>,
    /// Lock-free immutable snapshot of active I/O queues read on BAR 0 doorbell writes.
    doorbell_snap: AtomicPtr<DoorbellSnapshot>,
    pci_cfg: Mutex<PciConfigRegs>,
}

impl NvmePci {
    /// Construct a new Multi-Queue NVMe 1.4 PCIe controller backed by `backend`.
    pub fn new(
        cfg: NvmePciConfig,
        backend: Arc<dyn BlockBackend>,
        mem: Arc<GuestMemory>,
        irq_sink: Arc<dyn IrqSink>,
    ) -> Self {
        let max_io_queues = cfg.max_io_queues.clamp(1, NVME_MAX_IO_QUEUES_HARD);
        let msix = Arc::new(MsixState::new(
            MSIX_VECTORS,
            2,
            BAR2_MSIX_TABLE_OFF,
            2,
            BAR2_MSIX_PBA_OFF,
        ));
        let irq = Arc::new(IrqCoordinator::new(Arc::clone(&msix), irq_sink, cfg.intx_intid));
        let bars = [
            BarDef { index: 0, size: BAR0_SIZE, kind: BarKind::Mem64 { prefetchable: false } },
            BarDef { index: 2, size: BAR2_SIZE, kind: BarKind::Mem64 { prefetchable: false } },
        ];

        Self {
            bdf: cfg.bdf,
            serial: cfg.serial,
            max_io_queues,
            bars,
            backend,
            mem,
            msix,
            irq,
            rd_bytes: Arc::new(AtomicU64::new(0)),
            wr_bytes: Arc::new(AtomicU64::new(0)),
            admin_lock: Mutex::new(()),
            ctrl: Mutex::new(CtrlState::new()),
            doorbells: RwLock::new(DoorbellTable::new()),
            doorbell_snap: AtomicPtr::new(Box::into_raw(Box::new(DoorbellSnapshot::empty()))),
            pci_cfg: Mutex::new(PciConfigRegs::default()),
        }
    }

    /// Cumulative guest bytes read via NVMe I/O Read commands.
    pub fn rd_bytes(&self) -> u64 {
        self.rd_bytes.load(Ordering::Relaxed)
    }

    /// Cumulative guest bytes written via NVMe I/O Write commands.
    pub fn wr_bytes(&self) -> u64 {
        self.wr_bytes.load(Ordering::Relaxed)
    }

    /// Flush the underlying block backend synchronously.
    pub fn sync(&self) -> io::Result<()> {
        self.backend.flush()
    }

    /// Flush storage, stop and join all I/O worker threads, and deassert interrupts.
    pub fn shutdown(&self) {
        let _admin = self.admin_lock.lock().unwrap();
        let handles = self.teardown_queues_locked(false);
        join_workers(handles);
        let _ = self.backend.flush();
        self.irq.reset_intx();
    }

    /// Stop all I/O SQ workers and clear queue tables while `admin_lock` is held.
    /// Returns thread handles to join outside `ctrl` and `doorbells` locks.
    fn teardown_queues_locked(&self, clear_admin_regs: bool) -> Vec<JoinHandle<()>> {
        let mut handles = Vec::new();
        {
            let mut db = self.doorbells.write().unwrap();
            for slot in &mut db.cqs {
                if let Some(cq) = slot.as_ref() {
                    cq.mark_closing();
                }
            }
            for slot in &mut db.io_sqs {
                if let Some(mut sq) = slot.take() {
                    sq.wake.request_stop();
                    sq.cq.wake_waiters();
                    if let Some(h) = sq.worker.take() {
                        handles.push(h);
                    }
                }
            }
            for slot in &mut db.cqs {
                *slot = None;
            }
            db.publish_snapshot(&self.doorbell_snap);
        }
        {
            let mut st = self.ctrl.lock().unwrap();
            st.admin_sq = None;
            st.qs_created = false;
            st.outstanding_aers.clear();
            st.features = NvmeFeatures::default();
            st.csts = 0;
            if clear_admin_regs {
                st.cc = 0;
                st.aqa = 0;
                st.asq = 0;
                st.acq = 0;
                st.page_size = 4096;
            }
        }
        handles
    }

    fn controller_reset_locked(&self) {
        let handles = self.teardown_queues_locked(false);
        join_workers(handles);
        self.irq.reset_intx();
    }

    fn full_device_reset(&self) {
        let _admin = self.admin_lock.lock().unwrap();
        let handles = self.teardown_queues_locked(true);
        join_workers(handles);
        *self.pci_cfg.lock().unwrap() = PciConfigRegs::default();
        self.msix.reset();
        self.irq.reset_intx();
    }

    // -----------------------------------------------------------------------
    // PCI Configuration Space (Header + PM + PCIe Endpoint + MSI-X)
    // -----------------------------------------------------------------------

    fn build_config_page(&self) -> [u8; 256] {
        let mut cfg = [0u8; 256];
        let p = self.pci_cfg.lock().unwrap();

        // Standard Type 0 PCI Header (0x00..0x40).
        cfg[0x00..0x02].copy_from_slice(&PCI_VENDOR_REDHAT.to_le_bytes());
        cfg[0x02..0x04].copy_from_slice(&PCI_DEVICE_NVME.to_le_bytes());
        let mut status = PCI_STATUS_CAP_LIST;
        if self.irq.is_pci_interrupt_status_set() {
            status |= PCI_STATUS_INTERRUPT;
        }
        cfg[0x06..0x08].copy_from_slice(&status.to_le_bytes());
        cfg[0x08] = PCI_REVISION_NVME;
        cfg[0x09] = PCI_PROGIF_NVME;
        cfg[0x0a] = PCI_SUBCLASS_NVM;
        cfg[0x0b] = PCI_CLASS_MASS_STORAGE;
        cfg[0x0e] = 0x00;
        cfg[0x2c..0x2e].copy_from_slice(&PCI_SUBSYS_VENDOR_VIRTIO.to_le_bytes());
        cfg[0x2e..0x30].copy_from_slice(&PCI_SUBSYS_DEVICE_QEMU.to_le_bytes());
        cfg[0x34] = CAP_PM_OFF as u8;
        cfg[0x3c] = p.interrupt_line;
        cfg[0x3d] = 0x01; // INTA#

        // Power Management Capability at 0x40 (8 bytes).
        let pm = CAP_PM_OFF as usize;
        cfg[pm] = PCI_CAP_ID_PM;
        cfg[pm + 1] = CAP_PCIE_OFF as u8;
        cfg[pm + 2..pm + 4].copy_from_slice(&PCI_PM_CAP_VER_1_2.to_le_bytes());
        cfg[pm + 4..pm + 6].copy_from_slice(&p.pm_csr.to_le_bytes());

        // PCI Express v2 Endpoint Capability at 0x50 (60 bytes).
        let pe = CAP_PCIE_OFF as usize;
        cfg[pe] = PCI_CAP_ID_EXP;
        cfg[pe + 1] = CAP_MSIX_OFF as u8;
        cfg[pe + 2..pe + 4].copy_from_slice(&PCI_EXP_FLAGS_V2_RC_END.to_le_bytes());
        let devcap = PCI_EXP_DEVCAP_MPS_256 | PCI_EXP_DEVCAP_RBER | PCI_EXP_DEVCAP_FLR;
        cfg[pe + 4..pe + 8].copy_from_slice(&devcap.to_le_bytes());
        cfg[pe + 8..pe + 10].copy_from_slice(&p.pcie_devctl.to_le_bytes());
        cfg[pe + 10..pe + 12].copy_from_slice(&p.pcie_devsta.to_le_bytes());
        cfg[pe + 12..pe + 16].copy_from_slice(&PCI_EXP_LNKCAP_GEN3_X4.to_le_bytes());
        cfg[pe + 16..pe + 18].copy_from_slice(&p.pcie_lnkctl.to_le_bytes());
        cfg[pe + 18..pe + 20].copy_from_slice(&PCI_EXP_LNKSTA_GEN3_X4.to_le_bytes());
        cfg[pe + 0x24..pe + 0x28].copy_from_slice(&PCI_EXP_DEVCAP2_CTD.to_le_bytes());
        cfg[pe + 0x28..pe + 0x2a].copy_from_slice(&p.pcie_devctl2.to_le_bytes());
        cfg[pe + 0x2c..pe + 0x30].copy_from_slice(&PCI_EXP_LNKCAP2_GEN3.to_le_bytes());
        cfg[pe + 0x30..pe + 0x32].copy_from_slice(&p.pcie_lnkctl2.to_le_bytes());

        // MSI-X Capability at 0x90 (12 bytes, next = 0).
        let mx = CAP_MSIX_OFF as usize;
        for dw in 0..3u16 {
            let v = self.msix.cap_read(dw * 4, 4, 0) as u32;
            let pos = mx + usize::from(dw * 4);
            cfg[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
        }

        cfg
    }

    // -----------------------------------------------------------------------
    // BAR 0 Controller Registers & Doorbells
    // -----------------------------------------------------------------------

    fn read_bar0_regs(&self, offset: u64, size: usize) -> u64 {
        if offset >= 0x40 {
            return 0;
        }
        let mut raw = [0u8; 64];
        {
            let st = self.ctrl.lock().unwrap();
            let intms = self.irq.intms();
            raw[0x00..0x08].copy_from_slice(&NVME_CAP_VALUE.to_le_bytes());
            raw[0x08..0x0c].copy_from_slice(&NVME_SPEC_VER_1_4.to_le_bytes());
            raw[0x0c..0x10].copy_from_slice(&intms.to_le_bytes());
            raw[0x10..0x14].copy_from_slice(&intms.to_le_bytes());
            raw[0x14..0x18].copy_from_slice(&st.cc.to_le_bytes());
            raw[0x1c..0x20].copy_from_slice(&st.csts.to_le_bytes());
            raw[0x24..0x28].copy_from_slice(&st.aqa.to_le_bytes());
            raw[0x28..0x30].copy_from_slice(&st.asq.to_le_bytes());
            raw[0x30..0x38].copy_from_slice(&st.acq.to_le_bytes());
        }
        crate::pci::read_le_bytes(&raw, offset as usize, size)
    }

    fn write_bar0_regs(&self, offset: u64, size: usize, val: u64) {
        match offset {
            REG_INTMS => self.irq.set_intms(val as u32),
            REG_INTMC => self.irq.clear_intms(val as u32),
            REG_CC => self.write_cc(val as u32),
            REG_AQA => {
                let mut st = self.ctrl.lock().unwrap();
                st.aqa = (val as u32) & 0x0fff_0fff;
            }
            REG_ASQ => {
                let mut st = self.ctrl.lock().unwrap();
                if size == 8 {
                    st.asq = val & !0xfff;
                } else {
                    st.asq = (st.asq & 0xffff_ffff_0000_0000) | ((val & 0xffff_ffff) & !0xfff);
                }
            }
            REG_ASQ_HI => {
                let mut st = self.ctrl.lock().unwrap();
                st.asq = (st.asq & 0x0000_0000_ffff_ffff) | ((val & 0xffff_ffff) << 32);
            }
            REG_ACQ => {
                let mut st = self.ctrl.lock().unwrap();
                if size == 8 {
                    st.acq = val & !0xfff;
                } else {
                    st.acq = (st.acq & 0xffff_ffff_0000_0000) | ((val & 0xffff_ffff) & !0xfff);
                }
            }
            REG_ACQ_HI => {
                let mut st = self.ctrl.lock().unwrap();
                st.acq = (st.acq & 0x0000_0000_ffff_ffff) | ((val & 0xffff_ffff) << 32);
            }
            REG_CAP | REG_VS | REG_CSTS => {}
            _ => {}
        }
    }

    fn write_cc(&self, new_cc: u32) {
        let _admin = self.admin_lock.lock().unwrap();

        let (old_cc, do_shutdown, do_clear_shst, do_enable, do_reset) = {
            let mut st = self.ctrl.lock().unwrap();
            let old_cc = st.cc;
            st.cc = new_cc;

            let old_shn = (old_cc >> CC_SHN_SHIFT) & CC_SHN_MASK;
            let new_shn = (new_cc >> CC_SHN_SHIFT) & CC_SHN_MASK;
            let old_en = (old_cc & CC_EN) != 0;
            let new_en = (new_cc & CC_EN) != 0;

            (
                old_cc,
                new_shn != 0 && old_shn == 0,
                new_shn == 0 && old_shn != 0,
                new_en && !old_en,
                !new_en && old_en,
            )
        };
        let _ = old_cc;

        if do_shutdown {
            let _ = self.backend.flush();
            let mut st = self.ctrl.lock().unwrap();
            st.csts = (st.csts & !CSTS_SHST_MASK) | CSTS_SHST_COMPLETE;
        } else if do_clear_shst {
            let mut st = self.ctrl.lock().unwrap();
            st.csts &= !CSTS_SHST_MASK;
        }

        if do_reset {
            self.controller_reset_locked();
            return;
        }

        if do_enable {
            self.start_controller_locked(new_cc);
        }
    }

    fn start_controller_locked(&self, cc: u32) {
        let css = (cc >> CC_CSS_SHIFT) & CC_CSS_MASK;
        let mps = (cc >> CC_MPS_SHIFT) & CC_MPS_MASK;

        let (aqa, asq, acq) = {
            let st = self.ctrl.lock().unwrap();
            (st.aqa, st.asq, st.acq)
        };

        let asqs = (aqa & 0xfff) as u16;
        let acqs = ((aqa >> 16) & 0xfff) as u16;

        let valid = css == 0
            && (NVME_MPSMIN..=NVME_MPSMAX).contains(&mps)
            && asqs >= 1
            && acqs >= 1
            && asq != 0
            && acq != 0;

        if !valid {
            self.ctrl.lock().unwrap().csts = CSTS_CFS;
            return;
        }

        let page_size = 4096u64 << mps;
        let page_mask = page_size - 1;
        let asq_entries = asqs + 1;
        let acq_entries = acqs + 1;

        let aligned_and_mapped = (asq & page_mask) == 0
            && (acq & page_mask) == 0
            && self.mem.checked_offset(asq, usize::from(asq_entries) * 64).is_some()
            && self.mem.checked_offset(acq, usize::from(acq_entries) * 16).is_some();

        if !aligned_and_mapped {
            self.ctrl.lock().unwrap().csts = CSTS_CFS;
            return;
        }

        let admin_cq = Arc::new(CompletionQueue::new(0, acq, acq_entries, 0, true));
        {
            let mut db = self.doorbells.write().unwrap();
            db.cqs[0] = Some(admin_cq);
            db.publish_snapshot(&self.doorbell_snap);
        }
        {
            let mut st = self.ctrl.lock().unwrap();
            st.page_size = page_size;
            st.admin_sq = Some(AdminSqState { base_gpa: asq, size: asq_entries, head: 0, tail: 0 });
            st.qs_created = false;
            st.outstanding_aers.clear();
            st.csts = CSTS_RDY;
        }
    }

    fn write_doorbell(&self, offset: u64, val: u64) {
        if (offset & 0x3) != 0 {
            return;
        }
        let db_idx = (offset - REG_DOORBELL_BASE) >> 2;
        let qid = (db_idx >> 1) as u16;
        let is_cq = (db_idx & 1) != 0;
        let ptr = (val & 0xffff) as u16;

        if qid == 0 {
            if is_cq {
                self.write_admin_cq_head(ptr);
            } else {
                self.write_admin_sq_tail(ptr);
            }
            return;
        }

        let idx = usize::from(qid);
        if idx >= NVME_MAX_QUEUES_SLOTS {
            return;
        }

        let snap_ptr = self.doorbell_snap.load(Ordering::Acquire);
        // SAFETY: `snap_ptr` points to an immutable `DoorbellSnapshot` kept alive until `Drop`.
        let snap = unsafe { &*snap_ptr };
        if is_cq {
            if let Some(ref cq) = snap.cqs[idx] {
                cq.update_head_io(ptr, &self.irq);
            }
        } else if let Some(ref sq) = snap.io_sqs[idx]
            && ptr < sq.size
        {
            sq.wake.kick(ptr);
        }
    }

    fn write_admin_cq_head(&self, new_head: u16) {
        let was_full = {
            let db = self.doorbells.read().unwrap();
            let Some(ref admin_cq) = db.cqs[0] else {
                return;
            };
            admin_cq.update_head(new_head, &self.irq)
        };
        if was_full {
            let _admin = self.admin_lock.lock().unwrap();
            self.drain_admin_sq_locked();
        }
    }

    fn write_admin_sq_tail(&self, new_tail: u16) {
        let _admin = self.admin_lock.lock().unwrap();
        {
            let mut st = self.ctrl.lock().unwrap();
            if (st.csts & CSTS_RDY) == 0 {
                return;
            }
            let Some(ref mut sq) = st.admin_sq else {
                return;
            };
            if new_tail >= sq.size {
                return;
            }
            sq.tail = new_tail;
        }
        self.drain_admin_sq_locked();
    }

    fn drain_admin_sq_locked(&self) {
        loop {
            let admin_cq = {
                let db = self.doorbells.read().unwrap();
                match db.cqs[0] {
                    Some(ref cq) => Arc::clone(cq),
                    None => return,
                }
            };
            if admin_cq.is_full() {
                return;
            }

            let next = {
                let mut st = self.ctrl.lock().unwrap();
                if (st.csts & CSTS_RDY) == 0 {
                    return;
                }
                let Some(ref mut sq) = st.admin_sq else {
                    return;
                };
                if sq.head == sq.tail {
                    return;
                }
                let idx = sq.head;
                let base = sq.base_gpa;
                sq.head = (sq.head + 1) % sq.size;
                (base, idx, sq.head, st.page_size)
            };

            let (sq_base, sq_idx, new_head, page_size) = next;
            let Some(cmd) = read_nvme_cmd(&self.mem, sq_base, sq_idx) else {
                self.ctrl.lock().unwrap().csts |= CSTS_CFS;
                return;
            };

            let outcome = self.execute_admin_cmd_locked(&cmd, page_size);
            if let Some(h) = outcome.join_handle {
                let _ = h.join();
            }
            if let Some((cid, dw0, status)) = outcome.extra_cqe {
                let _ = admin_cq.try_post_cqe(
                    &self.mem,
                    CqePayload { sq_head: new_head, sq_id: 0, cid, dw0, status },
                    &self.irq,
                );
            }
            if let Some((dw0, status)) = outcome.primary {
                let _ = admin_cq.try_post_cqe(
                    &self.mem,
                    CqePayload { sq_head: new_head, sq_id: 0, cid: cmd.cid, dw0, status },
                    &self.irq,
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Admin Command Dispatch
    // -----------------------------------------------------------------------

    fn execute_admin_cmd_locked(&self, cmd: &NvmeCmd, page_size: u64) -> AdminExecOutcome {
        let simple = |primary: Option<(u32, u16)>| AdminExecOutcome {
            primary,
            extra_cqe: None,
            join_handle: None,
        };
        match cmd.opcode {
            ADM_IDENTIFY => simple(Some((0, self.admin_identify(cmd, page_size)))),
            ADM_CREATE_IO_CQ => simple(Some((0, self.admin_create_io_cq(cmd, page_size)))),
            ADM_DELETE_IO_CQ => simple(Some((0, self.admin_delete_io_cq(cmd)))),
            ADM_CREATE_IO_SQ => simple(Some((0, self.admin_create_io_sq(cmd, page_size)))),
            ADM_DELETE_IO_SQ => {
                let (status, join_handle) = self.admin_delete_io_sq(cmd);
                AdminExecOutcome { primary: Some((0, status)), extra_cqe: None, join_handle }
            }
            ADM_SET_FEATURES => simple(Some(self.admin_set_features(cmd))),
            ADM_GET_FEATURES => simple(Some(self.admin_get_features(cmd))),
            ADM_GET_LOG_PAGE => simple(Some((0, self.admin_get_log_page(cmd, page_size)))),
            ADM_ASYNC_EVENT_REQ => simple(self.admin_async_event_req(cmd)),
            ADM_ABORT => {
                let abort = self.admin_abort(cmd);
                AdminExecOutcome {
                    primary: Some(abort.primary),
                    extra_cqe: abort.aborted_aer,
                    join_handle: None,
                }
            }
            _ => simple(Some((0, NVME_INVALID_OPCODE | NVME_DNR))),
        }
    }

    fn admin_identify(&self, cmd: &NvmeCmd, page_size: u64) -> u16 {
        let cns = (cmd.dw10 & 0xff) as u8;
        match cns {
            CNS_IDENTIFY_CTRL => {
                let data = self.build_identify_controller();
                match prp_copy_to_guest(&self.mem, page_size, cmd.prp1, cmd.prp2, &data) {
                    Ok(()) => NVME_SUCCESS,
                    Err(st) => st,
                }
            }
            CNS_IDENTIFY_NS => {
                if cmd.nsid != NVME_NSID_PRIMARY && cmd.nsid != NVME_NSID_BROADCAST {
                    return NVME_INVALID_NSID | NVME_DNR;
                }
                let data = self.build_identify_namespace();
                match prp_copy_to_guest(&self.mem, page_size, cmd.prp1, cmd.prp2, &data) {
                    Ok(()) => NVME_SUCCESS,
                    Err(st) => st,
                }
            }
            CNS_ACTIVE_NS_LIST => {
                if cmd.nsid >= NVME_NSID_BROADCAST - 1 {
                    return NVME_INVALID_NSID | NVME_DNR;
                }
                let mut data = [0u8; 4096];
                if cmd.nsid == 0 {
                    data[0..4].copy_from_slice(&NVME_NSID_PRIMARY.to_le_bytes());
                }
                match prp_copy_to_guest(&self.mem, page_size, cmd.prp1, cmd.prp2, &data) {
                    Ok(()) => NVME_SUCCESS,
                    Err(st) => st,
                }
            }
            CNS_NS_DESCR_LIST => {
                if cmd.nsid != NVME_NSID_PRIMARY {
                    return NVME_INVALID_NSID | NVME_DNR;
                }
                let mut data = [0u8; 4096];
                let uuid = derive_ns_uuid(&self.serial);
                data[0] = 0x03; // NIDT = UUID
                data[1] = 16; // NIDL = 16 bytes
                data[4..20].copy_from_slice(&uuid);
                match prp_copy_to_guest(&self.mem, page_size, cmd.prp1, cmd.prp2, &data) {
                    Ok(()) => NVME_SUCCESS,
                    Err(st) => st,
                }
            }
            _ => NVME_INVALID_FIELD | NVME_DNR,
        }
    }

    fn build_identify_controller(&self) -> [u8; 4096] {
        let mut id = [0u8; 4096];
        id[0..2].copy_from_slice(&PCI_VENDOR_REDHAT.to_le_bytes());
        id[2..4].copy_from_slice(&PCI_SUBSYS_VENDOR_VIRTIO.to_le_bytes());
        write_ascii_padded(&mut id[4..24], &self.serial);
        write_ascii_padded(&mut id[24..64], "Guesthouse NVMe");
        write_ascii_padded(&mut id[64..72], "1.4.0   ");
        id[72] = 6; // RAB
        id[73..76].copy_from_slice(&[0x00, 0x00, 0x00]); // IEEE OUI
        id[76] = 0; // CMIC
        id[77] = NVME_MDTS; // MDTS = 7 (512 KiB)
        let cntlid = u16::from(self.bdf.dev).max(1);
        id[78..80].copy_from_slice(&cntlid.to_le_bytes()); // CNTLID
        id[80..84].copy_from_slice(&NVME_SPEC_VER_1_4.to_le_bytes()); // VER = 1.4.0
        id[111] = 1; // CNTRLTYPE = I/O Controller
        id[256..258].copy_from_slice(&0u16.to_le_bytes()); // OACS
        id[258] = 3; // ACL
        id[259] = 3; // AERL (4 concurrent AERs)
        id[260] = 0x02; // FRMW (1 firmware slot)
        id[261] = 0x04; // LPA (extended log page offset & length)
        id[262] = 63; // ELPE
        id[263] = 0; // NPSS (1 power state)
        id[266..268].copy_from_slice(&NVME_TEMP_WARN_K.to_le_bytes()); // WCTEMP
        id[268..270].copy_from_slice(&NVME_TEMP_CRIT_K.to_le_bytes()); // CCTEMP
        id[512] = 0x66; // SQES (min 64B, max 64B)
        id[513] = 0x44; // CQES (min 16B, max 16B)
        id[516..520].copy_from_slice(&1u32.to_le_bytes()); // NN = 1 namespace
        let oncs: u16 = (1 << 2) | (1 << 3); // Dataset Management + Write Zeroes
        id[520..522].copy_from_slice(&oncs.to_le_bytes());
        id[525] = 1; // VWC = Volatile Write Cache present
        id[526..528].copy_from_slice(&0u16.to_le_bytes()); // AWUN
        id[528..530].copy_from_slice(&0u16.to_le_bytes()); // AWUPF
        let subnqn = if self.serial.starts_with("extra") {
            format!("nqn.2026-12.com.guesthouse:{}\0", self.serial)
        } else {
            "nqn.2026-12.com.guesthouse:nvme-0\0".to_string()
        };
        let subnqn_bytes = subnqn.as_bytes();
        let copy_len = subnqn_bytes.len().min(256);
        id[768..768 + copy_len].copy_from_slice(&subnqn_bytes[..copy_len]);
        // Power State 0 descriptor at offset 2048.
        id[2048..2050].copy_from_slice(&2500u16.to_le_bytes()); // MP = 25.00W
        id[2052..2056].copy_from_slice(&0x10u32.to_le_bytes()); // ENLAT
        id[2056..2060].copy_from_slice(&0x04u32.to_le_bytes()); // EXLAT
        id
    }

    fn build_identify_namespace(&self) -> [u8; 4096] {
        let mut ns = [0u8; 4096];
        let total_sectors = self.backend.capacity_bytes() / NVME_SECTOR_SIZE;
        let total_bytes = u128::from(total_sectors) * u128::from(NVME_SECTOR_SIZE);

        ns[0..8].copy_from_slice(&total_sectors.to_le_bytes()); // NSZE
        ns[8..16].copy_from_slice(&total_sectors.to_le_bytes()); // NCAP
        ns[16..24].copy_from_slice(&total_sectors.to_le_bytes()); // NUSE
        ns[24] = 0; // NSFEAT
        ns[25] = 0; // NLBAF (1 LBA format, 0-based)
        ns[26] = 0; // FLBAS (format 0)
        ns[28] = 0; // DPC
        ns[33] = 0x08; // DLFEAT: Write Zeroes DEAC bit supported
        ns[48..64].copy_from_slice(&total_bytes.to_le_bytes()); // NVMCAP
        if self.backend.read_only() {
            ns[99] = 1; // NSATTR bit 0 = Read-Only
        }
        let lbaf0: u32 = 9 << 16; // MS = 0, LBADS = 9 (512 bytes), RP = 0
        ns[128..132].copy_from_slice(&lbaf0.to_le_bytes());
        ns
    }

    fn admin_create_io_cq(&self, cmd: &NvmeCmd, page_size: u64) -> u16 {
        let cqid = (cmd.dw10 & 0xffff) as u16;
        let qsize = ((cmd.dw10 >> 16) & 0xffff) as u16;
        let pc = (cmd.dw11 & 1) != 0;
        let ien = ((cmd.dw11 >> 1) & 1) != 0;
        let iv = ((cmd.dw11 >> 16) & 0xffff) as u16;
        let prp1 = cmd.prp1;

        let cc = self.ctrl.lock().unwrap().cc;
        let iosqes = (cc >> CC_IOSQES_SHIFT) & CC_IOSQES_MASK;
        let iocqes = (cc >> CC_IOCQES_SHIFT) & CC_IOCQES_MASK;
        if (iosqes != 0 && iosqes != 6) || (iocqes != 0 && iocqes != 4) {
            return NVME_MAX_QSIZE_EXCEEDED | NVME_DNR;
        }
        if cqid == 0 || cqid > self.max_io_queues {
            return NVME_INVALID_QID | NVME_DNR;
        }
        if qsize == 0 || qsize > NVME_MQES {
            return NVME_MAX_QSIZE_EXCEEDED | NVME_DNR;
        }
        if !pc {
            return NVME_INVALID_FIELD | NVME_DNR;
        }
        if (prp1 & (page_size - 1)) != 0 {
            return NVME_INVALID_PRP_OFFSET | NVME_DNR;
        }
        if ien && iv >= MSIX_VECTORS {
            return NVME_INVALID_IRQ_VECTOR | NVME_DNR;
        }

        let entries = qsize + 1;
        if self.mem.checked_offset(prp1, usize::from(entries) * 16).is_none() {
            return NVME_DATA_TRAS_ERROR | NVME_DNR;
        }

        let idx = usize::from(cqid);
        {
            let mut db = self.doorbells.write().unwrap();
            if db.cqs[idx].is_some() {
                return NVME_INVALID_QID | NVME_DNR;
            }
            db.cqs[idx] = Some(Arc::new(CompletionQueue::new(cqid, prp1, entries, iv, ien)));
            db.publish_snapshot(&self.doorbell_snap);
        }
        self.ctrl.lock().unwrap().qs_created = true;
        NVME_SUCCESS
    }

    fn admin_delete_io_cq(&self, cmd: &NvmeCmd) -> u16 {
        let cqid = (cmd.dw10 & 0xffff) as u16;
        if cqid == 0 || cqid > self.max_io_queues {
            return NVME_INVALID_CQID | NVME_DNR;
        }
        let idx = usize::from(cqid);
        let removed = {
            let mut db = self.doorbells.write().unwrap();
            let Some(ref cq) = db.cqs[idx] else {
                return NVME_INVALID_CQID | NVME_DNR;
            };
            if cq.attached_sqs.load(Ordering::Acquire) != 0 {
                return NVME_INVALID_QUEUE_DEL | NVME_DNR;
            }
            cq.mark_closing();
            let old = db.cqs[idx].take();
            db.publish_snapshot(&self.doorbell_snap);
            old
        };
        if removed.is_some() {
            self.irq.clear_cq_pending(cqid);
        }
        NVME_SUCCESS
    }

    fn admin_create_io_sq(&self, cmd: &NvmeCmd, page_size: u64) -> u16 {
        let sqid = (cmd.dw10 & 0xffff) as u16;
        let qsize = ((cmd.dw10 >> 16) & 0xffff) as u16;
        let pc = (cmd.dw11 & 1) != 0;
        let cqid = ((cmd.dw11 >> 16) & 0xffff) as u16;
        let prp1 = cmd.prp1;

        if cqid == 0 || cqid > self.max_io_queues {
            return NVME_INVALID_CQID | NVME_DNR;
        }
        if sqid == 0 || sqid > self.max_io_queues {
            return NVME_INVALID_QID | NVME_DNR;
        }
        if qsize == 0 || qsize > NVME_MQES {
            return NVME_MAX_QSIZE_EXCEEDED | NVME_DNR;
        }
        if !pc {
            return NVME_INVALID_FIELD | NVME_DNR;
        }
        if (prp1 & (page_size - 1)) != 0 {
            return NVME_INVALID_PRP_OFFSET | NVME_DNR;
        }

        let entries = qsize + 1;
        if self.mem.checked_offset(prp1, usize::from(entries) * 64).is_none() {
            return NVME_DATA_TRAS_ERROR | NVME_DNR;
        }

        let sq_idx = usize::from(sqid);
        let cq_idx = usize::from(cqid);
        let cq = {
            let db = self.doorbells.read().unwrap();
            if db.io_sqs[sq_idx].is_some() {
                return NVME_INVALID_QID | NVME_DNR;
            }
            let Some(ref cq) = db.cqs[cq_idx] else {
                return NVME_INVALID_CQID | NVME_DNR;
            };
            Arc::clone(cq)
        };

        let wake = Arc::new(SqWake::new());
        let worker_wake = Arc::clone(&wake);
        let worker_cq = Arc::clone(&cq);
        let worker_backend = Arc::clone(&self.backend);
        let worker_mem = Arc::clone(&self.mem);
        let worker_irq = Arc::clone(&self.irq);
        let worker_rd = Arc::clone(&self.rd_bytes);
        let worker_wr = Arc::clone(&self.wr_bytes);
        let thread_name = format!("nvme-{}-sq{sqid}", self.serial);

        let handle = match thread::Builder::new().name(thread_name).spawn(move || {
            io_sq_worker(
                sqid,
                prp1,
                entries,
                page_size,
                worker_wake,
                worker_cq,
                worker_backend,
                worker_mem,
                worker_irq,
                worker_rd,
                worker_wr,
            );
        }) {
            Ok(h) => h,
            Err(_) => return NVME_DATA_TRAS_ERROR | NVME_DNR,
        };

        {
            let mut db = self.doorbells.write().unwrap();
            cq.attached_sqs.fetch_add(1, Ordering::AcqRel);
            db.io_sqs[sq_idx] = Some(IoSqEntry { size: entries, cq, wake, worker: Some(handle) });
            db.publish_snapshot(&self.doorbell_snap);
        }
        NVME_SUCCESS
    }

    fn admin_delete_io_sq(&self, cmd: &NvmeCmd) -> (u16, Option<JoinHandle<()>>) {
        let sqid = (cmd.dw10 & 0xffff) as u16;
        if sqid == 0 || sqid > self.max_io_queues {
            return (NVME_INVALID_QID | NVME_DNR, None);
        }
        let idx = usize::from(sqid);
        let removed = {
            let mut db = self.doorbells.write().unwrap();
            let old = db.io_sqs[idx].take();
            if old.is_some() {
                db.publish_snapshot(&self.doorbell_snap);
            }
            old
        };
        let Some(mut sq) = removed else {
            return (NVME_INVALID_QID | NVME_DNR, None);
        };
        sq.wake.request_stop();
        sq.cq.wake_waiters();
        sq.cq.attached_sqs.fetch_sub(1, Ordering::AcqRel);
        (NVME_SUCCESS, sq.worker.take())
    }

    fn admin_set_features(&self, cmd: &NvmeCmd) -> (u32, u16) {
        let fid = (cmd.dw10 & 0xff) as u8;
        let save = (cmd.dw10 >> 31) & 1;
        if save != 0 {
            return (0, NVME_FID_NOT_SAVEABLE | NVME_DNR);
        }

        let mut need_flush = false;
        let res = {
            let mut st = self.ctrl.lock().unwrap();
            match fid {
                FID_ARBITRATION => {
                    st.features.arbitration = cmd.dw11;
                    (0, NVME_SUCCESS)
                }
                FID_POWER_MANAGEMENT => {
                    let ps = cmd.dw11 & 0x1f;
                    if ps != 0 {
                        (0, NVME_INVALID_FIELD | NVME_DNR)
                    } else {
                        st.features.power_mgmt = cmd.dw11 & 0xff;
                        (0, NVME_SUCCESS)
                    }
                }
                FID_TEMPERATURE_THRESHOLD => {
                    let tmpsel = (cmd.dw11 >> 16) & 0xf;
                    let thsel = (cmd.dw11 >> 20) & 0x3;
                    if tmpsel == 0 {
                        match thsel {
                            0 => st.features.temp_thresh_hi = (cmd.dw11 & 0xffff) as u16,
                            1 => st.features.temp_thresh_low = (cmd.dw11 & 0xffff) as u16,
                            _ => return (0, NVME_INVALID_FIELD | NVME_DNR),
                        }
                    }
                    (0, NVME_SUCCESS)
                }
                FID_ERROR_RECOVERY => {
                    st.features.err_recovery = cmd.dw11;
                    (0, NVME_SUCCESS)
                }
                FID_VOLATILE_WRITE_CACHE => {
                    let enable = cmd.dw11 & 1;
                    if enable == 0 && st.features.vwc != 0 {
                        need_flush = true;
                    }
                    st.features.vwc = enable;
                    (0, NVME_SUCCESS)
                }
                FID_NUMBER_OF_QUEUES => {
                    if st.qs_created {
                        return (0, NVME_CMD_SEQ_ERROR | NVME_DNR);
                    }
                    let nsqr = cmd.dw11 & 0xffff;
                    let ncqr = (cmd.dw11 >> 16) & 0xffff;
                    if nsqr == 0xffff || ncqr == 0xffff {
                        return (0, NVME_INVALID_FIELD | NVME_DNR);
                    }
                    let alloc = u32::from(self.max_io_queues - 1);
                    ((alloc << 16) | alloc, NVME_SUCCESS)
                }
                FID_INTERRUPT_COALESCING => {
                    st.features.int_coalescing = cmd.dw11 & 0xffff;
                    (0, NVME_SUCCESS)
                }
                FID_INTERRUPT_VECTOR_CONF => {
                    let iv = (cmd.dw11 & 0xffff) as usize;
                    if iv >= usize::from(MSIX_VECTORS) {
                        return (0, NVME_INVALID_FIELD | NVME_DNR);
                    }
                    st.features.int_vector_cd[iv] = (cmd.dw11 & (1 << 16)) != 0;
                    (0, NVME_SUCCESS)
                }
                FID_WRITE_ATOMICITY => {
                    st.features.write_atomicity = cmd.dw11 & 1;
                    (0, NVME_SUCCESS)
                }
                FID_ASYNC_EVENT_CONF => {
                    st.features.async_event_cfg = cmd.dw11;
                    (0, NVME_SUCCESS)
                }
                FID_SW_PROGRESS_MARKER => {
                    st.features.sw_progress_marker = (cmd.dw11 & 0xff) as u8;
                    (0, NVME_SUCCESS)
                }
                _ => (0, NVME_INVALID_FIELD | NVME_DNR),
            }
        };

        if need_flush {
            let _ = self.backend.flush();
        }
        res
    }

    fn admin_get_features(&self, cmd: &NvmeCmd) -> (u32, u16) {
        let fid = (cmd.dw10 & 0xff) as u8;
        let sel = (cmd.dw10 >> 8) & 0x7;

        let supported = matches!(
            fid,
            FID_ARBITRATION
                | FID_POWER_MANAGEMENT
                | FID_TEMPERATURE_THRESHOLD
                | FID_ERROR_RECOVERY
                | FID_VOLATILE_WRITE_CACHE
                | FID_NUMBER_OF_QUEUES
                | FID_INTERRUPT_COALESCING
                | FID_INTERRUPT_VECTOR_CONF
                | FID_WRITE_ATOMICITY
                | FID_ASYNC_EVENT_CONF
                | FID_SW_PROGRESS_MARKER
        );
        if !supported {
            return (0, NVME_INVALID_FIELD | NVME_DNR);
        }

        // Select = 3 returns Supported Capabilities bitmask (bit 2 = changeable).
        if sel == 3 {
            let cap = if fid == FID_NUMBER_OF_QUEUES { 0 } else { 1 << 2 };
            return (cap, NVME_SUCCESS);
        }

        let use_default = sel == 1 || sel == 2;
        let st = self.ctrl.lock().unwrap();
        let val = match fid {
            FID_ARBITRATION => {
                if use_default { 0x0000_0007 } else { st.features.arbitration }
            }
            FID_POWER_MANAGEMENT => {
                if use_default { 0 } else { st.features.power_mgmt }
            }
            FID_TEMPERATURE_THRESHOLD => {
                let tmpsel = (cmd.dw11 >> 16) & 0xf;
                let thsel = (cmd.dw11 >> 20) & 0x3;
                if tmpsel != 0 {
                    0
                } else {
                    match thsel {
                        0 => u32::from(if use_default {
                            NVME_TEMP_WARN_K
                        } else {
                            st.features.temp_thresh_hi
                        }),
                        1 => u32::from(if use_default { 0 } else { st.features.temp_thresh_low }),
                        _ => return (0, NVME_INVALID_FIELD | NVME_DNR),
                    }
                }
            }
            FID_ERROR_RECOVERY => {
                if use_default { 0 } else { st.features.err_recovery }
            }
            FID_VOLATILE_WRITE_CACHE => {
                if use_default { 1 } else { st.features.vwc }
            }
            FID_NUMBER_OF_QUEUES => {
                let alloc = u32::from(self.max_io_queues - 1);
                (alloc << 16) | alloc
            }
            FID_INTERRUPT_COALESCING => {
                if use_default { 0 } else { st.features.int_coalescing }
            }
            FID_INTERRUPT_VECTOR_CONF => {
                let iv = (cmd.dw11 & 0xffff) as usize;
                if iv >= usize::from(MSIX_VECTORS) {
                    return (0, NVME_INVALID_FIELD | NVME_DNR);
                }
                let cd = if use_default { iv == 0 } else { st.features.int_vector_cd[iv] };
                (iv as u32) | if cd { 1 << 16 } else { 0 }
            }
            FID_WRITE_ATOMICITY => {
                if use_default { 0 } else { st.features.write_atomicity }
            }
            FID_ASYNC_EVENT_CONF => {
                if use_default { 0 } else { st.features.async_event_cfg }
            }
            FID_SW_PROGRESS_MARKER => {
                if use_default { 0 } else { u32::from(st.features.sw_progress_marker) }
            }
            _ => unreachable!(),
        };
        (val, NVME_SUCCESS)
    }

    fn admin_get_log_page(&self, cmd: &NvmeCmd, page_size: u64) -> u16 {
        let lid = (cmd.dw10 & 0xff) as u8;
        let numdl = u64::from((cmd.dw10 >> 16) & 0xffff);
        let numdu = u64::from(cmd.dw11 & 0xffff);
        let numd = ((numdu << 16) | numdl) + 1;
        let Some(byte_len_u64) = numd.checked_mul(4) else {
            return NVME_INVALID_FIELD | NVME_DNR;
        };
        if byte_len_u64 > NVME_MAX_TRANSFER_BYTES as u64 {
            return NVME_INVALID_FIELD | NVME_DNR;
        }
        let byte_len = byte_len_u64 as usize;

        let lpo = (u64::from(cmd.dw13) << 32) | u64::from(cmd.dw12);
        if (lpo & 0x3) != 0 {
            return NVME_INVALID_FIELD | NVME_DNR;
        }

        let mut payload = vec![0u8; byte_len];
        match lid {
            LID_ERROR_INFO | LID_CHANGED_NS_LIST => {
                // Zero-filled log page.
            }
            LID_SMART_HEALTH => {
                let mut smart = [0u8; 512];
                smart[0] = 0; // critical_warning
                smart[1..3].copy_from_slice(&NVME_TEMP_DEFAULT_K.to_le_bytes());
                smart[3] = 100; // available_spare (%)
                smart[4] = 10; // available_spare_threshold (%)
                smart[5] = 0; // percentage_used
                let units_rd = u128::from(self.rd_bytes() / (512 * 1000));
                let units_wr = u128::from(self.wr_bytes() / (512 * 1000));
                smart[32..48].copy_from_slice(&units_rd.to_le_bytes());
                smart[48..64].copy_from_slice(&units_wr.to_le_bytes());
                copy_log_slice(&smart, lpo, &mut payload);
            }
            LID_FW_SLOT_INFO => {
                let mut fw = [0u8; 512];
                fw[0] = 0x01; // Active Firmware Info: slot 1
                fw[8..16].copy_from_slice(b"1.4.0   ");
                copy_log_slice(&fw, lpo, &mut payload);
            }
            LID_CMD_EFFECTS => {
                let mut eff = [0u8; 4096];
                // Mark supported Admin commands (CSUPP = bit 0).
                for opc in [
                    ADM_DELETE_IO_SQ,
                    ADM_CREATE_IO_SQ,
                    ADM_GET_LOG_PAGE,
                    ADM_DELETE_IO_CQ,
                    ADM_CREATE_IO_CQ,
                    ADM_IDENTIFY,
                    ADM_ABORT,
                    ADM_SET_FEATURES,
                    ADM_GET_FEATURES,
                    ADM_ASYNC_EVENT_REQ,
                ] {
                    let off = usize::from(opc) * 4;
                    eff[off..off + 4].copy_from_slice(&1u32.to_le_bytes());
                }
                // Mark supported NVM I/O commands (offset 1024 + opcode * 4).
                for (opc, val) in [
                    (IO_FLUSH, 1u32),
                    (IO_WRITE, 3u32), // CSUPP | LBCC
                    (IO_READ, 1u32),
                    (IO_WRITE_ZEROES, 3u32),
                    (IO_DATASET_MANAGEMENT, 3u32),
                ] {
                    let off = 1024 + usize::from(opc) * 4;
                    eff[off..off + 4].copy_from_slice(&val.to_le_bytes());
                }
                copy_log_slice(&eff, lpo, &mut payload);
            }
            _ => return NVME_INVALID_LOG_ID | NVME_DNR,
        }

        match prp_copy_to_guest(&self.mem, page_size, cmd.prp1, cmd.prp2, &payload) {
            Ok(()) => NVME_SUCCESS,
            Err(st) => st,
        }
    }

    fn admin_async_event_req(&self, cmd: &NvmeCmd) -> Option<(u32, u16)> {
        let mut st = self.ctrl.lock().unwrap();
        if st.outstanding_aers.len() >= NVME_MAX_AERS {
            return Some((0, NVME_AER_LIMIT_EXCEEDED | NVME_DNR));
        }
        st.outstanding_aers.push(cmd.cid);
        // Hold outstanding AER without completing until an async event or abort occurs.
        None
    }

    fn admin_abort(&self, cmd: &NvmeCmd) -> AbortOutcome {
        let sqid = (cmd.dw10 & 0xffff) as u16;
        let target_cid = ((cmd.dw10 >> 16) & 0xffff) as u16;
        if sqid == 0 {
            let mut st = self.ctrl.lock().unwrap();
            if let Some(pos) = st.outstanding_aers.iter().position(|&c| c == target_cid) {
                st.outstanding_aers.remove(pos);
                return AbortOutcome {
                    primary: (0, NVME_SUCCESS),
                    aborted_aer: Some((target_cid, 0, NVME_CMD_ABORT_REQ)),
                };
            }
        }
        // DW0 = 1 indicates command could not be aborted (already completed or not found).
        AbortOutcome { primary: (1, NVME_SUCCESS), aborted_aer: None }
    }
}

impl Drop for NvmePci {
    fn drop(&mut self) {
        let _admin = self.admin_lock.lock().unwrap();
        let handles = self.teardown_queues_locked(false);
        join_workers(handles);
        self.irq.reset_intx();
        let cur = self.doorbell_snap.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if !cur.is_null() {
            // SAFETY: `&mut self` guarantees no concurrent doorbell readers remain.
            unsafe { drop(Box::from_raw(cur)) };
        }
        if let Ok(mut db) = self.doorbells.write() {
            for addr in db.retired_snapshots.drain(..) {
                // SAFETY: every address came from `Box::into_raw`.
                unsafe { drop(Box::from_raw(addr as *mut DoorbellSnapshot)) };
            }
        }
    }
}

impl PciDevice for NvmePci {
    fn bdf(&self) -> PciBdf {
        self.bdf
    }

    fn config_read(&self, offset: u16, size: usize) -> u64 {
        if offset >= 256 {
            return 0;
        }
        let cfg = self.build_config_page();
        crate::pci::read_le_bytes(&cfg, usize::from(offset), size)
    }

    fn config_write(&self, offset: u16, size: usize, val: u64) {
        if (CAP_MSIX_OFF..CAP_MSIX_OFF + MSIX_CAP_SIZE).contains(&offset) {
            self.msix.cap_write(offset - CAP_MSIX_OFF, size, val, self.irq.irq_sink.as_ref());
            self.irq.reconcile_intx();
            return;
        }

        let mut trigger_flr = false;
        let bytes = val.to_le_bytes();
        let n = size.min(4);
        {
            let mut p = self.pci_cfg.lock().unwrap();
            for (i, &b) in bytes.iter().take(n).enumerate() {
                let pos = offset.saturating_add(i as u16);
                match pos {
                    0x3c => p.interrupt_line = b,
                    // PMCSR at 0x44..0x46 (only power state bits 1:0 are writable; NO_SOFT_RESET preserved).
                    0x44 => {
                        let cur = (p.pm_csr & !PCI_PM_CTRL_STATE_MASK)
                            | (u16::from(b) & PCI_PM_CTRL_STATE_MASK);
                        p.pm_csr = cur | PCI_PM_CTRL_NO_SOFT_RESET;
                    }
                    // PCIe DEVCTL at 0x58..0x5A.
                    0x58 => p.pcie_devctl = (p.pcie_devctl & 0xff00) | u16::from(b),
                    0x59 => {
                        let hi = u16::from(b) << 8;
                        if (hi & PCI_EXP_DEVCTL_BCR_FLR) != 0 {
                            trigger_flr = true;
                        }
                        p.pcie_devctl = (p.pcie_devctl & 0x00ff) | (hi & !PCI_EXP_DEVCTL_BCR_FLR);
                    }
                    // PCIe DEVSTA at 0x5A..0x5C (W1C low 4 bits).
                    0x5a => p.pcie_devsta &= !(u16::from(b) & 0x000f),
                    // PCIe LNKCTL at 0x60..0x62.
                    0x60 => p.pcie_lnkctl = (p.pcie_lnkctl & 0xff00) | u16::from(b),
                    0x61 => p.pcie_lnkctl = (p.pcie_lnkctl & 0x00ff) | ((u16::from(b) & 0x0f) << 8),
                    // PCIe DEVCTL2 at 0x78..0x7A.
                    0x78 => p.pcie_devctl2 = (p.pcie_devctl2 & 0xff00) | u16::from(b),
                    0x79 => p.pcie_devctl2 = (p.pcie_devctl2 & 0x00ff) | (u16::from(b) << 8),
                    // PCIe LNKCTL2 at 0x80..0x82.
                    0x80 => p.pcie_lnkctl2 = (p.pcie_lnkctl2 & 0xff00) | u16::from(b),
                    0x81 => p.pcie_lnkctl2 = (p.pcie_lnkctl2 & 0x00ff) | (u16::from(b) << 8),
                    _ => {}
                }
            }
        }

        if trigger_flr {
            let _admin = self.admin_lock.lock().unwrap();
            let handles = self.teardown_queues_locked(true);
            join_workers(handles);
            self.irq.reset_intx();
        }
    }

    fn bar_defs(&self) -> &[BarDef] {
        &self.bars
    }

    fn bar_read(&self, bar: u8, offset: u64, size: usize) -> u64 {
        match bar {
            0 => {
                if offset < REG_DOORBELL_BASE {
                    self.read_bar0_regs(offset, size)
                } else {
                    0
                }
            }
            2 => {
                let tbl = u64::from(BAR2_MSIX_TABLE_OFF);
                let pba = u64::from(BAR2_MSIX_PBA_OFF);
                if (tbl..tbl + self.msix.table_size()).contains(&offset) {
                    self.msix.table_read(offset - tbl, size)
                } else if (pba..pba + self.msix.pba_size()).contains(&offset) {
                    self.msix.pba_read(offset - pba, size)
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    fn bar_write(&self, bar: u8, offset: u64, size: usize, val: u64) {
        match bar {
            0 => {
                if offset < REG_DOORBELL_BASE {
                    self.write_bar0_regs(offset, size, val);
                } else if offset < BAR0_SIZE {
                    self.write_doorbell(offset, val);
                }
            }
            2 => {
                let tbl = u64::from(BAR2_MSIX_TABLE_OFF);
                if (tbl..tbl + self.msix.table_size()).contains(&offset) {
                    self.msix.table_write(offset - tbl, size, val, self.irq.irq_sink.as_ref());
                }
            }
            _ => {}
        }
    }

    fn on_command_changed(&self, command: u16) {
        self.irq.set_intx_disabled((command & PCI_COMMAND_INTX_DISABLE) != 0);
    }

    fn reset(&self) {
        self.full_device_reset();
    }
}

// ---------------------------------------------------------------------------
// Per-I/O-SQ Dedicated Worker Thread & NVM I/O Command Execution
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn io_sq_worker(
    sqid: u16,
    base_gpa: u64,
    size: u16,
    page_size: u64,
    wake: Arc<SqWake>,
    cq: Arc<CompletionQueue>,
    backend: Arc<dyn BlockBackend>,
    mem: Arc<GuestMemory>,
    irq: Arc<IrqCoordinator>,
    rd_bytes: Arc<AtomicU64>,
    wr_bytes: Arc<AtomicU64>,
) {
    let mut head = 0u16;
    let mut scratch = IoScratch::new();

    while let Some(mut tail) = wake.wait_for_work(head) {
        let mut posted_any = false;
        let mut batch = 0u32;

        while head != tail {
            if wake.is_stopped() {
                break;
            }
            let Some(cmd) = read_nvme_cmd(&mem, base_gpa, head) else {
                break;
            };
            head = (head + 1) % size;

            let (dw0, status) = execute_io_cmd(
                &cmd,
                page_size,
                backend.as_ref(),
                &mem,
                &rd_bytes,
                &wr_bytes,
                &mut scratch,
            );

            let nearly_full = match cq.post_cqe_io_no_irq(
                &mem,
                CqePayload { sq_head: head, sq_id: sqid, cid: cmd.cid, dw0, status },
                &irq,
                &wake.stop,
            ) {
                PostCqeOutcome::Closed => break,
                PostCqeOutcome::Posted { nearly_full } => nearly_full,
            };
            posted_any = true;
            batch += 1;

            tail = wake.tail.load(Ordering::Acquire);
            if batch >= 32 || nearly_full {
                cq.notify_irq(&irq);
                posted_any = false;
                batch = 0;
            }
        }

        if posted_any {
            cq.notify_irq(&irq);
        }
    }
}

fn execute_io_cmd(
    cmd: &NvmeCmd,
    page_size: u64,
    backend: &dyn BlockBackend,
    mem: &GuestMemory,
    rd_bytes: &AtomicU64,
    wr_bytes: &AtomicU64,
    scratch: &mut IoScratch,
) -> (u32, u16) {
    match cmd.opcode {
        IO_FLUSH => {
            if cmd.nsid != NVME_NSID_PRIMARY && cmd.nsid != NVME_NSID_BROADCAST {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            match backend.flush() {
                Ok(()) => (0, NVME_SUCCESS),
                Err(_) => (0, NVME_WRITE_FAULT | NVME_DNR),
            }
        }
        IO_READ => {
            if cmd.nsid != NVME_NSID_PRIMARY {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            let (offset, byte_len) = match decode_lba_range(cmd, backend.capacity_bytes()) {
                Ok(v) => v,
                Err(st) => return (0, st),
            };
            if let Err(st) = walk_prp_into(
                mem,
                page_size,
                cmd.prp1,
                cmd.prp2,
                byte_len,
                &mut scratch.slices,
                &mut scratch.raw_list,
            ) {
                return (0, st);
            }
            // SAFETY: every `(ptr, len)` slice was bounds-checked against `GuestMemory`.
            match unsafe { backend.readv(offset, &mut scratch.slices) } {
                Ok(()) => {
                    rd_bytes.fetch_add(byte_len as u64, Ordering::Relaxed);
                    (0, NVME_SUCCESS)
                }
                Err(_) => (0, NVME_UNRECOVERED_READ | NVME_DNR),
            }
        }
        IO_WRITE => {
            if cmd.nsid != NVME_NSID_PRIMARY {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            if backend.read_only() {
                return (0, NVME_WRITE_TO_RO | NVME_DNR);
            }
            let (offset, byte_len) = match decode_lba_range(cmd, backend.capacity_bytes()) {
                Ok(v) => v,
                Err(st) => return (0, st),
            };
            if let Err(st) = walk_prp_into(
                mem,
                page_size,
                cmd.prp1,
                cmd.prp2,
                byte_len,
                &mut scratch.slices,
                &mut scratch.raw_list,
            ) {
                return (0, st);
            }
            scratch.const_slices.clear();
            scratch
                .const_slices
                .extend(scratch.slices.iter().map(|&(p, l)| (p.cast_const(), l)));
            // SAFETY: every `(ptr, len)` slice was bounds-checked against `GuestMemory`.
            match unsafe { backend.writev(offset, &scratch.const_slices) } {
                Ok(()) => {
                    let fua = (cmd.dw12 & (1 << 30)) != 0;
                    if fua && backend.flush().is_err() {
                        return (0, NVME_WRITE_FAULT | NVME_DNR);
                    }
                    wr_bytes.fetch_add(byte_len as u64, Ordering::Relaxed);
                    (0, NVME_SUCCESS)
                }
                Err(_) => (0, NVME_WRITE_FAULT | NVME_DNR),
            }
        }
        IO_WRITE_ZEROES => {
            if cmd.nsid != NVME_NSID_PRIMARY {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            if backend.read_only() {
                return (0, NVME_WRITE_TO_RO | NVME_DNR);
            }
            let (offset, byte_len) = match decode_lba_range(cmd, backend.capacity_bytes()) {
                Ok(v) => v,
                Err(st) => return (0, st),
            };
            let deac = (cmd.dw12 & (1 << 25)) != 0;
            let fua = (cmd.dw12 & (1 << 30)) != 0;
            match backend.write_zeroes(offset, byte_len as u64, deac) {
                Ok(()) => {
                    if fua && backend.flush().is_err() {
                        return (0, NVME_WRITE_FAULT | NVME_DNR);
                    }
                    (0, NVME_SUCCESS)
                }
                Err(_) => (0, NVME_WRITE_FAULT | NVME_DNR),
            }
        }
        IO_DATASET_MANAGEMENT => {
            if cmd.nsid != NVME_NSID_PRIMARY {
                return (0, NVME_INVALID_NSID | NVME_DNR);
            }
            let nr = ((cmd.dw10 & 0xff) as usize) + 1;
            let deallocate = (cmd.dw11 & (1 << 2)) != 0;
            if !deallocate {
                return (0, NVME_SUCCESS);
            }
            if backend.read_only() {
                return (0, NVME_WRITE_TO_RO | NVME_DNR);
            }
            let mut buf = vec![0u8; nr * 16];
            if let Err(st) = prp_copy_from_guest(mem, page_size, cmd.prp1, cmd.prp2, &mut buf) {
                return (0, st);
            }
            let total_sectors = backend.capacity_bytes() / NVME_SECTOR_SIZE;
            for chunk in buf.as_chunks::<16>().0 {
                let _cattr = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
                let nlb = u64::from(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
                let slba = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
                if nlb == 0 {
                    continue;
                }
                if slba.checked_add(nlb).is_none_or(|end| end > total_sectors) {
                    continue;
                }
                let Some(offset) = slba.checked_mul(NVME_SECTOR_SIZE) else {
                    continue;
                };
                let Some(len) = nlb.checked_mul(NVME_SECTOR_SIZE) else {
                    continue;
                };
                if backend.discard(offset, len).is_err() {
                    return (0, NVME_WRITE_FAULT | NVME_DNR);
                }
            }
            (0, NVME_SUCCESS)
        }
        _ => (0, NVME_INVALID_OPCODE | NVME_DNR),
    }
}

fn decode_lba_range(cmd: &NvmeCmd, capacity_bytes: u64) -> Result<(u64, usize), u16> {
    let total_sectors = capacity_bytes / NVME_SECTOR_SIZE;
    let slba = (u64::from(cmd.dw11) << 32) | u64::from(cmd.dw10);
    let nlb = u64::from(cmd.dw12 & 0xffff) + 1;
    if slba.checked_add(nlb).is_none_or(|end| end > total_sectors) {
        return Err(NVME_LBA_RANGE | NVME_DNR);
    }
    let offset = slba.checked_mul(NVME_SECTOR_SIZE).ok_or(NVME_LBA_RANGE | NVME_DNR)?;
    let byte_len_u64 = nlb.checked_mul(NVME_SECTOR_SIZE).ok_or(NVME_LBA_RANGE | NVME_DNR)?;
    let byte_len = usize::try_from(byte_len_u64).map_err(|_| NVME_INVALID_FIELD | NVME_DNR)?;
    Ok((offset, byte_len))
}

// ---------------------------------------------------------------------------
// Utility Helpers
// ---------------------------------------------------------------------------

fn join_workers(handles: Vec<JoinHandle<()>>) {
    for h in handles {
        let _ = h.join();
    }
}

fn write_ascii_padded(dst: &mut [u8], s: &str) {
    dst.fill(b' ');
    let bytes = s.as_bytes();
    let n = bytes.len().min(dst.len());
    dst[..n].copy_from_slice(&bytes[..n]);
}

fn copy_log_slice(src: &[u8], lpo: u64, dst: &mut [u8]) {
    let Ok(off) = usize::try_from(lpo) else {
        return;
    };
    if off >= src.len() {
        return;
    }
    let avail = (src.len() - off).min(dst.len());
    dst[..avail].copy_from_slice(&src[off..off + avail]);
}

fn derive_ns_uuid(serial: &str) -> [u8; 16] {
    fn fnv1a_64(mut h: u64, data: &[u8]) -> u64 {
        for &b in data {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }
    let hi = fnv1a_64(0xcbf2_9ce4_8422_2325, b"guesthouse-nvme-ns1-hi:");
    let hi = fnv1a_64(hi, serial.as_bytes());
    let lo = fnv1a_64(0x8422_2325_cbf2_9ce4, b"guesthouse-nvme-ns1-lo:");
    let lo = fnv1a_64(lo, serial.as_bytes());

    let mut uuid = [0u8; 16];
    uuid[0..8].copy_from_slice(&hi.to_be_bytes());
    uuid[8..16].copy_from_slice(&lo.to_be_bytes());
    // RFC 4122 v5 version & variant bits.
    uuid[6] = (uuid[6] & 0x0f) | 0x50;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    uuid
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::gic::{FakeIrqSink, IrqEvent};
    use crate::layout::{GICM_DOORBELL_IPA, HOST_PAGE_SIZE, MSI_INTID_BASE, RAM_BASE};
    use crate::pci::bus::{PCI_COMMAND_MASTER, PCI_COMMAND_MEMORY, PciBus};
    use crate::pci::ecam::PciEcamDevice;
    use crate::virtio::blk::{BlockFlushMode, FileBlockBackend};

    const DISK_SIZE: u64 = 4 * 1024 * 1024; // 4 MiB temp raw disk
    const MEM_SIZE: usize = 8 * 1024 * 1024; // 8 MiB guest RAM

    // Guest RAM layout inside RAM_BASE..RAM_BASE+MEM_SIZE (4 KiB aligned).
    const ASQ_GPA: u64 = RAM_BASE + 0x0001_0000;
    const ACQ_GPA: u64 = RAM_BASE + 0x0002_0000;
    const IO_SQ1_GPA: u64 = RAM_BASE + 0x0003_0000;
    const IO_CQ1_GPA: u64 = RAM_BASE + 0x0004_0000;
    const IO_SQ2_GPA: u64 = RAM_BASE + 0x0005_0000;
    const IO_CQ2_GPA: u64 = RAM_BASE + 0x0006_0000;
    const IDENT_BUF_GPA: u64 = RAM_BASE + 0x0008_0000;
    const PRP_LIST1_GPA: u64 = RAM_BASE + 0x0009_0000;
    const PRP_LIST2_GPA: u64 = RAM_BASE + 0x000A_0000;
    const DSM_BUF_GPA: u64 = RAM_BASE + 0x000B_0000;
    const WR_DATA_BASE: u64 = RAM_BASE + 0x0010_0000;
    const RD_DATA_BASE: u64 = RAM_BASE + 0x0030_0000;

    struct NvmeTestHarness {
        _dir: tempfile::TempDir,
        bus: Arc<PciBus>,
        nvme: Arc<NvmePci>,
        mem: Arc<GuestMemory>,
        irq: Arc<FakeIrqSink>,
        bdf: PciBdf,
        bar0_ipa: u64,
        bar2_ipa: u64,
        asq_tail: u16,
        acq_head: u16,
        acq_phase: u16,
        asq_size: u16,
        acq_size: u16,
        next_cid: u16,
    }

    impl NvmeTestHarness {
        fn new(max_io_queues: u16) -> Self {
            let dir = tempfile::tempdir_in("/tmp").unwrap();
            let disk_path = dir.path().join("nvme-test.raw");
            let file = std::fs::File::create(&disk_path).unwrap();
            file.set_len(DISK_SIZE).unwrap();
            drop(file);

            let backend = Arc::new(
                FileBlockBackend::open(
                    &disk_path,
                    "GH-TEST-001".to_string(),
                    BlockFlushMode::Barrier,
                    false,
                    false,
                )
                .unwrap(),
            );
            let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, MEM_SIZE).unwrap());
            let irq = Arc::new(FakeIrqSink::new());
            let bdf = PciBdf::new(0, 3, 0);
            let intx_intid = INTID_PCIE_INTA + (u32::from(bdf.dev) % 4);
            let nvme = Arc::new(NvmePci::new(
                NvmePciConfig {
                    bdf,
                    serial: "GH-TEST-001".to_string(),
                    max_io_queues,
                    intx_intid,
                },
                backend,
                Arc::clone(&mem),
                Arc::clone(&irq) as Arc<dyn IrqSink>,
            ));

            let bus = Arc::new(PciBus::new());
            bus.add_device(Arc::clone(&nvme) as Arc<dyn PciDevice>).unwrap();
            let ecam = bus.ecam_device();
            ecam.write(
                PciEcamDevice::encode_offset(bdf, 0x04),
                2,
                u64::from(PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER),
            );
            let bar0_ipa = bus.mapped_bar_ipa(bdf, 0).expect("BAR 0 mapped");
            let bar2_ipa = bus.mapped_bar_ipa(bdf, 2).expect("BAR 2 mapped");

            Self {
                _dir: dir,
                bus,
                nvme,
                mem,
                irq,
                bdf,
                bar0_ipa,
                bar2_ipa,
                asq_tail: 0,
                acq_head: 0,
                acq_phase: 1,
                asq_size: 32,
                acq_size: 32,
                next_cid: 1,
            }
        }

        fn reg_read(&self, off: u64, size: usize) -> u64 {
            self.bus.mmio_read(self.bar0_ipa + off, size)
        }

        fn reg_write(&self, off: u64, size: usize, val: u64) {
            self.bus.mmio_write(self.bar0_ipa + off, size, val);
        }

        fn bar2_write(&self, off: u64, size: usize, val: u64) {
            self.bus.mmio_write(self.bar2_ipa + off, size, val);
        }

        fn enable_controller(&mut self, mps: u32) {
            self.asq_tail = 0;
            self.acq_head = 0;
            self.acq_phase = 1;
            let aqa = (u32::from(self.acq_size - 1) << 16) | u32::from(self.asq_size - 1);
            self.reg_write(REG_AQA, 4, u64::from(aqa));
            // Exercise split 32-bit writes on ASQ and 64-bit write on ACQ.
            self.reg_write(REG_ASQ, 4, ASQ_GPA & 0xffff_ffff);
            self.reg_write(REG_ASQ_HI, 4, ASQ_GPA >> 32);
            self.reg_write(REG_ACQ, 8, ACQ_GPA);

            let cc = CC_EN | (mps << CC_MPS_SHIFT) | (6 << CC_IOSQES_SHIFT) | (4 << CC_IOCQES_SHIFT);
            self.reg_write(REG_CC, 4, u64::from(cc));
            assert_eq!(self.reg_read(REG_CSTS, 4), u64::from(CSTS_RDY));
        }

        fn enable_msix(&self, vectors: &[(u16, u32)]) {
            for &(vec_idx, intid) in vectors {
                let off = u64::from(vec_idx) * 16;
                self.bar2_write(off, 8, GICM_DOORBELL_IPA);
                self.bar2_write(off + 8, 4, u64::from(intid));
                self.bar2_write(off + 12, 4, 0); // unmask
            }
            let ecam = self.bus.ecam_device();
            ecam.write(PciEcamDevice::encode_offset(self.bdf, CAP_MSIX_OFF + 2), 2, 1 << 15);
        }

        #[allow(clippy::too_many_arguments)]
        fn write_sqe(
            &self,
            sq_gpa: u64,
            slot: u16,
            opcode: u8,
            cid: u16,
            nsid: u32,
            prp1: u64,
            prp2: u64,
            dw10: u32,
            dw11: u32,
            dw12: u32,
            dw13: u32,
        ) {
            let mut raw = [0u8; 64];
            let dw0 = (u32::from(cid) << 16) | u32::from(opcode);
            raw[0..4].copy_from_slice(&dw0.to_le_bytes());
            raw[4..8].copy_from_slice(&nsid.to_le_bytes());
            raw[24..32].copy_from_slice(&prp1.to_le_bytes());
            raw[32..40].copy_from_slice(&prp2.to_le_bytes());
            raw[40..44].copy_from_slice(&dw10.to_le_bytes());
            raw[44..48].copy_from_slice(&dw11.to_le_bytes());
            raw[48..52].copy_from_slice(&dw12.to_le_bytes());
            raw[52..56].copy_from_slice(&dw13.to_le_bytes());
            self.mem.write_bytes(sq_gpa + u64::from(slot) * 64, &raw).unwrap();
        }

        fn reap_admin_cqe(&mut self) -> (u16, u32, u16) {
            let mut head = self.acq_head;
            let mut phase = self.acq_phase;
            let res = self.reap_cqe(ACQ_GPA, 0, &mut head, &mut phase, self.acq_size);
            self.acq_head = head;
            self.acq_phase = phase;
            self.reg_write(REG_DOORBELL_BASE + 4, 4, u64::from(self.acq_head));
            res
        }

        #[allow(clippy::too_many_arguments)]
        fn submit_admin(
            &mut self,
            opcode: u8,
            nsid: u32,
            prp1: u64,
            prp2: u64,
            dw10: u32,
            dw11: u32,
            dw12: u32,
            dw13: u32,
        ) -> (u32, u16) {
            let cid = self.next_cid;
            self.next_cid = self.next_cid.wrapping_add(1);
            let slot = self.asq_tail;
            self.write_sqe(ASQ_GPA, slot, opcode, cid, nsid, prp1, prp2, dw10, dw11, dw12, dw13);
            self.asq_tail = (self.asq_tail + 1) % self.asq_size;
            self.reg_write(REG_DOORBELL_BASE, 4, u64::from(self.asq_tail));

            let (cqe_cid, dw0, status) = self.reap_admin_cqe();
            assert_eq!(cqe_cid, cid);
            (dw0, status)
        }

        fn reap_cqe(
            &self,
            cq_gpa: u64,
            cqid: u16,
            head: &mut u16,
            phase: &mut u16,
            size: u16,
        ) -> (u16, u32, u16) {
            let deadline = Instant::now() + Duration::from_secs(5);
            let entry_gpa = cq_gpa + u64::from(*head) * 16;
            loop {
                fence(Ordering::Acquire);
                let dw3 = self.mem.read_u32_le(entry_gpa + 12).unwrap();
                let status_phase = (dw3 >> 16) as u16;
                if (status_phase & 1) == *phase {
                    let dw0 = self.mem.read_u32_le(entry_gpa).unwrap();
                    let cid = (dw3 & 0xffff) as u16;
                    let status = status_phase >> 1;
                    *head += 1;
                    if *head >= size {
                        *head = 0;
                        *phase ^= 1;
                    }
                    if cqid > 0 {
                        let db_off = REG_DOORBELL_BASE + 4 * (2 * u64::from(cqid) + 1);
                        self.reg_write(db_off, 4, u64::from(*head));
                    }
                    return (cid, dw0, status);
                }
                assert!(Instant::now() < deadline, "timed out waiting for CQE on CQ {cqid}");
                thread::sleep(Duration::from_micros(50));
            }
        }
    }

    #[test]
    fn pci_config_caps_register_access_reset_and_shutdown() {
        let mut h = NvmeTestHarness::new(4);
        let ecam = h.bus.ecam_device();

        // Verify PCI identity & class code.
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x00), 4), 0x0010_1b36);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x08), 4), 0x0108_0202);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x2c), 4), 0x1100_1af4);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x3c), 2), 0x0100); // Pin=1, Line=0

        // Walk capability chain: 0x40 (PM 0x01) -> 0x50 (PCIe 0x10) -> 0x90 (MSI-X 0x11) -> 0x00.
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x34), 1), 0x40);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x40), 2), 0x5001);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x50), 2), 0x9010);
        // Root Complex Integrated Endpoint (type 0x9, cap v2) on bus 0 (required by Windows pci.sys).
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x52), 2), u64::from(PCI_EXP_FLAGS_V2_RC_END));
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x90), 2), 0x0011);
        // MSI-X table size = 15 (16 vectors), BAR 2 offset 0, PBA BAR 2 offset 0x2000.
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x92), 2), 15);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x94), 4), 0x0000_0002);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x98), 4), 0x0000_2002);

        // Verify 64-bit and split 32-bit reads of CAP and VS.
        let cap64 = h.reg_read(REG_CAP, 8);
        let cap_lo = h.reg_read(REG_CAP, 4);
        let cap_hi = h.reg_read(REG_CAP + 4, 4);
        assert_eq!(cap64, (cap_hi << 32) | cap_lo);
        assert_eq!(cap64, NVME_CAP_VALUE);
        assert_eq!(h.reg_read(REG_VS, 4), u64::from(NVME_SPEC_VER_1_4));

        // Verify INTMS / INTMC W1S and W1C behavior.
        h.reg_write(REG_INTMS, 4, 0x5);
        assert_eq!(h.reg_read(REG_INTMS, 4), 0x5);
        assert_eq!(h.reg_read(REG_INTMC, 4), 0x5);
        h.reg_write(REG_INTMC, 4, 0x1);
        assert_eq!(h.reg_read(REG_INTMS, 4), 0x4);
        h.reg_write(REG_INTMC, 4, 0x4);
        assert_eq!(h.reg_read(REG_INTMS, 4), 0);

        // Enable controller, check CSTS.RDY = 1, test split ASQ readback.
        h.enable_controller(0);
        assert_eq!(h.reg_read(REG_ASQ, 8), ASQ_GPA);
        assert_eq!(h.reg_read(REG_ASQ, 4), ASQ_GPA & 0xffff_ffff);
        assert_eq!(h.reg_read(REG_ASQ_HI, 4), ASQ_GPA >> 32);
        assert_eq!(h.reg_read(REG_ACQ, 8), ACQ_GPA);

        // Shutdown notification (CC.SHN = 1) flushes and sets CSTS.SHST = 2.
        let cc_shn = h.reg_read(REG_CC, 4) | (1 << CC_SHN_SHIFT);
        h.reg_write(REG_CC, 4, cc_shn);
        assert_eq!(h.reg_read(REG_CSTS, 4), u64::from(CSTS_RDY | CSTS_SHST_COMPLETE));

        // Controller reset (CC.EN 1 -> 0) clears CSTS.RDY while preserving ASQ/ACQ/AQA.
        h.reg_write(REG_CC, 4, 0);
        assert_eq!(h.reg_read(REG_CSTS, 4), 0);
        assert_eq!(h.reg_read(REG_ASQ, 8), ASQ_GPA);
        assert_eq!(h.reg_read(REG_ACQ, 8), ACQ_GPA);

        // Re-enable works cleanly after controller reset.
        h.enable_controller(0);
        assert_eq!(h.reg_read(REG_CSTS, 4), u64::from(CSTS_RDY));
        h.nvme.sync().unwrap();
        h.nvme.shutdown();
    }

    #[test]
    fn admin_identify_features_log_aer_and_intx_vs_msix_delivery() {
        let mut h = NvmeTestHarness::new(4);
        let expected_spi = INTID_PCIE_INTA + (u32::from(h.bdf.dev) % 4);
        h.enable_controller(0);

        // 1. Admin IDENTIFY Controller (CNS = 0x01) under legacy INTx!
        let (_, st) = h.submit_admin(ADM_IDENTIFY, 0, IDENT_BUF_GPA, 0, u32::from(CNS_IDENTIFY_CTRL), 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);

        // Verify legacy INTx asserted on CQE post and deasserted when Admin CQ head caught up.
        assert_eq!(
            h.irq.take_events(),
            vec![
                IrqEvent::Spi { intid: expected_spi, level: true },
                IrqEvent::Spi { intid: expected_spi, level: false },
            ]
        );

        let mut id_ctrl = [0u8; 4096];
        h.mem.read_bytes(IDENT_BUF_GPA, &mut id_ctrl).unwrap();
        assert_eq!(u16::from_le_bytes(id_ctrl[0..2].try_into().unwrap()), PCI_VENDOR_REDHAT);
        assert_eq!(u16::from_le_bytes(id_ctrl[2..4].try_into().unwrap()), PCI_SUBSYS_VENDOR_VIRTIO);
        assert_eq!(&id_ctrl[4..15], b"GH-TEST-001");
        assert_eq!(&id_ctrl[24..39], b"Guesthouse NVMe");
        assert_eq!(&id_ctrl[64..72], b"1.4.0   ");
        assert_eq!(id_ctrl[77], NVME_MDTS);
        assert_eq!(u32::from_le_bytes(id_ctrl[80..84].try_into().unwrap()), NVME_SPEC_VER_1_4);
        assert_eq!(id_ctrl[512], 0x66);
        assert_eq!(id_ctrl[513], 0x44);
        assert_eq!(u32::from_le_bytes(id_ctrl[516..520].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(id_ctrl[520..522].try_into().unwrap()), (1 << 2) | (1 << 3));
        assert_eq!(id_ctrl[525], 1);
        assert!(id_ctrl[768..].starts_with(b"nqn.2026-12.com.guesthouse:nvme-0\0"));

        // 2. Verify INTMS masking suppresses legacy INTx until INTMC clears it.
        h.reg_write(REG_INTMS, 4, 1);
        let (_, st) = h.submit_admin(ADM_IDENTIFY, 1, IDENT_BUF_GPA, 0, u32::from(CNS_IDENTIFY_NS), 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        assert!(h.irq.take_events().is_empty());
        h.reg_write(REG_INTMC, 4, 1);

        let mut id_ns = [0u8; 4096];
        h.mem.read_bytes(IDENT_BUF_GPA, &mut id_ns).unwrap();
        let expected_sectors = DISK_SIZE / NVME_SECTOR_SIZE;
        assert_eq!(u64::from_le_bytes(id_ns[0..8].try_into().unwrap()), expected_sectors);
        assert_eq!(u64::from_le_bytes(id_ns[8..16].try_into().unwrap()), expected_sectors);
        assert_eq!(u64::from_le_bytes(id_ns[16..24].try_into().unwrap()), expected_sectors);
        assert_eq!(u32::from_le_bytes(id_ns[128..132].try_into().unwrap()), 9 << 16);

        // Invalid NSID returns NVME_INVALID_NSID | NVME_DNR.
        let (_, st) = h.submit_admin(ADM_IDENTIFY, 2, IDENT_BUF_GPA, 0, u32::from(CNS_IDENTIFY_NS), 0, 0, 0);
        assert_eq!(st, NVME_INVALID_NSID | NVME_DNR);
        let _ = h.irq.take_events();

        // 3. Active NS list (CNS = 0x02) & NS Identification Descriptors (CNS = 0x03).
        let (_, st) = h.submit_admin(ADM_IDENTIFY, 0, IDENT_BUF_GPA, 0, u32::from(CNS_ACTIVE_NS_LIST), 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(h.mem.read_u32_le(IDENT_BUF_GPA), Some(1));
        assert_eq!(h.mem.read_u32_le(IDENT_BUF_GPA + 4), Some(0));

        let (_, st) = h.submit_admin(ADM_IDENTIFY, 1, IDENT_BUF_GPA, 0, u32::from(CNS_NS_DESCR_LIST), 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        let mut descr = [0u8; 24];
        h.mem.read_bytes(IDENT_BUF_GPA, &mut descr).unwrap();
        assert_eq!(descr[0], 0x03); // UUID type
        assert_eq!(descr[1], 16);
        assert_eq!(&descr[4..20], &derive_ns_uuid("GH-TEST-001"));
        let _ = h.irq.take_events();

        // 4. SET_FEATURES / GET_FEATURES (Number of Queues + VWC + Async Event Config).
        let (dw0, st) = h.submit_admin(
            ADM_SET_FEATURES,
            0,
            0,
            0,
            u32::from(FID_NUMBER_OF_QUEUES),
            (7 << 16) | 7,
            0,
            0,
        );
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(dw0, (3 << 16) | 3); // 4 queues -> 0-based 3

        let (dw0, st) = h.submit_admin(ADM_GET_FEATURES, 0, 0, 0, u32::from(FID_NUMBER_OF_QUEUES), 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(dw0, (3 << 16) | 3);

        let (dw0, st) = h.submit_admin(ADM_GET_FEATURES, 0, 0, 0, u32::from(FID_VOLATILE_WRITE_CACHE), 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(dw0, 1);

        // 5. GET_LOG_PAGE for Error (0x01), SMART (0x02), FW Slot (0x03).
        for lid in [LID_ERROR_INFO, LID_SMART_HEALTH, LID_FW_SLOT_INFO] {
            let dw10 = u32::from(lid) | ((128 - 1) << 16); // 512 bytes = 128 dwords
            let (_, st) = h.submit_admin(ADM_GET_LOG_PAGE, NVME_NSID_BROADCAST, IDENT_BUF_GPA, 0, dw10, 0, 0, 0);
            assert_eq!(st, NVME_SUCCESS);
        }

        // 6. ASYNC_EVENT_REQUEST must stay parked without completing until aborted (or >4 exceeds AERL).
        let _ = h.irq.take_events();
        let aer_cid = h.next_cid;
        h.next_cid += 1;
        let slot = h.asq_tail;
        h.write_sqe(ASQ_GPA, slot, ADM_ASYNC_EVENT_REQ, aer_cid, 0, 0, 0, 0, 0, 0, 0);
        h.asq_tail = (h.asq_tail + 1) % h.asq_size;
        h.reg_write(REG_DOORBELL_BASE, 4, u64::from(h.asq_tail));
        // No CQE posted and no IRQ fired!
        assert!(h.irq.take_events().is_empty());
        let dw3 = h.mem.read_u32_le(ACQ_GPA + u64::from(h.acq_head) * 16 + 12).unwrap();
        assert_ne!((dw3 >> 16) as u16 & 1, h.acq_phase);

        // Switch to MSI-X and verify vector 0 delivers Admin completions lock-free!
        h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1), (2, MSI_INTID_BASE + 2)]);
        let _ = h.irq.take_events();

        // Create I/O CQ 1 (vector 1) and I/O SQ 1.
        let dw10 = 1u32 | (63u32 << 16); // qid=1, 64 entries
        let dw11 = 0x3u32 | (1u32 << 16); // PC=1, IEN=1, IV=1
        let (_, st) = h.submit_admin(ADM_CREATE_IO_CQ, 0, IO_CQ1_GPA, 0, dw10, dw11, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(
            h.irq.take_events(),
            vec![IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid: MSI_INTID_BASE }]
        );

        let dw11_sq = 0x1u32 | (1u32 << 16); // PC=1, CQID=1
        let (_, st) = h.submit_admin(ADM_CREATE_IO_SQ, 0, IO_SQ1_GPA, 0, dw10, dw11_sq, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        let _ = h.irq.take_events();

        // Issue a FLUSH on SQ 1 and verify MSI-X vector 1 (MSI_INTID_BASE + 1) fires!
        h.write_sqe(IO_SQ1_GPA, 0, IO_FLUSH, 0x42, 1, 0, 0, 0, 0, 0, 0);
        h.reg_write(REG_DOORBELL_BASE + 8, 4, 1); // SQ1 tail = 1
        let mut cq1_head = 0u16;
        let mut cq1_phase = 1u16;
        let (cid, _, st) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 64);
        assert_eq!(cid, 0x42);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(
            h.irq.take_events(),
            vec![IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid: MSI_INTID_BASE + 1 }]
        );

        // Cleanly delete SQ 1 then CQ 1 (deleting CQ 1 while SQ 1 exists must fail).
        let (_, st) = h.submit_admin(ADM_DELETE_IO_CQ, 0, 0, 0, 1, 0, 0, 0);
        assert_eq!(st, NVME_INVALID_QUEUE_DEL | NVME_DNR);
        let (_, st) = h.submit_admin(ADM_DELETE_IO_SQ, 0, 0, 0, 1, 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        let (_, st) = h.submit_admin(ADM_DELETE_IO_CQ, 0, 0, 0, 1, 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);

        h.nvme.shutdown();
    }

    #[test]
    fn chained_prp_list_64k_and_256k_write_read_roundtrip_and_counters() {
        let mut h = NvmeTestHarness::new(4);
        h.enable_controller(0); // 4 KiB pages
        h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);

        // Create I/O CQ 1 and I/O SQ 1 (64 entries).
        let (_, st) = h.submit_admin(
            ADM_CREATE_IO_CQ,
            0,
            IO_CQ1_GPA,
            0,
            1 | (63 << 16),
            0x3 | (1 << 16),
            0,
            0,
        );
        assert_eq!(st, NVME_SUCCESS);
        let (_, st) = h.submit_admin(
            ADM_CREATE_IO_SQ,
            0,
            IO_SQ1_GPA,
            0,
            1 | (63 << 16),
            0x1 | (1 << 16),
            0,
            0,
        );
        assert_eq!(st, NVME_SUCCESS);

        let mut sq1_tail = 0u16;
        let mut cq1_head = 0u16;
        let mut cq1_phase = 1u16;

        // 1) 64 KiB (16 x 4 KiB pages) write + read using a single PRP list starting at an offset!
        let len_64k = 64 * 1024usize;
        let pat_64k: Vec<u8> = (0..len_64k).map(|i| ((i.wrapping_mul(37) ^ (i >> 8)) & 0xff) as u8).collect();
        // Place pages in non-contiguous reverse order to prove scatter-gather PRP walking!
        let mut wr_pages_64k = Vec::with_capacity(16);
        let mut rd_pages_64k = Vec::with_capacity(16);
        for p in 0..16u64 {
            let wr_gpa = WR_DATA_BASE + (15 - p) * 4096;
            let rd_gpa = RD_DATA_BASE + (15 - p) * 4096;
            h.mem.write_bytes(wr_gpa, &pat_64k[(p as usize) * 4096..(p as usize + 1) * 4096]).unwrap();
            wr_pages_64k.push(wr_gpa);
            rd_pages_64k.push(rd_gpa);
        }

        // Write PRP2 list starting at offset 0x0FF0 (last 2 slots of PRP_LIST1_GPA!) so it MUST chain
        // into PRP_LIST2_GPA after 1 entry — exercises chained PRP list even on 64 KiB!
        let prp2_offset_start = PRP_LIST1_GPA + 4096 - 16;
        h.mem.write_u64_le(prp2_offset_start, wr_pages_64k[1]).unwrap();
        h.mem.write_u64_le(prp2_offset_start + 8, PRP_LIST2_GPA).unwrap(); // chain pointer!
        for (idx, &gpa) in wr_pages_64k[2..].iter().enumerate() {
            h.mem.write_u64_le(PRP_LIST2_GPA + (idx as u64) * 8, gpa).unwrap();
        }

        let nlb_64k = (len_64k / 512) as u32 - 1;
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_WRITE, 101, 1, wr_pages_64k[0], prp2_offset_start, 0, 0, nlb_64k, 0);
        sq1_tail = (sq1_tail + 1) % 64;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        let (cid, _, st) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 64);
        assert_eq!(cid, 101);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(h.nvme.wr_bytes(), len_64k as u64);

        // Read back 64 KiB via chained PRP list.
        h.mem.write_u64_le(prp2_offset_start, rd_pages_64k[1]).unwrap();
        h.mem.write_u64_le(prp2_offset_start + 8, PRP_LIST2_GPA).unwrap();
        for (idx, &gpa) in rd_pages_64k[2..].iter().enumerate() {
            h.mem.write_u64_le(PRP_LIST2_GPA + (idx as u64) * 8, gpa).unwrap();
        }
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_READ, 102, 1, rd_pages_64k[0], prp2_offset_start, 0, 0, nlb_64k, 0);
        sq1_tail = (sq1_tail + 1) % 64;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        let (cid, _, st) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 64);
        assert_eq!(cid, 102);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(h.nvme.rd_bytes(), len_64k as u64);

        let mut got_64k = vec![0u8; len_64k];
        for (p, &gpa) in rd_pages_64k.iter().enumerate() {
            h.mem.read_bytes(gpa, &mut got_64k[p * 4096..(p + 1) * 4096]).unwrap();
        }
        assert_eq!(got_64k, pat_64k);

        // 2) 256 KiB (64 x 4 KiB pages) write + read with unaligned PRP1 (+512 bytes) and
        // multi-hop chained PRP list!
        let len_256k = 256 * 1024usize;
        let pat_256k: Vec<u8> = (0..len_256k).map(|i| ((i.wrapping_mul(131) ^ (i >> 5) ^ 0x5a) & 0xff) as u8).collect();
        // 256 KiB starting at +512 into page 0 spans 65 physical 4 KiB pages:
        // page 0 (3584 bytes) + pages 1..63 (63 * 4096 bytes) + page 64 (512 bytes).
        h.mem.write_bytes(WR_DATA_BASE + 512, &pat_256k).unwrap();

        // Place first 4 entries at the end of PRP_LIST1_GPA (3 data pages + 1 chain ptr),
        // remaining 61 entries in PRP_LIST2_GPA.
        let prp2_256k = PRP_LIST1_GPA + 4096 - 32; // 4 slots left in page
        h.mem.write_u64_le(prp2_256k, WR_DATA_BASE + 4096).unwrap();
        h.mem.write_u64_le(prp2_256k + 8, WR_DATA_BASE + 2 * 4096).unwrap();
        h.mem.write_u64_le(prp2_256k + 16, WR_DATA_BASE + 3 * 4096).unwrap();
        h.mem.write_u64_le(prp2_256k + 24, PRP_LIST2_GPA).unwrap(); // chain!
        for p in 4..65u64 {
            h.mem.write_u64_le(PRP_LIST2_GPA + (p - 4) * 8, WR_DATA_BASE + p * 4096).unwrap();
        }

        let slba_256k = 256u32; // sector 256 (128 KiB offset on disk)
        let nlb_256k = (len_256k / 512) as u32 - 1;
        h.write_sqe(
            IO_SQ1_GPA,
            sq1_tail,
            IO_WRITE,
            201,
            1,
            WR_DATA_BASE + 512,
            prp2_256k,
            slba_256k,
            0,
            nlb_256k,
            0,
        );
        sq1_tail = (sq1_tail + 1) % 64;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        let (cid, _, st) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 64);
        assert_eq!(cid, 201);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(h.nvme.wr_bytes(), (len_64k + len_256k) as u64);

        // Read back 256 KiB into RD_DATA_BASE + 512 via chained PRP list.
        h.mem.write_u64_le(prp2_256k, RD_DATA_BASE + 4096).unwrap();
        h.mem.write_u64_le(prp2_256k + 8, RD_DATA_BASE + 2 * 4096).unwrap();
        h.mem.write_u64_le(prp2_256k + 16, RD_DATA_BASE + 3 * 4096).unwrap();
        h.mem.write_u64_le(prp2_256k + 24, PRP_LIST2_GPA).unwrap();
        for p in 4..65u64 {
            h.mem.write_u64_le(PRP_LIST2_GPA + (p - 4) * 8, RD_DATA_BASE + p * 4096).unwrap();
        }

        h.write_sqe(
            IO_SQ1_GPA,
            sq1_tail,
            IO_READ,
            202,
            1,
            RD_DATA_BASE + 512,
            prp2_256k,
            slba_256k,
            0,
            nlb_256k,
            0,
        );
        sq1_tail = (sq1_tail + 1) % 64;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        let (cid, _, st) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 64);
        assert_eq!(cid, 202);
        assert_eq!(st, NVME_SUCCESS);
        assert_eq!(h.nvme.rd_bytes(), (len_64k + len_256k) as u64);

        let mut got_256k = vec![0u8; len_256k];
        h.mem.read_bytes(RD_DATA_BASE + 512, &mut got_256k).unwrap();
        assert_eq!(got_256k, pat_256k);

        h.nvme.shutdown();
    }

    #[test]
    fn flush_write_zeroes_dsm_trim_multiqueue_phase_wrap_and_clean_reset() {
        let mut h = NvmeTestHarness::new(4);
        h.enable_controller(0);
        h.enable_msix(&[
            (0, MSI_INTID_BASE),
            (1, MSI_INTID_BASE + 1),
            (2, MSI_INTID_BASE + 2),
        ]);

        // Create TWO I/O queue pairs (Q1 size 4 to exercise CQ phase bit wrap, Q2 size 16).
        let (_, st) = h.submit_admin(ADM_CREATE_IO_CQ, 0, IO_CQ1_GPA, 0, 1 | (3 << 16), 0x3 | (1 << 16), 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        let (_, st) = h.submit_admin(ADM_CREATE_IO_SQ, 0, IO_SQ1_GPA, 0, 1 | (3 << 16), 0x1 | (1 << 16), 0, 0);
        assert_eq!(st, NVME_SUCCESS);

        let (_, st) = h.submit_admin(ADM_CREATE_IO_CQ, 0, IO_CQ2_GPA, 0, 2 | (15 << 16), 0x3 | (2 << 16), 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        let (_, st) = h.submit_admin(ADM_CREATE_IO_SQ, 0, IO_SQ2_GPA, 0, 2 | (15 << 16), 0x1 | (2 << 16), 0, 0);
        assert_eq!(st, NVME_SUCCESS);

        let mut sq1_tail = 0u16;
        let mut cq1_head = 0u16;
        let mut cq1_phase = 1u16;
        let mut sq2_tail = 0u16;
        let mut cq2_head = 0u16;
        let mut cq2_phase = 1u16;

        // Fill 16 KiB (32 sectors) on disk at LBA 0 with 0xAB.
        let filled = vec![0xabu8; HOST_PAGE_SIZE];
        h.mem.write_bytes(WR_DATA_BASE, &filled).unwrap();
        let prp2 = PRP_LIST1_GPA;
        for p in 1..4u64 {
            h.mem.write_u64_le(prp2 + (p - 1) * 8, WR_DATA_BASE + p * 4096).unwrap();
        }
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_WRITE, 1, 1, WR_DATA_BASE, prp2, 0, 0, 31, 0);
        sq1_tail = (sq1_tail + 1) % 4;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 4).2, NVME_SUCCESS);

        // FLUSH on Q1.
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_FLUSH, 2, 1, 0, 0, 0, 0, 0, 0);
        sq1_tail = (sq1_tail + 1) % 4;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 4).2, NVME_SUCCESS);

        // WRITE_ZEROES on Q1 with DEAC bit set for sectors 0..8 (4 KiB).
        let dw12_wz = 7u32 | (1u32 << 25); // 8 sectors + DEAC
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_WRITE_ZEROES, 3, 1, 0, 0, 0, 0, dw12_wz, 0);
        sq1_tail = (sq1_tail + 1) % 4;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 4).2, NVME_SUCCESS);

        // DATASET_MANAGEMENT Deallocate (TRIM) on Q2 for sectors 8..16 (4 KiB aligned APFS block).
        let mut dsm = [0u8; 16];
        dsm[0..4].copy_from_slice(&0u32.to_le_bytes()); // cattr
        dsm[4..8].copy_from_slice(&8u32.to_le_bytes()); // nlb = 8 sectors (4 KiB)
        dsm[8..16].copy_from_slice(&8u64.to_le_bytes()); // slba = 8
        h.mem.write_bytes(DSM_BUF_GPA, &dsm).unwrap();
        h.write_sqe(IO_SQ2_GPA, sq2_tail, IO_DATASET_MANAGEMENT, 4, 1, DSM_BUF_GPA, 0, 0, 1 << 2, 0, 0);
        sq2_tail = (sq2_tail + 1) % 16;
        h.reg_write(REG_DOORBELL_BASE + 16, 4, u64::from(sq2_tail));
        assert_eq!(h.reap_cqe(IO_CQ2_GPA, 2, &mut cq2_head, &mut cq2_phase, 16).2, NVME_SUCCESS);

        // Read back all 16 KiB on Q1 (this also wraps CQ1 past entry 3 -> phase flips 1 -> 0!).
        for p in 1..4u64 {
            h.mem.write_u64_le(prp2 + (p - 1) * 8, RD_DATA_BASE + p * 4096).unwrap();
        }
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_READ, 5, 1, RD_DATA_BASE, prp2, 0, 0, 31, 0);
        sq1_tail = (sq1_tail + 1) % 4;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 4).2, NVME_SUCCESS);
        // Verify phase flipped to 0 after 4 completions on size-4 CQ1!
        assert_eq!(cq1_head, 0);
        assert_eq!(cq1_phase, 0);

        // One more FLUSH on Q1 to confirm phase=0 completions work properly!
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_FLUSH, 6, 1, 0, 0, 0, 0, 0, 0);
        sq1_tail = (sq1_tail + 1) % 4;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        let (cid, _, st) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 4);
        assert_eq!(cid, 6);
        assert_eq!(st, NVME_SUCCESS);

        let mut got = vec![0u8; HOST_PAGE_SIZE];
        h.mem.read_bytes(RD_DATA_BASE, &mut got).unwrap();
        // Sectors 0..8 (0..4096) zeroed by WRITE_ZEROES.
        assert!(got[0..4096].iter().all(|&b| b == 0));
        // Sectors 8..16 (4096..8192) punched by DSM Deallocate on APFS (zeros on APFS).
        #[cfg(target_os = "macos")]
        assert!(got[4096..8192].iter().all(|&b| b == 0));
        // Sectors 16..32 (8192..16384) remain untouched 0xAB.
        assert!(got[8192..16384].iter().all(|&b| b == 0xab));

        // Delete Q1 cleanly via Admin commands, leave Q2 running to verify CC.EN reset joins Q2!
        let (_, st) = h.submit_admin(ADM_DELETE_IO_SQ, 0, 0, 0, 1, 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        let (_, st) = h.submit_admin(ADM_DELETE_IO_CQ, 0, 0, 0, 1, 0, 0, 0);
        assert_eq!(st, NVME_SUCCESS);

        // Controller reset (CC.EN 1 -> 0) stops & joins Q2 worker thread with no leaks.
        h.reg_write(REG_CC, 4, 0);
        assert_eq!(h.reg_read(REG_CSTS, 4), 0);

        // PCI bus reset_all completes cleanly.
        h.bus.reset_all();
    }

    #[test]
    fn intx_command_disable_unmask_reassert_and_aer_abort_limit() {
        let mut h = NvmeTestHarness::new(4);
        let expected_spi = INTID_PCIE_INTA + (u32::from(h.bdf.dev) % 4);
        let ecam = h.bus.ecam_device();
        h.enable_controller(0);

        // Disable INTx via PCI_COMMAND_INTX_DISABLE before posting a completion.
        ecam.write(
            PciEcamDevice::encode_offset(h.bdf, 0x04),
            2,
            u64::from(PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER | PCI_COMMAND_INTX_DISABLE),
        );

        // Post IDENTIFY without ringing Admin CQ head yet!
        let cid = h.next_cid;
        h.next_cid += 1;
        h.write_sqe(ASQ_GPA, h.asq_tail, ADM_IDENTIFY, cid, 0, IDENT_BUF_GPA, 0, u32::from(CNS_IDENTIFY_CTRL), 0, 0, 0);
        h.asq_tail = (h.asq_tail + 1) % h.asq_size;
        h.reg_write(REG_DOORBELL_BASE, 4, u64::from(h.asq_tail));

        // INTx is suppressed by PCI_COMMAND_INTX_DISABLE, yet PCI Status Interrupt Status bit is set!
        assert!(h.irq.take_events().is_empty());
        let pci_status = ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x06), 2) as u16;
        assert_ne!(pci_status & PCI_STATUS_INTERRUPT, 0);

        // Clearing PCI_COMMAND_INTX_DISABLE immediately asserts INTx because Admin CQ has pending CQE!
        ecam.write(
            PciEcamDevice::encode_offset(h.bdf, 0x04),
            2,
            u64::from(PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER),
        );
        assert_eq!(h.irq.take_events(), vec![IrqEvent::Spi { intid: expected_spi, level: true }]);

        // Reap Admin CQ entry -> deasserts INTx and clears PCI Status Interrupt Status!
        h.acq_head += 1;
        h.reg_write(REG_DOORBELL_BASE + 4, 4, u64::from(h.acq_head));
        assert_eq!(h.irq.take_events(), vec![IrqEvent::Spi { intid: expected_spi, level: false }]);
        let pci_status = ecam.read(PciEcamDevice::encode_offset(h.bdf, 0x06), 2) as u16;
        assert_eq!(pci_status & PCI_STATUS_INTERRUPT, 0);

        // Submit 4 AERs (all parked), then 5th AER must immediately fail with AER_LIMIT_EXCEEDED!
        let first_aer_cid = h.next_cid;
        for _ in 0..4 {
            let aer_cid = h.next_cid;
            h.next_cid += 1;
            h.write_sqe(ASQ_GPA, h.asq_tail, ADM_ASYNC_EVENT_REQ, aer_cid, 0, 0, 0, 0, 0, 0, 0);
            h.asq_tail = (h.asq_tail + 1) % h.asq_size;
        }
        h.reg_write(REG_DOORBELL_BASE, 4, u64::from(h.asq_tail));
        assert!(h.irq.take_events().is_empty());

        let (_, st) = h.submit_admin(ADM_ASYNC_EVENT_REQ, 0, 0, 0, 0, 0, 0, 0);
        assert_eq!(st, NVME_AER_LIMIT_EXCEEDED | NVME_DNR);

        // ABORT the first parked AER -> emits aborted AER CQE + ABORT CQE (DW0 = 0)!
        let abort_cid = h.next_cid;
        h.next_cid += 1;
        let dw10 = u32::from(first_aer_cid) << 16; // sqid = 0, cid = first_aer_cid
        h.write_sqe(ASQ_GPA, h.asq_tail, ADM_ABORT, abort_cid, 0, 0, 0, dw10, 0, 0, 0);
        h.asq_tail = (h.asq_tail + 1) % h.asq_size;
        h.reg_write(REG_DOORBELL_BASE, 4, u64::from(h.asq_tail));

        let (c1, _, st1) = h.reap_admin_cqe();
        let (c2, dw0_2, st2) = h.reap_admin_cqe();
        assert_eq!((c1, st1), (first_aer_cid, NVME_CMD_ABORT_REQ));
        assert_eq!((c2, dw0_2, st2), (abort_cid, 0, NVME_SUCCESS));

        // ABORT of an unknown CID returns SUCCESS with DW0 = 1 (not aborted).
        let (dw0, st) = h.submit_admin(ADM_ABORT, 0, 0, 0, 0x9999u32 << 16, 0, 0, 0);
        assert_eq!((dw0, st), (1, NVME_SUCCESS));

        h.nvme.shutdown();
    }

    #[test]
    fn page_size_16k_mps2_and_error_handling_bounds_prp_and_readonly() {
        // 1) Test CC.MPS = 2 (16 KiB pages, matching ARM64 16K kernels) with 48 KiB PRP transfer.
        let mut h = NvmeTestHarness::new(2);
        h.enable_controller(2); // 16 KiB controller pages!
        h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);

        // IO_CQ1_GPA (0x4004_0000) and IO_SQ1_GPA (0x4003_0000) are 64 KiB aligned -> valid 16K pages.
        let (_, st) = h.submit_admin(ADM_CREATE_IO_CQ, 0, IO_CQ1_GPA, 0, 1 | (15 << 16), 0x3 | (1 << 16), 0, 0);
        assert_eq!(st, NVME_SUCCESS);
        let (_, st) = h.submit_admin(ADM_CREATE_IO_SQ, 0, IO_SQ1_GPA, 0, 1 | (15 << 16), 0x1 | (1 << 16), 0, 0);
        assert_eq!(st, NVME_SUCCESS);

        let mut sq1_tail = 0u16;
        let mut cq1_head = 0u16;
        let mut cq1_phase = 1u16;

        // 48 KiB = 3 x 16 KiB pages (PRP1 = page 0, PRP2 = PRP list of 2 x 16 KiB entries!).
        let len_48k = 48 * 1024usize;
        let pat: Vec<u8> = (0..len_48k).map(|i| ((i * 17 + 3) & 0xff) as u8).collect();
        h.mem.write_bytes(WR_DATA_BASE, &pat).unwrap();
        h.mem.write_u64_le(PRP_LIST1_GPA, WR_DATA_BASE + 16384).unwrap();
        h.mem.write_u64_le(PRP_LIST1_GPA + 8, WR_DATA_BASE + 32768).unwrap();

        let nlb_48k = (len_48k / 512) as u32 - 1;
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_WRITE, 1, 1, WR_DATA_BASE, PRP_LIST1_GPA, 0, 0, nlb_48k, 0);
        sq1_tail = (sq1_tail + 1) % 16;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 16).2, NVME_SUCCESS);

        h.mem.write_u64_le(PRP_LIST1_GPA, RD_DATA_BASE + 16384).unwrap();
        h.mem.write_u64_le(PRP_LIST1_GPA + 8, RD_DATA_BASE + 32768).unwrap();
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_READ, 2, 1, RD_DATA_BASE, PRP_LIST1_GPA, 0, 0, nlb_48k, 0);
        sq1_tail = (sq1_tail + 1) % 16;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        assert_eq!(h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 16).2, NVME_SUCCESS);

        let mut got = vec![0u8; len_48k];
        h.mem.read_bytes(RD_DATA_BASE, &mut got).unwrap();
        assert_eq!(got, pat);

        // Out-of-bounds LBA -> NVME_LBA_RANGE | NVME_DNR.
        let total_sectors = (DISK_SIZE / NVME_SECTOR_SIZE) as u32;
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_READ, 3, 1, RD_DATA_BASE, 0, total_sectors, 0, 0, 0);
        sq1_tail = (sq1_tail + 1) % 16;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        assert_eq!(
            h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 16).2,
            NVME_LBA_RANGE | NVME_DNR
        );

        // Misaligned PRP2 for direct 2-page transfer -> NVME_INVALID_PRP_OFFSET | NVME_DNR.
        let nlb_32k = (32 * 1024 / 512) as u32 - 1;
        h.write_sqe(IO_SQ1_GPA, sq1_tail, IO_READ, 4, 1, RD_DATA_BASE, RD_DATA_BASE + 4096, 0, 0, nlb_32k, 0);
        sq1_tail = (sq1_tail + 1) % 16;
        h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq1_tail));
        assert_eq!(
            h.reap_cqe(IO_CQ1_GPA, 1, &mut cq1_head, &mut cq1_phase, 16).2,
            NVME_INVALID_PRP_OFFSET | NVME_DNR
        );

        h.nvme.shutdown();

        // 2) Read-only backend exposes NSATTR bit 0 and rejects writes with NVME_WRITE_TO_RO.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let ro_path = dir.path().join("ro.raw");
        std::fs::File::create(&ro_path).unwrap().set_len(64 * 1024).unwrap();
        let ro_backend = Arc::new(
            FileBlockBackend::open(&ro_path, "RO-1".to_string(), BlockFlushMode::None, false, true).unwrap(),
        );
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, MEM_SIZE).unwrap());
        let irq = Arc::new(FakeIrqSink::new());
        let nvme = NvmePci::new(NvmePciConfig::default(), ro_backend, Arc::clone(&mem), irq);
        let id_ns = nvme.build_identify_namespace();
        assert_eq!(id_ns[99] & 1, 1);

        let write_cmd = NvmeCmd {
            opcode: IO_WRITE,
            cid: 1,
            nsid: 1,
            prp1: WR_DATA_BASE,
            prp2: 0,
            dw10: 0,
            dw11: 0,
            dw12: 0,
            dw13: 0,
        };
        let rd_cnt = AtomicU64::new(0);
        let wr_cnt = AtomicU64::new(0);
        let mut scratch = IoScratch::new();
        assert_eq!(
            execute_io_cmd(
                &write_cmd,
                4096,
                nvme.backend.as_ref(),
                &mem,
                &rd_cnt,
                &wr_cnt,
                &mut scratch,
            )
            .1,
            NVME_WRITE_TO_RO | NVME_DNR
        );
    }

    #[test]
    fn lock_free_io_cq_head_update_wakes_blocked_worker_without_lost_wakeups() {
        // Use a tiny CQ (4 slots -> max 3 unconsumed CQEs) and a larger SQ (32 slots) under MSI-X
        // so the I/O worker repeatedly hits CQ-full backpressure and relies on Dekker `SeqCst`
        // handoff in `update_head_io` to wake up without deadlocking.
        let mut h = NvmeTestHarness::new(4);
        h.enable_msix(&[(0, MSI_INTID_BASE), (1, MSI_INTID_BASE + 1)]);
        h.enable_controller(0); // 4 KiB pages

        // Create I/O CQ 1 with 4 entries (qsize = 3) and I/O SQ 1 with 32 entries (qsize = 31).
        let (_, st) = h.submit_admin(
            ADM_CREATE_IO_CQ,
            0,
            IO_CQ1_GPA,
            0,
            (3 << 16) | 1,
            (1 << 16) | 0b11,
            0,
            0,
        );
        assert_eq!(st, NVME_SUCCESS);
        let (_, st) = h.submit_admin(
            ADM_CREATE_IO_SQ,
            0,
            IO_SQ1_GPA,
            0,
            (31 << 16) | 1,
            (1 << 16) | 1,
            0,
            0,
        );
        assert_eq!(st, NVME_SUCCESS);

        let mut sq_tail = 0u16;
        let mut cq_head = 0u16;
        let mut cq_phase = 1u16;

        // Submit 8 waves of 16 4-KiB writes (= 128 commands total, > 40x CQ capacity), verifying
        // every wave forces repeated CQ-full blocking and wakes cleanly via lock-free doorbells.
        for wave in 0..8u32 {
            for i in 0..16u32 {
                let lba = (wave * 16 + i) * 8;
                let buf = WR_DATA_BASE + u64::from(i) * 4096;
                let byte = ((wave * 16 + i) & 0xff) as u8;
                h.mem.write_bytes(buf, &vec![byte; 4096]).unwrap();
                let cid = (wave * 16 + i + 1) as u16;
                h.write_sqe(IO_SQ1_GPA, sq_tail, IO_WRITE, cid, 1, buf, 0, lba, 0, 7, 0);
                sq_tail = (sq_tail + 1) % 32;
            }
            // Ring SQ1 tail doorbell once for all 16 commands -> overflows 3-slot CQ immediately.
            h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));

            for i in 0..16u32 {
                let expected_cid = (wave * 16 + i + 1) as u16;
                let (cid, _, status) =
                    h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 4);
                assert_eq!(cid, expected_cid);
                assert_eq!(status, NVME_SUCCESS);
            }
        }

        // Spot-check the first and last written blocks via IO_READ to confirm scratch reuse integrity.
        for &idx in &[0u32, 63, 127] {
            let lba = idx * 8;
            let cid = 900 + idx as u16;
            h.write_sqe(IO_SQ1_GPA, sq_tail, IO_READ, cid, 1, RD_DATA_BASE, 0, lba, 0, 7, 0);
            sq_tail = (sq_tail + 1) % 32;
            h.reg_write(REG_DOORBELL_BASE + 8, 4, u64::from(sq_tail));
            let (got_cid, _, status) = h.reap_cqe(IO_CQ1_GPA, 1, &mut cq_head, &mut cq_phase, 4);
            assert_eq!(got_cid, cid);
            assert_eq!(status, NVME_SUCCESS);
            let mut got = [0u8; 4096];
            h.mem.read_bytes(RD_DATA_BASE, &mut got).unwrap();
            assert!(got.iter().all(|&b| b == (idx & 0xff) as u8));
        }

        h.nvme.shutdown();
    }
}
