// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! NVMe 1.4 PCIe constants, register offsets, opcodes, status codes, and controller state types.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use crate::mem::GuestMemory;
use crate::virtio::blk::BlockBackend;
use crate::virtio::blk::backend::CacheLinePadded as CachePadded;

// ---------------------------------------------------------------------------
// PCI Identity, BAR Layout, and Capability Offsets
// ---------------------------------------------------------------------------

pub(super) const PCI_VENDOR_REDHAT: u16 = 0x1b36;
pub(super) const PCI_DEVICE_NVME: u16 = 0x0010;
pub(super) const PCI_REVISION_NVME: u8 = 0x02;
pub(super) const PCI_SUBSYS_VENDOR_VIRTIO: u16 = 0x1af4;
pub(super) const PCI_SUBSYS_DEVICE_QEMU: u16 = 0x1100;

pub(super) const PCI_CLASS_MASS_STORAGE: u8 = 0x01;
pub(super) const PCI_SUBCLASS_NVM: u8 = 0x08;
pub(super) const PCI_PROGIF_NVME: u8 = 0x02;

pub(super) const PCI_STATUS_INTERRUPT: u16 = 1 << 3;
pub(super) const PCI_STATUS_CAP_LIST: u16 = 1 << 4;

pub(super) const PCI_CAP_ID_PM: u8 = 0x01;
pub(super) const PCI_CAP_ID_EXP: u8 = 0x10;

pub(super) const CAP_PM_OFF: u16 = 0x40;
pub(super) const CAP_PCIE_OFF: u16 = 0x50;
pub(super) const CAP_MSIX_OFF: u16 = 0x90;

pub(super) const BAR0_SIZE: u64 = 16 * 1024;
pub(super) const BAR2_SIZE: u64 = 16 * 1024;
pub(super) const BAR2_MSIX_TABLE_OFF: u32 = 0x0000;
pub(super) const BAR2_MSIX_PBA_OFF: u32 = 0x2000;
pub(super) const MSIX_VECTORS: u16 = 16;

// PCI PM constants.
pub(super) const PCI_PM_CAP_VER_1_2: u16 = 0x0003;
pub(super) const PCI_PM_CTRL_NO_SOFT_RESET: u16 = 1 << 3;
pub(super) const PCI_PM_CTRL_STATE_MASK: u16 = 0x0003;

// PCIe v2 Endpoint capability constants.
// Root Complex Integrated Endpoint (type 0x9) on bus 0, PCIe cap v2 (`0x0092`):
// Windows `pci.sys` rejects a regular PCIe Endpoint (type 0x0) directly on the
// Root Complex with Code 10 before starting `stornvme.sys` (matching QEMU `pcie.c`).
pub(super) const PCI_EXP_FLAGS_V2_RC_END: u16 = (0x9 << 4) | 0x2;
pub(super) const PCI_EXP_DEVCAP_MPS_256: u32 = 0x0001;
pub(super) const PCI_EXP_DEVCAP_RBER: u32 = 1 << 15;
pub(super) const PCI_EXP_DEVCAP_FLR: u32 = 1 << 28;
pub(super) const PCI_EXP_DEVCTL_DEFAULT: u16 = 0x2810; // Relaxed Ordering + MRRS 512B + No Snoop
pub(super) const PCI_EXP_DEVCTL_BCR_FLR: u16 = 1 << 15;
pub(super) const PCI_EXP_LNKCAP_GEN3_X4: u32 = (4 << 4) | 3; // x4 width, 8.0 GT/s, no ASPM
pub(super) const PCI_EXP_LNKSTA_GEN3_X4: u16 = (4 << 4) | 3;
pub(super) const PCI_EXP_DEVCAP2_CTD: u32 = 1 << 4; // Completion Timeout Disable Supported
pub(super) const PCI_EXP_LNKCAP2_GEN3: u32 = 0x0000_000e; // 2.5, 5.0, 8.0 GT/s
pub(super) const PCI_EXP_LNKCTL2_DEFAULT: u16 = 0x0003; // Target link speed 8.0 GT/s

// ---------------------------------------------------------------------------
// NVMe 1.4 Controller Registers, Constants, Opcodes, and Status Codes
// ---------------------------------------------------------------------------

