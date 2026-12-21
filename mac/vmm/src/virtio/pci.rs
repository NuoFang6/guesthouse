// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Reusable Modern VirtIO 1.0 PCI Transport (`1af4:1040 + dev_id`, BAR 0 MSI-X,
//! BAR 4 COMMON/NOTIFY/ISR/DEVICE CFG) compatible with EDK2 `VirtioPciDeviceDxe`
//! (legacy INTx fallback) and Linux `virtio_pci_modern` (lock-free MSI-X).

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

use crate::layout::INTID_PCIE_INTA;
use crate::mem::GuestMemory;
use crate::pci::bus::{BarDef, BarKind, PCI_COMMAND_INTX_DISABLE, PciBdf, PciDevice};
use crate::pci::msix::{MSIX_CAP_SIZE, MsixState};
use crate::traits::IrqSink;
use crate::virtio::VIRTIO_F_VERSION_1;
use crate::virtio::queue::Virtqueue;

const PCI_VENDOR_VIRTIO: u16 = 0x1af4;
const PCI_STATUS_CAP_LIST: u16 = 1 << 4;
const PCI_CAP_ID_VNDR: u8 = 0x09;

// VirtIO PCI capability types (VirtIO 1.0 spec 4.1.4).
const VIRTIO_PCI_CAP_COMMON_CFG: u8 = 1;
const VIRTIO_PCI_CAP_NOTIFY_CFG: u8 = 2;
const VIRTIO_PCI_CAP_ISR_CFG: u8 = 3;
const VIRTIO_PCI_CAP_DEVICE_CFG: u8 = 4;

// BAR 0 layout (16 KiB non-prefetchable): MSI-X Table + PBA.
const BAR0_SIZE: u64 = 0x4000;
const BAR0_MSIX_TABLE_OFF: u32 = 0x0000;
const BAR0_MSIX_PBA_OFF: u32 = 0x2000;

// BAR 4 layout (64 KiB 64-bit prefetchable): VirtIO Modern structures.
const BAR4_SIZE: u64 = 0x1_0000;
const BAR4_COMMON_OFF: u64 = 0x0000;
const BAR4_NOTIFY_OFF: u64 = 0x1000;
const BAR4_ISR_OFF: u64 = 0x2000;
const BAR4_DEVICE_OFF: u64 = 0x3000;
const BAR4_CAP_REGION_LEN: u32 = 0x1000;
const NOTIFY_OFF_MULTIPLIER: u32 = 4;

// PCI capability offsets inside config space.
const CAP_MSIX_OFF: u16 = 0x40;
const CAP_COMMON_OFF: u16 = 0x50;
const CAP_NOTIFY_OFF: u16 = 0x60;
const CAP_ISR_OFF: u16 = 0x74;
const CAP_DEVICE_OFF: u16 = 0x84;

const VIRTIO_STATUS_DRIVER_OK: u8 = 0x04;
const VIRTIO_STATUS_FEATURES_OK: u8 = 0x08;
const VIRTIO_STATUS_DEVICE_NEEDS_RESET: u8 = 0x40;
const VIRTIO_MSI_NO_VECTOR: u16 = 0xffff;

/// Context passed to [`VirtioDevice::activate`] when the guest sets `DRIVER_OK`.
pub struct VirtioActivateContext {
    pub features: u64,
    pub queues: Vec<Virtqueue>,
    pub mem: Arc<GuestMemory>,
    pub interrupt: Arc<VirtioInterrupt>,
}

/// Device-specific backend plugged into [`VirtioPciDevice`].
pub trait VirtioDevice: Send + Sync {
    /// VirtIO Device ID (`1` = net, `2` = blk, `4` = rng).
    fn device_id(&self) -> u16;

    /// 24-bit PCI class code (`(class << 16) | (subclass << 8) | prog_if`).
    fn pci_class(&self) -> u32;

    /// 64-bit feature mask offered to the guest.
    fn device_features(&self) -> u64;

    /// Number of virtqueues exposed by this device.
    fn num_queues(&self) -> u16;

    /// Maximum ring size for queue `q` (power of 2).
    fn queue_max_size(&self, q: u16) -> u16;

    /// Read device-specific configuration space bytes starting at `offset`.
    fn read_config(&self, offset: u64, data: &mut [u8]);

    /// Write device-specific configuration space bytes starting at `offset`.
    fn write_config(&self, _offset: u64, _data: &[u8]) {}

    /// Called once when the guest sets `VIRTIO_STATUS_DRIVER_OK`.
    fn activate(&self, ctx: VirtioActivateContext);

    /// Lock-free doorbell notification when the guest writes `NOTIFY_CFG` for `queue_idx`.
    fn notify_queue(&self, queue_idx: u16);

    /// Stop worker threads and reset internal device state (guest `STATUS = 0` or VM reset).
    fn reset(&self);

    /// Returns `true` if device activation failed or hit an unrecoverable error requiring
    /// `VIRTIO_STATUS_DEVICE_NEEDS_RESET`.
    fn needs_reset(&self) -> bool {
        false
    }
}

/// Lock-free interrupt notifier supporting both MSI-X (`hv_gic_send_msi`) and legacy PCI INTx.
pub struct VirtioInterrupt {
    msix: Arc<MsixState>,
    irq_sink: Arc<dyn IrqSink>,
    isr_status: AtomicU8,
    intx_intid: u32,
    intx_disabled: AtomicBool,
    config_msix_vector: AtomicU16,
    queue_msix_vectors: Box<[AtomicU16]>,
}

