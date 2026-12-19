// SPDX-License-Identifier: GPL-2.0-or-later
//! Native Rust `KosmBusPci` device (`1af4:10f2`, class `08:80:00`, subsys `5258:4b42`,
//! 32 MSI-X vectors) wrapping `guesthouse-kosm-bus-host` directly with zero C FFI and
//! mapping BAR 4 SHM slices directly into Stage-2 guest physical memory.

use std::io;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR_MMIO, KOSM_BUS_BAR_SHM, KOSM_BUS_BAR0_SIZE, KOSM_BUS_BAR4_DEFAULT_SIZE,
    KOSM_BUS_DOORBELL_BASE, KOSM_BUS_DOORBELL_END, KOSM_BUS_MSIX_PBA_OFFSET,
    KOSM_BUS_MSIX_TABLE_OFFSET, KOSM_BUS_MSIX_VECTORS_DEFAULT, KOSM_BUS_PAGE_SIZE,
    KOSM_BUS_PCI_CLASS, KOSM_BUS_PCI_DEVICE, KOSM_BUS_PCI_REV, KOSM_BUS_PCI_SUBSYS_DEVICE,
    KOSM_BUS_PCI_SUBSYS_VENDOR, KOSM_BUS_PCI_VENDOR,
};
use kosm_bus_host::{
    ClockOffsetHandler, HostCallbacks, HostConfig, KOSM_BUS_HOST_SVC_AUDIO,
    KOSM_BUS_HOST_SVC_FS, KOSM_BUS_HOST_SVC_INPUT, KOSM_BUS_HOST_SVC_MEMCTRL,
    KOSM_BUS_HOST_SVC_NET, KOSM_BUS_HOST_SVC_STREAM, KosmBusHost, RaiseMsixHandler,
};

use crate::pci::bus::{BarDef, BarKind, PciBdf, PciDevice};
use crate::pci::msix::{MSIX_CAP_SIZE, MsixState};
use crate::traits::{IrqSink, Stage2Mapper};

const MSIX_CAP_OFFSET: u16 = 0x40;
const PCI_STATUS_CAP_LIST: u16 = 1 << 4;

/// Parse a Kosm-Bus service specification string (e.g. `"input+stream"`).
pub fn parse_kosm_bus_services(spec: &str) -> Result<u32, String> {
    let mut mask = 0u32;
    for token in spec.split(['+', ',', ':', '|', ' ', '\t']).filter(|s| !s.is_empty()) {
        match token {
            "input" => mask |= KOSM_BUS_HOST_SVC_INPUT,
            "fs" => mask |= KOSM_BUS_HOST_SVC_FS,
            "stream" => mask |= KOSM_BUS_HOST_SVC_STREAM,
            "net" => mask |= KOSM_BUS_HOST_SVC_NET,
            "audio" => mask |= KOSM_BUS_HOST_SVC_AUDIO,
            "memctrl" => mask |= KOSM_BUS_HOST_SVC_MEMCTRL,
            other => {
                return Err(format!(
                    "kosm-bus: unknown service '{other}' (expected input, fs, stream, net, audio, memctrl)"
                ));
            }
        }
    }
    Ok(mask)
}

struct MappedShmSlice {
    ptr: NonNull<u8>,
    size: usize,
    bar4_offset: u64,
}

// SAFETY: `MappedShmSlice` owns its `MAP_SHARED` mapping and keeps it alive until Drop.
unsafe impl Send for MappedShmSlice {}
unsafe impl Sync for MappedShmSlice {}

impl Drop for MappedShmSlice {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `size` originated from `libc::mmap`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.size);
        }
    }
}

/// Native Rust Kosm-Bus PCIe hub (`00:10.1`, PCI `1af4:10f2`).
pub struct KosmBusPci {
    bdf: PciBdf,
    header: [u8; 64],
    bars: [BarDef; 2],
    host: KosmBusHost,
    msix: Arc<MsixState>,
    irq_sink: Arc<dyn IrqSink>,
    stage2: Arc<dyn Stage2Mapper>,
    slices: Vec<MappedShmSlice>,
    mapped_bar4_ipa: Mutex<Option<u64>>,
}