pub(super) const NVME_SPEC_VER_1_4: u32 = 0x0001_0400;
pub(super) const NVME_MQES: u16 = 255; // 256 entries max per I/O queue (0-based)
pub(super) const NVME_MPSMIN: u32 = 0; // 4 KiB
pub(super) const NVME_MPSMAX: u32 = 4; // 64 KiB
pub(super) const NVME_MDTS: u8 = 8; // 2^8 * 4 KiB = 1 MiB max recommended transfer
pub(super) const NVME_SECTOR_SIZE: u64 = 512;

/// Bytes in one LBA of the namespace. Images and whole host drives have 512; a disk made around some of a
/// drive's partitions has the drive's, as its table was made for that size.
pub(super) fn lba_bytes(backend: &dyn BlockBackend) -> u64 {
    let size = u64::from(backend.logical_block_size());
    if size.is_power_of_two() { size.max(NVME_SECTOR_SIZE) } else { NVME_SECTOR_SIZE }
}
pub(super) const NVME_MAX_IO_QUEUES_HARD: u16 = 8;
pub(super) const NVME_MAX_QUEUES_SLOTS: usize = (NVME_MAX_IO_QUEUES_HARD as usize) + 1;
pub(super) const NVME_MAX_AERS: usize = 4; // AERL = 3 (0-based)
pub(super) const NVME_MAX_TRANSFER_BYTES: usize = 4 * 1024 * 1024; // 4 MiB safety cap for PRP walker
pub(super) const NVME_NSID_PRIMARY: u32 = 1;
pub(super) const NVME_NSID_BROADCAST: u32 = 0xffff_ffff;
pub(super) const NVME_TEMP_DEFAULT_K: u16 = 300; // 27 C
pub(super) const NVME_TEMP_WARN_K: u16 = 343; // 70 C
pub(super) const NVME_TEMP_CRIT_K: u16 = 353; // 80 C

// CAP register value:
// MQES=255, CQR=1, AMS=0, TO=20 (10s), DSTRD=0, NSSRS=0, CSS=1<<0 (NVM), MPSMIN=0, MPSMAX=4.
pub(super) const NVME_CAP_VALUE: u64 = (NVME_MQES as u64)
    | (1u64 << 16) // CQR
    | (20u64 << 24) // TO = 20 * 500ms = 10s
    | (1u64 << 37) // CSS = NVM command set
    | ((NVME_MPSMIN as u64) << 48)
    | ((NVME_MPSMAX as u64) << 52);

// Register offsets inside BAR 0 (0x0000..0x0FFF).
pub(super) const REG_CAP: u64 = 0x00;
pub(super) const REG_VS: u64 = 0x08;
pub(super) const REG_INTMS: u64 = 0x0c;
pub(super) const REG_INTMC: u64 = 0x10;
pub(super) const REG_CC: u64 = 0x14;
pub(super) const REG_CSTS: u64 = 0x1c;
pub(super) const REG_AQA: u64 = 0x24;
pub(super) const REG_ASQ: u64 = 0x28;
pub(super) const REG_ASQ_HI: u64 = 0x2c;
pub(super) const REG_ACQ: u64 = 0x30;
pub(super) const REG_ACQ_HI: u64 = 0x34;
pub(super) const REG_DOORBELL_BASE: u64 = 0x1000;

// CC bitfields.
pub(super) const CC_EN: u32 = 1 << 0;
pub(super) const CC_CSS_SHIFT: u32 = 4;
pub(super) const CC_CSS_MASK: u32 = 0x7;
pub(super) const CC_MPS_SHIFT: u32 = 7;
pub(super) const CC_MPS_MASK: u32 = 0xf;
pub(super) const CC_SHN_SHIFT: u32 = 14;
pub(super) const CC_SHN_MASK: u32 = 0x3;
pub(super) const CC_IOSQES_SHIFT: u32 = 16;
pub(super) const CC_IOSQES_MASK: u32 = 0xf;
pub(super) const CC_IOCQES_SHIFT: u32 = 20;
pub(super) const CC_IOCQES_MASK: u32 = 0xf;

// CSTS bitfields.
pub(super) const CSTS_RDY: u32 = 1 << 0;
pub(super) const CSTS_CFS: u32 = 1 << 1;
pub(super) const CSTS_SHST_MASK: u32 = 0x3 << 2;
pub(super) const CSTS_SHST_COMPLETE: u32 = 0x2 << 2;