impl VirtioInterrupt {
    fn new(msix: Arc<MsixState>, irq_sink: Arc<dyn IrqSink>, intx_intid: u32, num_queues: u16) -> Self {
        let mut qvecs = Vec::with_capacity(usize::from(num_queues));
        for _ in 0..num_queues {
            qvecs.push(AtomicU16::new(VIRTIO_MSI_NO_VECTOR));
        }
        Self {
            msix,
            irq_sink,
            isr_status: AtomicU8::new(0),
            intx_intid,
            intx_disabled: AtomicBool::new(false),
            config_msix_vector: AtomicU16::new(VIRTIO_MSI_NO_VECTOR),
            queue_msix_vectors: qvecs.into_boxed_slice(),
        }
    }

    /// Raise a used-buffer notification interrupt for `queue_idx`.
    #[inline]
    pub fn notify_queue(&self, queue_idx: u16) {
        if self.msix.is_enabled() {
            if let Some(slot) = self.queue_msix_vectors.get(usize::from(queue_idx)) {
                let vec = slot.load(Ordering::Acquire);
                if vec != VIRTIO_MSI_NO_VECTOR {
                    self.msix.raise(vec, self.irq_sink.as_ref());
                }
            }
            return;
        }
        // Legacy INTx path (e.g. EDK2 VirtioPciDeviceDxe before Linux enables MSI-X).
        let prev = self.isr_status.fetch_or(0x01, Ordering::AcqRel);
        if prev == 0 && !self.intx_disabled.load(Ordering::Acquire) {
            let _ = self.irq_sink.set_spi(self.intx_intid, true);
        }
    }

    /// Raise a device configuration-change interrupt.
    pub fn notify_config(&self) {
        if self.msix.is_enabled() {
            let vec = self.config_msix_vector.load(Ordering::Acquire);
            if vec != VIRTIO_MSI_NO_VECTOR {
                self.msix.raise(vec, self.irq_sink.as_ref());
            }
            return;
        }
        let prev = self.isr_status.fetch_or(0x02, Ordering::AcqRel);
        if prev == 0 && !self.intx_disabled.load(Ordering::Acquire) {
            let _ = self.irq_sink.set_spi(self.intx_intid, true);
        }
    }

    fn read_and_clear_isr(&self) -> u8 {
        let prev = self.isr_status.swap(0, Ordering::AcqRel);
        if prev != 0 {
            let _ = self.irq_sink.set_spi(self.intx_intid, false);
        }
        prev
    }

    fn set_intx_disabled(&self, disabled: bool) {
        let was = self.intx_disabled.swap(disabled, Ordering::AcqRel);
        if disabled && !was && self.isr_status.load(Ordering::Acquire) != 0 {
            let _ = self.irq_sink.set_spi(self.intx_intid, false);
        } else if !disabled && was && self.isr_status.load(Ordering::Acquire) != 0 && !self.msix.is_enabled()
        {
            let _ = self.irq_sink.set_spi(self.intx_intid, true);
        }
    }

    fn sync_msix_transition(&self) {
        if self.msix.is_enabled() && self.isr_status.swap(0, Ordering::AcqRel) != 0 {
            let _ = self.irq_sink.set_spi(self.intx_intid, false);
        }
    }

    fn reset(&self) {
        self.config_msix_vector.store(VIRTIO_MSI_NO_VECTOR, Ordering::Release);
        for v in &self.queue_msix_vectors {
            v.store(VIRTIO_MSI_NO_VECTOR, Ordering::Release);
        }
        let prev = self.isr_status.swap(0, Ordering::AcqRel);
        if prev != 0 {
            let _ = self.irq_sink.set_spi(self.intx_intid, false);
        }
    }
}

struct CommonCfgState {
    device_feature_select: u32,
    driver_feature_select: u32,
    driver_features: u64,
    device_status: u8,
    config_generation: u8,
    queue_select: u16,
    queues: Vec<Virtqueue>,
    activated: bool,
}

/// Reusable Modern VirtIO 1.0 PCIe transport wrapping any [`VirtioDevice`] backend.
pub struct VirtioPciDevice {
    bdf: PciBdf,
    config_space: [u8; 256],
    bars: [BarDef; 2],
    msix: Arc<MsixState>,
    irq_sink: Arc<dyn IrqSink>,
    interrupt: Arc<VirtioInterrupt>,
    mem: Arc<GuestMemory>,
    backend: Arc<dyn VirtioDevice>,
    /// Serializes `activate` / `reset` / common-config write transitions; always acquired
    /// strictly outside `common` and never held across data-plane doorbell kicks.
    lifecycle: Mutex<()>,
    common: Mutex<CommonCfgState>,
}