impl KosmBusPci {
    /// Create a native `KosmBusPci` hub at `bdf` (typically `00:10.1`) rooted in `run_dir`.
    pub fn create(
        bdf: PciBdf,
        run_dir: PathBuf,
        service_mask: u32,
        irq_sink: Arc<dyn IrqSink>,
        stage2: Arc<dyn Stage2Mapper>,
        clock_offset: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> io::Result<Self> {
        let msix = Arc::new(MsixState::new(
            KOSM_BUS_MSIX_VECTORS_DEFAULT as u16,
            KOSM_BUS_BAR_MMIO,
            KOSM_BUS_MSIX_TABLE_OFFSET,
            KOSM_BUS_BAR_MMIO,
            KOSM_BUS_MSIX_PBA_OFFSET,
        ));

        let msix_cb = Arc::clone(&msix);
        let irq_cb = Arc::clone(&irq_sink);
        let callbacks = HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
                msix_cb.raise(vec as u16, irq_cb.as_ref());
            })),
            clock_offset: ClockOffsetHandler::Rust(clock_offset),
        };

        let host = KosmBusHost::create(HostConfig { run_dir, service_mask, callbacks })?;

        let mut slices = Vec::with_capacity(host.slices().len());
        for s in host.slices() {
            if s.fd < 0 || s.size == 0 {
                continue;
            }
            if s.bar4_offset.checked_add(s.size).is_none_or(|end| end > KOSM_BUS_BAR4_DEFAULT_SIZE) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "kosm-bus slice {}/{} exceeds BAR 4 aperture",
                        s.service_id, s.slice_id
                    ),
                ));
            }
            let size = usize::try_from(s.size)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "slice size overflows usize"))?;
            // SAFETY: `s.fd` is a valid SHM file descriptor owned by `host` for the lifetime of `Self`.
            let raw = unsafe {
                libc::mmap(
                    core::ptr::null_mut(),
                    size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    s.fd,
                    0,
                )
            };
            if raw == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let ptr = NonNull::new(raw.cast::<u8>())
                .ok_or_else(|| io::Error::other("mmap returned null for kosm-bus slice"))?;
            slices.push(MappedShmSlice { ptr, size, bar4_offset: s.bar4_offset });
        }

        let mut header = [0u8; 64];
        header[0x00..0x02].copy_from_slice(&KOSM_BUS_PCI_VENDOR.to_le_bytes());
        header[0x02..0x04].copy_from_slice(&KOSM_BUS_PCI_DEVICE.to_le_bytes());
        header[0x06..0x08].copy_from_slice(&PCI_STATUS_CAP_LIST.to_le_bytes());
        header[0x08] = KOSM_BUS_PCI_REV;
        header[0x09] = (KOSM_BUS_PCI_CLASS & 0xff) as u8;
        header[0x0a] = ((KOSM_BUS_PCI_CLASS >> 8) & 0xff) as u8;
        header[0x0b] = ((KOSM_BUS_PCI_CLASS >> 16) & 0xff) as u8;
        header[0x0e] = 0x00;
        header[0x2c..0x2e].copy_from_slice(&KOSM_BUS_PCI_SUBSYS_VENDOR.to_le_bytes());
        header[0x2e..0x30].copy_from_slice(&KOSM_BUS_PCI_SUBSYS_DEVICE.to_le_bytes());
        header[0x34] = MSIX_CAP_OFFSET as u8;

        let bars = [
            BarDef {
                index: KOSM_BUS_BAR_MMIO,
                size: u64::from(KOSM_BUS_BAR0_SIZE),
                kind: BarKind::Mem64 { prefetchable: false },
            },
            BarDef {
                index: KOSM_BUS_BAR_SHM,
                size: KOSM_BUS_BAR4_DEFAULT_SIZE,
                kind: BarKind::Mem64 { prefetchable: true },
            },
        ];

        Ok(Self {
            bdf,
            header,
            bars,
            host,
            msix,
            irq_sink,
            stage2,
            slices,
            mapped_bar4_ipa: Mutex::new(None),
        })
    }

    /// Forward VM pause/resume state changes to the underlying [`KosmBusHost`].
    pub fn vm_state_change(&self, running: bool) {
        self.host.vm_state_change(running);
    }

    /// Underlying [`KosmBusHost`] reference.
    pub fn host(&self) -> &KosmBusHost {
        &self.host
    }

    fn unmap_bar4_locked(&self, mapped_ipa: &mut Option<u64>) {
        if let Some(old_base) = mapped_ipa.take() {
            for slice in &self.slices {
                let _ = self.stage2.unmap(old_base + slice.bar4_offset, slice.size);
            }
        }
    }
}