// Admin Command Opcodes.
pub(super) const ADM_DELETE_IO_SQ: u8 = 0x00;
pub(super) const ADM_CREATE_IO_SQ: u8 = 0x01;
pub(super) const ADM_GET_LOG_PAGE: u8 = 0x02;
pub(super) const ADM_DELETE_IO_CQ: u8 = 0x04;
pub(super) const ADM_CREATE_IO_CQ: u8 = 0x05;
pub(super) const ADM_IDENTIFY: u8 = 0x06;
pub(super) const ADM_ABORT: u8 = 0x08;
pub(super) const ADM_SET_FEATURES: u8 = 0x09;
pub(super) const ADM_GET_FEATURES: u8 = 0x0a;
pub(super) const ADM_ASYNC_EVENT_REQ: u8 = 0x0c;
pub(super) const ADM_DOORBELL_BUFFER_CONFIG: u8 = 0x7c;

/// In the controller's Optional Admin Command Support.
pub(super) const OACS_DOORBELL_BUFFER_CONFIG: u16 = 1 << 8;

// NVM I/O Command Opcodes.
pub(super) const IO_FLUSH: u8 = 0x00;
pub(super) const IO_WRITE: u8 = 0x01;
pub(super) const IO_READ: u8 = 0x02;
pub(super) const IO_WRITE_ZEROES: u8 = 0x08;
pub(super) const IO_DATASET_MANAGEMENT: u8 = 0x09;

// Identify CNS codes.
pub(super) const CNS_IDENTIFY_NS: u8 = 0x00;
pub(super) const CNS_IDENTIFY_CTRL: u8 = 0x01;
pub(super) const CNS_ACTIVE_NS_LIST: u8 = 0x02;
pub(super) const CNS_NS_DESCR_LIST: u8 = 0x03;

// Feature IDs.
pub(super) const FID_ARBITRATION: u8 = 0x01;
pub(super) const FID_POWER_MANAGEMENT: u8 = 0x02;
pub(super) const FID_TEMPERATURE_THRESHOLD: u8 = 0x04;
pub(super) const FID_ERROR_RECOVERY: u8 = 0x05;
pub(super) const FID_VOLATILE_WRITE_CACHE: u8 = 0x06;
pub(super) const FID_NUMBER_OF_QUEUES: u8 = 0x07;
pub(super) const FID_INTERRUPT_COALESCING: u8 = 0x08;
pub(super) const FID_INTERRUPT_VECTOR_CONF: u8 = 0x09;
pub(super) const FID_WRITE_ATOMICITY: u8 = 0x0a;
pub(super) const FID_ASYNC_EVENT_CONF: u8 = 0x0b;
pub(super) const FID_SW_PROGRESS_MARKER: u8 = 0x80;

// Log Page Identifiers.
pub(super) const LID_ERROR_INFO: u8 = 0x01;
pub(super) const LID_SMART_HEALTH: u8 = 0x02;
pub(super) const LID_FW_SLOT_INFO: u8 = 0x03;
pub(super) const LID_CHANGED_NS_LIST: u8 = 0x04;
pub(super) const LID_CMD_EFFECTS: u8 = 0x05;

// NVMe Status Codes (unshifted; shifted << 1 when placed in CQE DW3[31:16]).
pub(super) const NVME_SUCCESS: u16 = 0x0000;
pub(super) const NVME_INVALID_OPCODE: u16 = 0x0001;
pub(super) const NVME_INVALID_FIELD: u16 = 0x0002;
pub(super) const NVME_DATA_TRAS_ERROR: u16 = 0x0004;
pub(super) const NVME_CMD_ABORT_REQ: u16 = 0x0007;
pub(super) const NVME_INVALID_NSID: u16 = 0x000b;
pub(super) const NVME_CMD_SEQ_ERROR: u16 = 0x000c;
pub(super) const NVME_INVALID_PRP_OFFSET: u16 = 0x0013;
pub(super) const NVME_LBA_RANGE: u16 = 0x0080;
pub(super) const NVME_INVALID_CQID: u16 = 0x0100;
pub(super) const NVME_INVALID_QID: u16 = 0x0101;
pub(super) const NVME_MAX_QSIZE_EXCEEDED: u16 = 0x0102;
pub(super) const NVME_AER_LIMIT_EXCEEDED: u16 = 0x0105;
pub(super) const NVME_INVALID_IRQ_VECTOR: u16 = 0x0108;
pub(super) const NVME_INVALID_LOG_ID: u16 = 0x0109;
pub(super) const NVME_INVALID_QUEUE_DEL: u16 = 0x010c;
pub(super) const NVME_FID_NOT_SAVEABLE: u16 = 0x010d;
pub(super) const NVME_WRITE_TO_RO: u16 = 0x0182;
pub(super) const NVME_WRITE_FAULT: u16 = 0x0280;
pub(super) const NVME_UNRECOVERED_READ: u16 = 0x0281;
pub(super) const NVME_DNR: u16 = 0x4000;