impl VirtioPciDevice {
    /// Wrap a [`VirtioDevice`] backend in a Modern VirtIO 1.0 PCIe device at `bdf`.
    pub fn new(
        bdf: PciBdf,
        backend: Arc<dyn VirtioDevice>,
        mem: Arc<GuestMemory>,
        irq_sink: Arc<dyn IrqSink>,
    ) -> Self {
        let num_queues = backend.num_queues().max(1);
        let num_vectors = num_queues.saturating_add(1).min(64);
        let msix = Arc::new(MsixState::new(num_vectors, 0, BAR0_MSIX_TABLE_OFF, 0, BAR0_MSIX_PBA_OFF));
        // Swizzled INTA# mapping matching `dtb.rs` (`INTID_PCIE_INTA + (dev % 4)`).
        let intx_intid = INTID_PCIE_INTA + (u32::from(bdf.dev) % 4);
        let interrupt =
            Arc::new(VirtioInterrupt::new(Arc::clone(&msix), Arc::clone(&irq_sink), intx_intid, num_queues));

        let dev_id = backend.device_id();
        let pci_dev_id = 0x1040u16.wrapping_add(dev_id);
        let class = backend.pci_class();

        let mut cfg = [0u8; 256];
        cfg[0x00..0x02].copy_from_slice(&PCI_VENDOR_VIRTIO.to_le_bytes());
        cfg[0x02..0x04].copy_from_slice(&pci_dev_id.to_le_bytes());
        cfg[0x06..0x08].copy_from_slice(&PCI_STATUS_CAP_LIST.to_le_bytes());
        cfg[0x08] = 0x01; // Revision ID = 1 (VirtIO 1.0 Modern)
        cfg[0x09] = (class & 0xff) as u8;
        cfg[0x0a] = ((class >> 8) & 0xff) as u8;
        cfg[0x0b] = ((class >> 16) & 0xff) as u8;
        cfg[0x0e] = 0x00;
        cfg[0x2c..0x2e].copy_from_slice(&PCI_VENDOR_VIRTIO.to_le_bytes());
        cfg[0x2e..0x30].copy_from_slice(&(0x0040u16.wrapping_add(dev_id)).to_le_bytes());
        cfg[0x34] = CAP_MSIX_OFF as u8;
        cfg[0x3c] = intx_intid as u8;
        cfg[0x3d] = 0x01; // INTA#

        // VirtIO Vendor-Specific PCI Capabilities (0x50..0x94).
        write_virtio_cap(
            &mut cfg,
            CAP_COMMON_OFF as usize,
            CAP_NOTIFY_OFF as u8,
            16,
            VIRTIO_PCI_CAP_COMMON_CFG,
            4,
            BAR4_COMMON_OFF as u32,
            BAR4_CAP_REGION_LEN,
        );
        write_virtio_cap(
            &mut cfg,
            CAP_NOTIFY_OFF as usize,
            CAP_ISR_OFF as u8,
            20,
            VIRTIO_PCI_CAP_NOTIFY_CFG,
            4,
            BAR4_NOTIFY_OFF as u32,
            BAR4_CAP_REGION_LEN,
        );
        cfg[CAP_NOTIFY_OFF as usize + 16..CAP_NOTIFY_OFF as usize + 20]
            .copy_from_slice(&NOTIFY_OFF_MULTIPLIER.to_le_bytes());
        write_virtio_cap(
            &mut cfg,
            CAP_ISR_OFF as usize,
            CAP_DEVICE_OFF as u8,
            16,
            VIRTIO_PCI_CAP_ISR_CFG,
            4,
            BAR4_ISR_OFF as u32,
            BAR4_CAP_REGION_LEN,
        );
        write_virtio_cap(
            &mut cfg,
            CAP_DEVICE_OFF as usize,
            0x00,
            16,
            VIRTIO_PCI_CAP_DEVICE_CFG,
            4,
            BAR4_DEVICE_OFF as u32,
            BAR4_CAP_REGION_LEN,
        );

        let mut queues = Vec::with_capacity(usize::from(num_queues));
        for q in 0..num_queues {
            queues.push(Virtqueue::new(backend.queue_max_size(q)));
        }

        let bars = [
            BarDef { index: 0, size: BAR0_SIZE, kind: BarKind::Mem32 },
            BarDef { index: 4, size: BAR4_SIZE, kind: BarKind::Mem64 { prefetchable: true } },
        ];

        Self {
            bdf,
            config_space: cfg,
            bars,
            msix,
            irq_sink,
            interrupt,
            mem,
            backend,
            lifecycle: Mutex::new(()),
            common: Mutex::new(CommonCfgState {
                device_feature_select: 0,
                driver_feature_select: 0,
                driver_features: 0,
                device_status: 0,
                config_generation: 0,
                queue_select: 0,
                queues,
                activated: false,
            }),
        }
    }