impl Drop for KosmBusPci {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.mapped_bar4_ipa.lock() {
            self.unmap_bar4_locked(&mut guard);
        }
    }
}

impl PciDevice for KosmBusPci {
    fn bdf(&self) -> PciBdf {
        self.bdf
    }

    fn config_read(&self, offset: u16, size: usize) -> u64 {
        if offset < 64 {
            crate::pci::read_le_bytes(&self.header, usize::from(offset), size)
        } else if (MSIX_CAP_OFFSET..MSIX_CAP_OFFSET + MSIX_CAP_SIZE).contains(&offset) {
            self.msix.cap_read(offset - MSIX_CAP_OFFSET, size, 0)
        } else {
            0
        }
    }

    fn config_write(&self, offset: u16, size: usize, val: u64) {
        if (MSIX_CAP_OFFSET..MSIX_CAP_OFFSET + MSIX_CAP_SIZE).contains(&offset) {
            self.msix.cap_write(offset - MSIX_CAP_OFFSET, size, val, self.irq_sink.as_ref());
        }
    }

    fn bar_defs(&self) -> &[BarDef] {
        &self.bars
    }

    fn bar_read(&self, bar: u8, offset: u64, size: usize) -> u64 {
        if bar != KOSM_BUS_BAR_MMIO {
            return 0;
        }
        let page0_end = u64::from(KOSM_BUS_PAGE_SIZE);
        let db_base = u64::from(KOSM_BUS_DOORBELL_BASE);
        let db_end = u64::from(KOSM_BUS_DOORBELL_END);
        let msix_tbl = u64::from(KOSM_BUS_MSIX_TABLE_OFFSET);
        let msix_pba = u64::from(KOSM_BUS_MSIX_PBA_OFFSET);

        if offset < page0_end {
            self.host.mmio_read(offset, size as u32)
        } else if (db_base..db_end).contains(&offset) {
            0
        } else if (msix_tbl..msix_tbl + self.msix.table_size()).contains(&offset) {
            self.msix.table_read(offset - msix_tbl, size)
        } else if (msix_pba..msix_pba + self.msix.pba_size()).contains(&offset) {
            self.msix.pba_read(offset - msix_pba, size)
        } else {
            0
        }
    }

    fn bar_write(&self, bar: u8, offset: u64, size: usize, val: u64) {
        if bar != KOSM_BUS_BAR_MMIO {
            return;
        }
        let db_end = u64::from(KOSM_BUS_DOORBELL_END);
        let msix_tbl = u64::from(KOSM_BUS_MSIX_TABLE_OFFSET);

        if offset < db_end {
            // `KosmBusHost::mmio_write` handles both Page 0 registers and Pages 1..16 doorbells.
            self.host.mmio_write(offset, val, size as u32);
        } else if (msix_tbl..msix_tbl + self.msix.table_size()).contains(&offset) {
            self.msix.table_write(offset - msix_tbl, size, val, self.irq_sink.as_ref());
        }
    }