// ---------------------------------------------------------------------------
// Decoded NVMe Submission Queue Entry (64 bytes)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug)]
pub(super) struct NvmeCmd {
    pub(super) opcode: u8,
    pub(super) cid: u16,
    pub(super) nsid: u32,
    pub(super) prp1: u64,
    pub(super) prp2: u64,
    pub(super) dw10: u32,
    pub(super) dw11: u32,
    pub(super) dw12: u32,
    pub(super) dw13: u32,
}

pub(super) fn read_nvme_cmd(mem: &GuestMemory, base_gpa: u64, idx: u16) -> Option<NvmeCmd> {
    fence(Ordering::Acquire);
    read_nvme_cmd_no_fence(mem, base_gpa, idx)
}

/// Decode an SQE without issuing an extra acquire barrier (caller already established Acquire
/// ordering via the SQ tail doorbell atomic load).
#[inline]
pub(super) fn read_nvme_cmd_no_fence(mem: &GuestMemory, base_gpa: u64, idx: u16) -> Option<NvmeCmd> {
    let entry_gpa = base_gpa.checked_add(u64::from(idx) * 64)?;
    let mut raw = [0u8; 64];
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
// Controller Feature State, Admin SQ State, and PCIe Config Registers
// ---------------------------------------------------------------------------

pub(super) struct NvmeFeatures {
    pub(super) arbitration: u32,
    pub(super) power_mgmt: u32,
    pub(super) temp_thresh_hi: u16,
    pub(super) temp_thresh_low: u16,
    pub(super) err_recovery: u32,
    pub(super) vwc: u32,
    pub(super) int_coalescing: u32,
    pub(super) int_vector_cd: [bool; MSIX_VECTORS as usize],
    pub(super) write_atomicity: u32,
    pub(super) async_event_cfg: u32,
    pub(super) sw_progress_marker: u8,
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

impl NvmeFeatures {
    pub(super) fn with_vwc(vwc_present: bool) -> Self {
        Self { vwc: u32::from(vwc_present), ..Self::default() }
    }
}

pub(super) struct AdminSqState {
    pub(super) base_gpa: u64,
    pub(super) size: u16,
    pub(super) head: u16,
    pub(super) tail: u16,
}

pub(super) struct NvmeStats {
    /// Read on every hot path: on a line of its own, away from the counters written there.
    enabled: CachePadded<bool>,
    pub(super) fid07_req_nsq: AtomicU32,
    pub(super) fid07_req_ncq: AtomicU32,
    pub(super) fid07_granted_nsq: AtomicU32,
    pub(super) fid07_granted_ncq: AtomicU32,
    pub(super) created_sq: AtomicU32,
    pub(super) created_cq: AtomicU32,
    pub(super) msix_irqs: CachePadded<AtomicU64>,
    pub(super) intx_irqs: AtomicU64,
    pub(super) inline_dispatches: CachePadded<AtomicU64>,
    pub(super) pool_dispatches: CachePadded<AtomicU64>,
    pub(super) inflight_ops: CachePadded<AtomicU64>,
    pub(super) peak_inflight_ops: CachePadded<AtomicU64>,
    pub(super) fua_writes: AtomicU64,
    pub(super) flush_cmds: AtomicU64,
    pub(super) rd_le4k: CachePadded<AtomicU64>,
    pub(super) rd_5k_64k: CachePadded<AtomicU64>,
    pub(super) rd_gt64k: AtomicU64,
    pub(super) wr_le4k: CachePadded<AtomicU64>,
    pub(super) wr_5k_64k: AtomicU64,
    pub(super) wr_gt64k: CachePadded<AtomicU64>,
    /// CQ depth after a completion posted inline; pool completions are not sampled.
    pub(super) unreaped_cq: CachePadded<[AtomicU64; 4]>,
    /// One sample per dispatch round, not per command: a pool batch also takes what arrives meanwhile.
    pub(super) sq_avail: CachePadded<[AtomicU64; 4]>,
}

impl NvmeStats {
    #[cfg(not(test))]
    pub(super) fn from_env() -> Self {
        Self::with_enabled(std::env::var("GUESTHOUSE_NVME_STATS").ok().as_deref() == Some("1"))
    }

    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::with_enabled(true)
    }

    #[cfg(test)]
    pub(super) fn disabled() -> Self {
        Self::with_enabled(false)
    }

    fn with_enabled(enabled: bool) -> Self {
        Self {
            enabled: CachePadded::new(enabled),
            fid07_req_nsq: AtomicU32::new(0),
            fid07_req_ncq: AtomicU32::new(0),
            fid07_granted_nsq: AtomicU32::new(0),
            fid07_granted_ncq: AtomicU32::new(0),
            created_sq: AtomicU32::new(0),
            created_cq: AtomicU32::new(0),
            msix_irqs: CachePadded::new(AtomicU64::new(0)),
            intx_irqs: AtomicU64::new(0),
            inline_dispatches: CachePadded::new(AtomicU64::new(0)),
            pool_dispatches: CachePadded::new(AtomicU64::new(0)),
            inflight_ops: CachePadded::new(AtomicU64::new(0)),
            peak_inflight_ops: CachePadded::new(AtomicU64::new(0)),
            fua_writes: AtomicU64::new(0),
            flush_cmds: AtomicU64::new(0),
            rd_le4k: CachePadded::new(AtomicU64::new(0)),
            rd_5k_64k: CachePadded::new(AtomicU64::new(0)),
            rd_gt64k: AtomicU64::new(0),
            wr_le4k: CachePadded::new(AtomicU64::new(0)),
            wr_5k_64k: AtomicU64::new(0),
            wr_gt64k: CachePadded::new(AtomicU64::new(0)),
            unreaped_cq: CachePadded::new([const { AtomicU64::new(0) }; 4]),
            sq_avail: CachePadded::new([const { AtomicU64::new(0) }; 4]),
        }
    }

    #[inline]
    pub(super) fn is_enabled(&self) -> bool {
        *self.enabled
    }

    pub(super) fn record_queue_counts(&self, req_nsq: u32, req_ncq: u32, nsq: u16, ncq: u16) {
        if !*self.enabled {
            return;
        }
        self.fid07_req_nsq.store(req_nsq, Ordering::Relaxed);
        self.fid07_req_ncq.store(req_ncq, Ordering::Relaxed);
        self.fid07_granted_nsq.store(u32::from(nsq), Ordering::Relaxed);
        self.fid07_granted_ncq.store(u32::from(ncq), Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_created_sq(&self) {
        if !*self.enabled {
            return;
        }
        self.created_sq.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_created_cq(&self) {
        if !*self.enabled {
            return;
        }
        self.created_cq.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    fn depth_bucket(depth: u16) -> usize {
        match depth {
            0..=1 => 0, // A polling guest can already have reaped the just-posted CQE.
            2..=3 => 1,
            4..=7 => 2,
            _ => 3,
        }
    }

    #[inline]
    pub(super) fn record_unreaped(&self, used: u16) {
        if !*self.enabled {
            return;
        }
        self.unreaped_cq[Self::depth_bucket(used)].fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_sq_avail(&self, avail: u16) {
        if !*self.enabled {
            return;
        }
        self.sq_avail[Self::depth_bucket(avail)].fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_inline_dispatch(&self) {
        if !*self.enabled {
            return;
        }
        self.inline_dispatches.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_pool_dispatch(&self) {
        if !*self.enabled {
            return;
        }
        self.pool_dispatches.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_msix_irq(&self) {
        if !*self.enabled {
            return;
        }
        self.msix_irqs.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_intx_irq(&self) {
        if !*self.enabled {
            return;
        }
        self.intx_irqs.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn enter_op(&self) {
        if !*self.enabled {
            return;
        }
        let cur = self.inflight_ops.fetch_add(1, Ordering::Relaxed) + 1;
        if cur > self.peak_inflight_ops.load(Ordering::Relaxed) {
            self.peak_inflight_ops.fetch_max(cur, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn leave_op(&self) {
        if !*self.enabled {
            return;
        }
        self.inflight_ops.fetch_sub(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_read(&self, bytes: u64) {
        if !*self.enabled {
            return;
        }
        let bucket: &AtomicU64 = if bytes <= 4096 {
            &self.rd_le4k
        } else if bytes <= 65536 {
            &self.rd_5k_64k
        } else {
            &self.rd_gt64k
        };
        bucket.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_write(&self, bytes: u64, fua: bool) {
        if !*self.enabled {
            return;
        }
        if fua {
            self.fua_writes.fetch_add(1, Ordering::Relaxed);
        }
        let bucket: &AtomicU64 = if bytes <= 4096 {
            &self.wr_le4k
        } else if bytes <= 65536 {
            &self.wr_5k_64k
        } else {
            &self.wr_gt64k
        };
        bucket.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_flush(&self) {
        if !*self.enabled {
            return;
        }
        self.flush_cmds.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn has_activity(&self) -> bool {
        self.created_sq.load(Ordering::Relaxed) > 0
            || self.created_cq.load(Ordering::Relaxed) > 0
            || self.inline_dispatches.load(Ordering::Relaxed) > 0
            || self.pool_dispatches.load(Ordering::Relaxed) > 0
            || self.fid07_granted_nsq.load(Ordering::Relaxed) > 0
            || self.fid07_granted_ncq.load(Ordering::Relaxed) > 0
    }

    pub(super) fn summary(&self, serial: &str) -> String {
        format!(
            "nvme[{serial}]: fid07 req={}/{} granted={}/{} queues sq={} cq={} irq msix={} intx={} \
             dispatch inline={} pool={} peak_inflight={} flush={} fua={} \
             rd_sz[<=4k/5-64k/>64k]={}/{}/{} wr_sz[<=4k/5-64k/>64k]={}/{}/{} \
             inline_unreaped[1/2-3/4-7/8+]={}/{}/{}/{} sq_avail[1/2-3/4-7/8+]={}/{}/{}/{}",
            self.fid07_req_nsq.load(Ordering::Relaxed),
            self.fid07_req_ncq.load(Ordering::Relaxed),
            self.fid07_granted_nsq.load(Ordering::Relaxed),
            self.fid07_granted_ncq.load(Ordering::Relaxed),
            self.created_sq.load(Ordering::Relaxed),
            self.created_cq.load(Ordering::Relaxed),
            self.msix_irqs.load(Ordering::Relaxed),
            self.intx_irqs.load(Ordering::Relaxed),
            self.inline_dispatches.load(Ordering::Relaxed),
            self.pool_dispatches.load(Ordering::Relaxed),
            self.peak_inflight_ops.load(Ordering::Relaxed),
            self.flush_cmds.load(Ordering::Relaxed),
            self.fua_writes.load(Ordering::Relaxed),
            self.rd_le4k.load(Ordering::Relaxed),
            self.rd_5k_64k.load(Ordering::Relaxed),
            self.rd_gt64k.load(Ordering::Relaxed),
            self.wr_le4k.load(Ordering::Relaxed),
            self.wr_5k_64k.load(Ordering::Relaxed),
            self.wr_gt64k.load(Ordering::Relaxed),
            self.unreaped_cq[0].load(Ordering::Relaxed),
            self.unreaped_cq[1].load(Ordering::Relaxed),
            self.unreaped_cq[2].load(Ordering::Relaxed),
            self.unreaped_cq[3].load(Ordering::Relaxed),
            self.sq_avail[0].load(Ordering::Relaxed),
            self.sq_avail[1].load(Ordering::Relaxed),
            self.sq_avail[2].load(Ordering::Relaxed),
            self.sq_avail[3].load(Ordering::Relaxed),
        )
    }
}

pub(super) struct CtrlState {
    pub(super) cc: u32,
    pub(super) csts: u32,
    pub(super) aqa: u32,
    pub(super) asq: u64,
    pub(super) acq: u64,
    pub(super) page_size: u64,
    pub(super) negotiated_nsq: u16,
    pub(super) negotiated_ncq: u16,
    pub(super) admin_sq: Option<AdminSqState>,
    pub(super) qs_created: bool,
    pub(super) outstanding_aers: Vec<u16>,
    pub(super) features: NvmeFeatures,
}

impl CtrlState {
    pub(super) fn new(vwc_present: bool, max_io_queues: u16) -> Self {
        Self {
            cc: 0,
            csts: 0,
            aqa: 0,
            asq: 0,
            acq: 0,
            page_size: 4096,
            negotiated_nsq: max_io_queues,
            negotiated_ncq: max_io_queues,
            admin_sq: None,
            qs_created: false,
            outstanding_aers: Vec::new(),
            features: NvmeFeatures::with_vwc(vwc_present),
        }
    }
}

pub(super) struct PciConfigRegs {
    pub(super) interrupt_line: u8,
    pub(super) pm_csr: u16,
    pub(super) pcie_devctl: u16,
    pub(super) pcie_devsta: u16,
    pub(super) pcie_lnkctl: u16,
    pub(super) pcie_devctl2: u16,
    pub(super) pcie_lnkctl2: u16,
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