    fn common_read(&self, offset: u64, size: usize) -> u64 {
        let st = self.common.lock().unwrap();
        let q_idx = usize::from(st.queue_select);
        match (offset, size) {
            (0x00, 4) => u64::from(st.device_feature_select),
            (0x04, 4) => {
                let feats = self.backend.device_features();
                match st.device_feature_select {
                    0 => feats & 0xffff_ffff,
                    1 => feats >> 32,
                    _ => 0,
                }
            }
            (0x08, 4) => u64::from(st.driver_feature_select),
            (0x0c, 4) => match st.driver_feature_select {
                0 => st.driver_features & 0xffff_ffff,
                1 => st.driver_features >> 32,
                _ => 0,
            },
            (0x10, 2) => u64::from(self.interrupt.config_msix_vector.load(Ordering::Acquire)),
            (0x12, 2) => u64::from(st.queues.len() as u16),
            (0x14, 1) => u64::from(st.device_status),
            (0x15, 1) => u64::from(st.config_generation),
            (0x16, 2) => u64::from(st.queue_select),
            (0x18, 2) => st.queues.get(q_idx).map_or(0, |q| u64::from(q.size)),
            (0x1a, 2) => self
                .interrupt
                .queue_msix_vectors
                .get(q_idx)
                .map_or(u64::from(VIRTIO_MSI_NO_VECTOR), |v| u64::from(v.load(Ordering::Acquire))),
            (0x1c, 2) => st.queues.get(q_idx).map_or(0, |q| u64::from(q.ready)),
            (0x1e, 2) => {
                if q_idx < st.queues.len() {
                    u64::from(st.queue_select)
                } else {
                    0
                }
            }
            (0x20, 4) => st.queues.get(q_idx).map_or(0, |q| q.desc_table & 0xffff_ffff),
            (0x24, 4) => st.queues.get(q_idx).map_or(0, |q| q.desc_table >> 32),
            (0x20, 8) => st.queues.get(q_idx).map_or(0, |q| q.desc_table),
            (0x28, 4) => st.queues.get(q_idx).map_or(0, |q| q.avail_ring & 0xffff_ffff),
            (0x2c, 4) => st.queues.get(q_idx).map_or(0, |q| q.avail_ring >> 32),
            (0x28, 8) => st.queues.get(q_idx).map_or(0, |q| q.avail_ring),
            (0x30, 4) => st.queues.get(q_idx).map_or(0, |q| q.used_ring & 0xffff_ffff),
            (0x34, 4) => st.queues.get(q_idx).map_or(0, |q| q.used_ring >> 32),
            (0x30, 8) => st.queues.get(q_idx).map_or(0, |q| q.used_ring),
            _ => {
                // Support 4-byte combined reads (e.g. EDK2 reading 0x10..0x17 as 32-bit words).
                let mut bytes = [0u8; 56];
                bytes[0x00..0x04].copy_from_slice(&st.device_feature_select.to_le_bytes());
                let feat_word = match st.device_feature_select {
                    0 => self.backend.device_features() as u32,
                    1 => (self.backend.device_features() >> 32) as u32,
                    _ => 0,
                };
                bytes[0x04..0x08].copy_from_slice(&feat_word.to_le_bytes());
                bytes[0x08..0x0c].copy_from_slice(&st.driver_feature_select.to_le_bytes());
                let drv_word = match st.driver_feature_select {
                    0 => st.driver_features as u32,
                    1 => (st.driver_features >> 32) as u32,
                    _ => 0,
                };
                bytes[0x0c..0x10].copy_from_slice(&drv_word.to_le_bytes());
                bytes[0x10..0x12].copy_from_slice(
                    &self.interrupt.config_msix_vector.load(Ordering::Acquire).to_le_bytes(),
                );
                bytes[0x12..0x14].copy_from_slice(&(st.queues.len() as u16).to_le_bytes());
                bytes[0x14] = st.device_status;
                bytes[0x15] = st.config_generation;
                bytes[0x16..0x18].copy_from_slice(&st.queue_select.to_le_bytes());
                if let Some(q) = st.queues.get(q_idx) {
                    bytes[0x18..0x1a].copy_from_slice(&q.size.to_le_bytes());
                    let qv = self.interrupt.queue_msix_vectors[q_idx].load(Ordering::Acquire);
                    bytes[0x1a..0x1c].copy_from_slice(&qv.to_le_bytes());
                    bytes[0x1c..0x1e].copy_from_slice(&(u16::from(q.ready)).to_le_bytes());
                    bytes[0x1e..0x20].copy_from_slice(&st.queue_select.to_le_bytes());
                    bytes[0x20..0x28].copy_from_slice(&q.desc_table.to_le_bytes());
                    bytes[0x28..0x30].copy_from_slice(&q.avail_ring.to_le_bytes());
                    bytes[0x30..0x38].copy_from_slice(&q.used_ring.to_le_bytes());
                }
                crate::pci::read_le_bytes(&bytes, offset as usize, size)
            }
        }
    }