    fn on_bar_mapped(&self, bar: u8, ipa: u64) {
        if bar != KOSM_BUS_BAR_SHM {
            return;
        }
        let mut guard = self.mapped_bar4_ipa.lock().unwrap();
        self.unmap_bar4_locked(&mut guard);
        for slice in &self.slices {
            if let Err(err) = self.stage2.map(slice.ptr.as_ptr(), ipa + slice.bar4_offset, slice.size, true) {
                eprintln!(
                    "guesthouse-vmm: kosm-bus BAR 4 slice map at 0x{:x} failed: {err}",
                    ipa + slice.bar4_offset
                );
            }
        }
        *guard = Some(ipa);
    }

    fn on_bar_unmapped(&self, bar: u8, _old_ipa: u64) {
        if bar != KOSM_BUS_BAR_SHM {
            return;
        }
        let mut guard = self.mapped_bar4_ipa.lock().unwrap();
        self.unmap_bar4_locked(&mut guard);
    }

    fn reset(&self) {
        self.msix.reset();
        self.host.reset();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::gic::{FakeIrqSink, IrqEvent};
    use crate::layout::{GICM_DOORBELL_IPA, MSI_INTID_BASE};
    use crate::mem::FakeStage2Mapper;
    use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBus};
    use crate::pci::ecam::PciEcamDevice;
    use guesthouse_kosm_bus_proto::{KOSM_BUS_MAGIC, KOSM_BUS_REG_MAGIC};

    #[test]
    fn kosm_bus_pci_maps_bar4_slices_in_stage2_and_raises_msix_on_resume() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let irq = Arc::new(FakeIrqSink::new());
        let stage2 = Arc::new(FakeStage2Mapper::new());
        let bdf = PciBdf::new(0, 0x10, 1);

        let mask = parse_kosm_bus_services("input+stream").unwrap();
        let kb = Arc::new(
            KosmBusPci::create(
                bdf,
                dir.path().to_path_buf(),
                mask,
                irq.clone(),
                stage2.clone(),
                Arc::new(|| 0x1234),
            )
            .unwrap(),
        );

        let bus = Arc::new(PciBus::new());
        bus.add_device(kb.clone()).unwrap();
        let ecam = bus.ecam_device();
        let mmio32 = bus.mmio32_device();

        // Enable MEMORY decoding -> BAR 0 MMIO active and BAR 4 slices mapped in Stage-2.
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));

        // 4 slices: input, vdec, stream, admin.
        assert_eq!(stage2.mappings().len(), 4);

        // Read KOSM_BUS_REG_MAGIC via BAR 0 MMIO.
        let bar0_ipa = bus.mapped_bar_ipa(bdf, 0).unwrap();
        let rel = bar0_ipa - crate::layout::PCIE_MMIO32_BASE;
        assert_eq!(
            mmio32.read(rel + u64::from(KOSM_BUS_REG_MAGIC), 4),
            u64::from(KOSM_BUS_MAGIC)
        );

        // Configure MSI-X vector 0 (admin) and enable MSI-X.
        let tbl = rel + u64::from(KOSM_BUS_MSIX_TABLE_OFFSET);
        mmio32.write(tbl, 8, GICM_DOORBELL_IPA);
        mmio32.write(tbl + 8, 4, u64::from(MSI_INTID_BASE));
        mmio32.write(tbl + 12, 4, 0); // unmask vector 0
        ecam.write(PciEcamDevice::encode_offset(bdf, MSIX_CAP_OFFSET + 2), 2, 1 << 15);

        kb.vm_state_change(false);
        kb.vm_state_change(true);
        assert_eq!(
            irq.take_events(),
            vec![IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid: MSI_INTID_BASE }]
        );

        bus.reset_all();
        assert!(stage2.mappings().is_empty());
    }
}