    fn common_write(&self, offset: u64, size: usize, value: u64) {
        let _lifecycle = self.lifecycle.lock().unwrap();
        let mut do_reset = false;
        let mut activate_ctx: Option<VirtioActivateContext> = None;

        {
            let mut st = self.common.lock().unwrap();
            let q_idx = usize::from(st.queue_select);
            match (offset, size) {
                (0x00, 4) => st.device_feature_select = value as u32,
                (0x08, 4) => st.driver_feature_select = value as u32,
                (0x0c, 4) => {
                    let offered = self.backend.device_features();
                    match st.driver_feature_select {
                        0 => {
                            st.driver_features = (st.driver_features & 0xffff_ffff_0000_0000)
                                | ((value & 0xffff_ffff) & offered);
                        }
                        1 => {
                            st.driver_features = (st.driver_features & 0x0000_0000_ffff_ffff)
                                | (((value & 0xffff_ffff) << 32) & offered);
                        }
                        _ => {}
                    }
                }
                (0x10, 2) => {
                    let v = value as u16;
                    let latched = if v < self.msix.num_vectors() { v } else { VIRTIO_MSI_NO_VECTOR };
                    self.interrupt.config_msix_vector.store(latched, Ordering::Release);
                }
                (0x14, 1) => {
                    let new_status = value as u8;
                    if new_status == 0 {
                        st.device_feature_select = 0;
                        st.driver_feature_select = 0;
                        st.driver_features = 0;
                        st.device_status = 0;
                        st.queue_select = 0;
                        st.activated = false;
                        for q in &mut st.queues {
                            q.reset();
                        }
                        do_reset = true;
                    } else {
                        let mut latched = new_status;
                        if (st.device_status & VIRTIO_STATUS_DEVICE_NEEDS_RESET) != 0 {
                            latched |= VIRTIO_STATUS_DEVICE_NEEDS_RESET;
                        }
                        if (new_status & VIRTIO_STATUS_FEATURES_OK) != 0
                            && (st.driver_features & VIRTIO_F_VERSION_1) == 0
                        {
                            // VirtIO 1.0 modern device requires VERSION_1.
                            latched &= !VIRTIO_STATUS_FEATURES_OK;
                        }
                        st.device_status = latched;
                        if (latched & VIRTIO_STATUS_DRIVER_OK) != 0
                            && (latched & VIRTIO_STATUS_DEVICE_NEEDS_RESET) == 0
                            && !st.activated
                        {
                            st.activated = true;
                            let event_idx =
                                (st.driver_features & crate::virtio::VIRTIO_RING_F_EVENT_IDX) != 0;
                            let mut queues = st.queues.clone();
                            for q in &mut queues {
                                q.event_idx = event_idx;
                            }
                            activate_ctx = Some(VirtioActivateContext {
                                features: st.driver_features,
                                queues,
                                mem: Arc::clone(&self.mem),
                                interrupt: Arc::clone(&self.interrupt),
                            });
                        }
                    }
                }
                (0x16, 2) => st.queue_select = value as u16,
                (0x18, 2) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        let req = value as u16;
                        if req > 0 && req <= q.max_size && req.is_power_of_two() {
                            q.size = req;
                        }
                    }
                }
                (0x1a, 2) => {
                    if let Some(slot) = self.interrupt.queue_msix_vectors.get(q_idx) {
                        let v = value as u16;
                        let latched = if v < self.msix.num_vectors() { v } else { VIRTIO_MSI_NO_VECTOR };
                        slot.store(latched, Ordering::Release);
                    }
                }
                (0x1c, 2) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.ready = value != 0;
                    }
                }
                (0x20, 4) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.desc_table = (q.desc_table & 0xffff_ffff_0000_0000) | (value & 0xffff_ffff);
                    }
                }
                (0x24, 4) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.desc_table = (q.desc_table & 0x0000_0000_ffff_ffff) | ((value & 0xffff_ffff) << 32);
                    }
                }
                (0x20, 8) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.desc_table = value;
                    }
                }
                (0x28, 4) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.avail_ring = (q.avail_ring & 0xffff_ffff_0000_0000) | (value & 0xffff_ffff);
                    }
                }
                (0x2c, 4) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.avail_ring = (q.avail_ring & 0x0000_0000_ffff_ffff) | ((value & 0xffff_ffff) << 32);
                    }
                }
                (0x28, 8) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.avail_ring = value;
                    }
                }
                (0x30, 4) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.used_ring = (q.used_ring & 0xffff_ffff_0000_0000) | (value & 0xffff_ffff);
                    }
                }
                (0x34, 4) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.used_ring = (q.used_ring & 0x0000_0000_ffff_ffff) | ((value & 0xffff_ffff) << 32);
                    }
                }
                (0x30, 8) => {
                    if let Some(q) = st.queues.get_mut(q_idx) {
                        q.used_ring = value;
                    }
                }
                _ => {}
            }
        }

        // Perform reset/activate outside `common` (but serialized by `lifecycle`) so
        // concurrent config reads cannot block and concurrent activate/reset cannot race.
        if do_reset {
            self.backend.reset();
            self.interrupt.reset();
        }
        if let Some(ctx) = activate_ctx {
            self.backend.activate(ctx);
            if self.backend.needs_reset() {
                {
                    let mut st = self.common.lock().unwrap();
                    st.device_status |= VIRTIO_STATUS_DEVICE_NEEDS_RESET;
                    st.activated = false;
                }
                self.interrupt.notify_config();
            }
        }
    }
}

impl PciDevice for VirtioPciDevice {
    fn bdf(&self) -> PciBdf {
        self.bdf
    }

    fn config_read(&self, offset: u16, size: usize) -> u64 {
        if (CAP_MSIX_OFF..CAP_MSIX_OFF + MSIX_CAP_SIZE).contains(&offset) {
            self.msix.cap_read(offset - CAP_MSIX_OFF, size, CAP_COMMON_OFF as u8)
        } else {
            crate::pci::read_le_bytes(&self.config_space, usize::from(offset), size)
        }
    }

    fn config_write(&self, offset: u16, size: usize, val: u64) {
        if (CAP_MSIX_OFF..CAP_MSIX_OFF + MSIX_CAP_SIZE).contains(&offset) {
            self.msix.cap_write(offset - CAP_MSIX_OFF, size, val, self.irq_sink.as_ref());
            self.interrupt.sync_msix_transition();
        }
    }

    fn bar_defs(&self) -> &[BarDef] {
        &self.bars
    }

    fn bar_read(&self, bar: u8, offset: u64, size: usize) -> u64 {
        match bar {
            0 => {
                let tbl_off = u64::from(BAR0_MSIX_TABLE_OFF);
                let pba_off = u64::from(BAR0_MSIX_PBA_OFF);
                if (tbl_off..tbl_off + self.msix.table_size()).contains(&offset) {
                    self.msix.table_read(offset - tbl_off, size)
                } else if (pba_off..pba_off + self.msix.pba_size()).contains(&offset) {
                    self.msix.pba_read(offset - pba_off, size)
                } else {
                    0
                }
            }
            4 => {
                if offset < BAR4_NOTIFY_OFF {
                    self.common_read(offset - BAR4_COMMON_OFF, size)
                } else if offset < BAR4_ISR_OFF {
                    0
                } else if offset < BAR4_DEVICE_OFF {
                    u64::from(self.interrupt.read_and_clear_isr())
                } else if offset < BAR4_DEVICE_OFF + u64::from(BAR4_CAP_REGION_LEN) {
                    let n = size.min(8);
                    let mut buf = [0u8; 8];
                    self.backend.read_config(offset - BAR4_DEVICE_OFF, &mut buf[..n]);
                    u64::from_le_bytes(buf)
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
                let tbl_off = u64::from(BAR0_MSIX_TABLE_OFF);
                if (tbl_off..tbl_off + self.msix.table_size()).contains(&offset) {
                    self.msix.table_write(offset - tbl_off, size, val, self.irq_sink.as_ref());
                }
            }
            4 => {
                if offset < BAR4_NOTIFY_OFF {
                    self.common_write(offset - BAR4_COMMON_OFF, size, val);
                } else if offset < BAR4_ISR_OFF {
                    // Lock-free doorbell dispatch!
                    let queue_idx = ((offset - BAR4_NOTIFY_OFF) / u64::from(NOTIFY_OFF_MULTIPLIER)) as u16;
                    self.backend.notify_queue(queue_idx);
                } else if (BAR4_DEVICE_OFF..BAR4_DEVICE_OFF + u64::from(BAR4_CAP_REGION_LEN))
                    .contains(&offset)
                {
                    let n = size.min(8);
                    let bytes = val.to_le_bytes();
                    self.backend.write_config(offset - BAR4_DEVICE_OFF, &bytes[..n]);
                }
            }
            _ => {}
        }
    }

    fn on_command_changed(&self, command: u16) {
        self.interrupt.set_intx_disabled((command & PCI_COMMAND_INTX_DISABLE) != 0);
    }

    fn reset(&self) {
        let _lifecycle = self.lifecycle.lock().unwrap();
        {
            let mut st = self.common.lock().unwrap();
            st.device_feature_select = 0;
            st.driver_feature_select = 0;
            st.driver_features = 0;
            st.device_status = 0;
            st.queue_select = 0;
            st.activated = false;
            for q in &mut st.queues {
                q.reset();
            }
        }
        self.backend.reset();
        self.interrupt.reset();
        self.msix.reset();
    }
}

#[allow(clippy::too_many_arguments)]
fn write_virtio_cap(
    cfg: &mut [u8; 256],
    pos: usize,
    next: u8,
    len: u8,
    cfg_type: u8,
    bar: u8,
    offset: u32,
    length: u32,
) {
    cfg[pos] = PCI_CAP_ID_VNDR;
    cfg[pos + 1] = next;
    cfg[pos + 2] = len;
    cfg[pos + 3] = cfg_type;
    cfg[pos + 4] = bar;
    cfg[pos + 5] = 0;
    cfg[pos + 6] = 0;
    cfg[pos + 7] = 0;
    cfg[pos + 8..pos + 12].copy_from_slice(&offset.to_le_bytes());
    cfg[pos + 12..pos + 16].copy_from_slice(&length.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::{FakeIrqSink, IrqEvent};
    use crate::layout::{GICM_DOORBELL_IPA, HOST_PAGE_SIZE, MSI_INTID_BASE, RAM_BASE};
    use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBus};
    use crate::pci::ecam::PciEcamDevice;
    use crate::virtio::VIRTIO_COMMON_FEATURES;

    struct EchoVirtioBackend {
        interrupt: Mutex<Option<Arc<VirtioInterrupt>>>,
        resets: AtomicU16,
        in_transition: std::sync::atomic::AtomicUsize,
        max_concurrent: std::sync::atomic::AtomicUsize,
        active: AtomicBool,
        double_activates: std::sync::atomic::AtomicUsize,
        fail_next: AtomicBool,
        failed: AtomicBool,
    }

    impl EchoVirtioBackend {
        fn new() -> Self {
            Self {
                interrupt: Mutex::new(None),
                resets: AtomicU16::new(0),
                in_transition: std::sync::atomic::AtomicUsize::new(0),
                max_concurrent: std::sync::atomic::AtomicUsize::new(0),
                active: AtomicBool::new(false),
                double_activates: std::sync::atomic::AtomicUsize::new(0),
                fail_next: AtomicBool::new(false),
                failed: AtomicBool::new(false),
            }
        }
    }

    impl VirtioDevice for EchoVirtioBackend {
        fn device_id(&self) -> u16 {
            4
        }
        fn pci_class(&self) -> u32 {
            0x00_ff_00
        }
        fn device_features(&self) -> u64 {
            VIRTIO_COMMON_FEATURES
        }
        fn num_queues(&self) -> u16 {
            1
        }
        fn queue_max_size(&self, _q: u16) -> u16 {
            16
        }
        fn read_config(&self, _offset: u64, data: &mut [u8]) {
            data.fill(0);
        }
        fn activate(&self, ctx: VirtioActivateContext) {
            let cur = self.in_transition.fetch_add(1, Ordering::AcqRel) + 1;
            self.max_concurrent.fetch_max(cur, Ordering::AcqRel);
            std::thread::yield_now();
            if self.fail_next.swap(false, Ordering::AcqRel) {
                self.failed.store(true, Ordering::Release);
            } else {
                if self.active.swap(true, Ordering::AcqRel) {
                    self.double_activates.fetch_add(1, Ordering::Relaxed);
                }
                *self.interrupt.lock().unwrap() = Some(ctx.interrupt);
            }
            self.in_transition.fetch_sub(1, Ordering::AcqRel);
        }
        fn notify_queue(&self, q: u16) {
            if let Some(ref irq) = *self.interrupt.lock().unwrap() {
                irq.notify_queue(q);
            }
        }
        fn reset(&self) {
            let cur = self.in_transition.fetch_add(1, Ordering::AcqRel) + 1;
            self.max_concurrent.fetch_max(cur, Ordering::AcqRel);
            std::thread::yield_now();
            *self.interrupt.lock().unwrap() = None;
            self.active.store(false, Ordering::Release);
            self.failed.store(false, Ordering::Release);
            self.resets.fetch_add(1, Ordering::Relaxed);
            self.in_transition.fetch_sub(1, Ordering::AcqRel);
        }
        fn needs_reset(&self) -> bool {
            self.failed.load(Ordering::Acquire)
        }
    }

    #[test]
    fn virtio_pci_switches_between_legacy_intx_and_msix_and_resets_on_status_zero() {
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 2 * HOST_PAGE_SIZE).unwrap());
        let irq = Arc::new(FakeIrqSink::new());
        let backend = Arc::new(EchoVirtioBackend::new());
        let bdf = PciBdf::new(0, 2, 0); // swizzled INTA# -> INTID_PCIE_INTA + 2 = 38
        let dev = Arc::new(VirtioPciDevice::new(bdf, backend.clone(), mem, irq.clone()));

        let bus = Arc::new(PciBus::new());
        bus.add_device(dev).unwrap();
        let ecam = bus.ecam_device();
        let mmio32 = bus.mmio32_device();
        let mmio64 = bus.mmio64_device();

        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
        let bar0_rel = bus.mapped_bar_ipa(bdf, 0).unwrap() - crate::layout::PCIE_MMIO32_BASE;
        let bar4_rel = bus.mapped_bar_ipa(bdf, 4).unwrap() - crate::layout::PCIE_MMIO64_BASE;

        // Walk PCI capability chain starting at 0x34: 0x40(MSIX) -> 0x50 -> 0x60 -> 0x74 -> 0x84 -> 0.
        let cap0 = ecam.read(PciEcamDevice::encode_offset(bdf, 0x34), 1) as u16;
        assert_eq!(cap0, CAP_MSIX_OFF);
        let cap1 = ecam.read(PciEcamDevice::encode_offset(bdf, cap0 + 1), 1) as u16;
        assert_eq!(cap1, CAP_COMMON_OFF);
        let cap2 = ecam.read(PciEcamDevice::encode_offset(bdf, cap1 + 1), 1) as u16;
        assert_eq!(cap2, CAP_NOTIFY_OFF);
        let cap3 = ecam.read(PciEcamDevice::encode_offset(bdf, cap2 + 1), 1) as u16;
        assert_eq!(cap3, CAP_ISR_OFF);
        let cap4 = ecam.read(PciEcamDevice::encode_offset(bdf, cap3 + 1), 1) as u16;
        assert_eq!(cap4, CAP_DEVICE_OFF);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(bdf, cap4 + 1), 1), 0);

        // Activate device in EDK2 legacy INTx mode (MSI-X disabled).
        mmio64.write(bar4_rel + 0x08, 4, 1);
        mmio64.write(bar4_rel + 0x0c, 4, 1); // VIRTIO_F_VERSION_1
        mmio64.write(bar4_rel + 0x14, 1, 0x0f);

        mmio64.write(bar4_rel + BAR4_NOTIFY_OFF, 2, 0);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: 38, level: true }]);
        // Reading ISR_CFG returns 1 and deasserts INTx SPI 38.
        assert_eq!(mmio64.read(bar4_rel + BAR4_ISR_OFF, 1), 1);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: 38, level: false }]);

        // Now program MSI-X vector 1 and enable MSI-X (Linux path).
        mmio32.write(bar0_rel + 16, 8, GICM_DOORBELL_IPA);
        mmio32.write(bar0_rel + 24, 4, u64::from(MSI_INTID_BASE + 5));
        mmio32.write(bar0_rel + 28, 4, 0); // unmask vector 1
        ecam.write(PciEcamDevice::encode_offset(bdf, CAP_MSIX_OFF + 2), 2, 1 << 15);
        mmio64.write(bar4_rel + 0x16, 2, 0); // queue_select = 0
        mmio64.write(bar4_rel + 0x1a, 2, 1); // queue_msix_vector = 1
        assert_eq!(mmio64.read(bar4_rel + 0x1a, 2), 1);

        mmio64.write(bar4_rel + BAR4_NOTIFY_OFF, 2, 0);
        assert_eq!(
            irq.take_events(),
            vec![IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid: MSI_INTID_BASE + 5 }]
        );

        // STATUS = 0 resets backend and queue vector assignments cleanly.
        mmio64.write(bar4_rel + 0x14, 1, 0);
        assert_eq!(backend.resets.load(Ordering::Relaxed), 1);
        assert_eq!(mmio64.read(bar4_rel + 0x1a, 2), u64::from(VIRTIO_MSI_NO_VECTOR));
    }

    #[test]
    fn enabling_msix_deasserts_pending_legacy_intx_line() {
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 2 * HOST_PAGE_SIZE).unwrap());
        let irq = Arc::new(FakeIrqSink::new());
        let backend = Arc::new(EchoVirtioBackend::new());
        let bdf = PciBdf::new(0, 1, 0); // swizzled INTA# -> INTID_PCIE_INTA + 1 = 37
        let dev = Arc::new(VirtioPciDevice::new(bdf, backend, mem, irq.clone()));

        let bus = Arc::new(PciBus::new());
        bus.add_device(dev).unwrap();
        let ecam = bus.ecam_device();
        let mmio64 = bus.mmio64_device();

        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
        let bar4_rel = bus.mapped_bar_ipa(bdf, 4).unwrap() - crate::layout::PCIE_MMIO64_BASE;

        mmio64.write(bar4_rel + 0x08, 4, 1);
        mmio64.write(bar4_rel + 0x0c, 4, 1);
        mmio64.write(bar4_rel + 0x14, 1, 0x0f);

        // Raise a legacy INTx without clearing ISR_CFG.
        mmio64.write(bar4_rel + BAR4_NOTIFY_OFF, 2, 0);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: 37, level: true }]);

        // Enabling MSI-X in PCI config space must lower the pending legacy SPI 37 line.
        ecam.write(PciEcamDevice::encode_offset(bdf, CAP_MSIX_OFF + 2), 2, 1 << 15);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: 37, level: false }]);
    }

    #[test]
    fn virtio_pci_serializes_concurrent_activate_reset_and_sets_needs_reset_on_failure() {
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 2 * HOST_PAGE_SIZE).unwrap());
        let irq = Arc::new(FakeIrqSink::new());
        let backend = Arc::new(EchoVirtioBackend::new());
        backend.fail_next.store(true, Ordering::Release);
        let bdf = PciBdf::new(0, 3, 0);
        let dev = Arc::new(VirtioPciDevice::new(bdf, backend.clone(), mem, irq.clone()));

        let bus = Arc::new(PciBus::new());
        bus.add_device(dev).unwrap();
        let ecam = bus.ecam_device();
        let mmio64 = bus.mmio64_device();
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
        let rel = bus.mapped_bar_ipa(bdf, 4).unwrap() - crate::layout::PCIE_MMIO64_BASE;

        // 1. Activation failure sets DEVICE_NEEDS_RESET, raises config IRQ, and blocks re-activate until reset.
        mmio64.write(rel + 0x08, 4, 1);
        mmio64.write(rel + 0x0c, 4, 1);
        mmio64.write(rel + 0x14, 1, 0x0f);
        assert_ne!(mmio64.read(rel + 0x14, 1) as u8 & VIRTIO_STATUS_DEVICE_NEEDS_RESET, 0);
        assert!(!irq.take_events().is_empty());
        assert!(!backend.active.load(Ordering::Acquire));
        mmio64.write(rel + 0x14, 1, 0x0f);
        assert!(!backend.active.load(Ordering::Acquire));

        // Reset clears DEVICE_NEEDS_RESET.
        mmio64.write(rel + 0x14, 1, 0);
        assert_eq!(mmio64.read(rel + 0x14, 1), 0);

        // 2. Hammer concurrent activate / guest reset / bus reset / queue config across 4 threads.
        let threads: Vec<_> = (0..4)
            .map(|tid| {
                let mmio = Arc::clone(&mmio64);
                let b = Arc::clone(&bus);
                std::thread::spawn(move || {
                    for i in 0..400u32 {
                        match (tid + i as usize) % 4 {
                            0 => {
                                mmio.write(rel + 0x08, 4, 1);
                                mmio.write(rel + 0x0c, 4, 1);
                                mmio.write(rel + 0x14, 1, 0x0f);
                            }
                            1 => mmio.write(rel + 0x14, 1, 0),
                            2 => {
                                mmio.write(rel + 0x16, 2, 0);
                                mmio.write(rel + 0x18, 2, 16);
                                mmio.write(rel + 0x1c, 2, 1);
                            }
                            _ => b.reset_all(),
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        bus.reset_all();
        assert_eq!(backend.max_concurrent.load(Ordering::Acquire), 1);
        assert_eq!(backend.double_activates.load(Ordering::Acquire), 0);
        assert!(!backend.active.load(Ordering::Acquire));
        assert_eq!(mmio64.read(rel + 0x14, 1), 0);
    }
}
