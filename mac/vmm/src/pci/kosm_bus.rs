// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Native Rust `KosmBusPci` device (`1af4:10f2`, class `08:80:00`, subsys `5258:4b42`,
//! 32 MSI-X vectors) wrapping `guesthouse-kosm-bus-host` directly with zero C FFI and
//! mapping BAR 4 SHM slices directly into Stage-2 guest physical memory.

use std::io;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use guesthouse_kosm_bus_proto::{
    KOSM_BUS_BAR_MMIO, KOSM_BUS_BAR_SHM, KOSM_BUS_BAR0_SIZE, KOSM_BUS_BAR4_DEFAULT_SIZE,
    KOSM_BUS_DOORBELL_BASE, KOSM_BUS_DOORBELL_END, KOSM_BUS_MSIX_PBA_OFFSET, KOSM_BUS_MSIX_TABLE_OFFSET,
    KOSM_BUS_MSIX_VECTORS_DEFAULT, KOSM_BUS_PAGE_SIZE, KOSM_BUS_PCI_CLASS, KOSM_BUS_PCI_DEVICE,
    KOSM_BUS_PCI_REV, KOSM_BUS_PCI_SUBSYS_DEVICE, KOSM_BUS_PCI_SUBSYS_VENDOR, KOSM_BUS_PCI_VENDOR,
    KOSM_BUS_SVC_ADMIN,
};
use kosm_bus_host::{
    AudioConfig, ClockOffsetHandler, FsConfig, HostCallbacks, HostConfig, KOSM_BUS_HOST_SVC_AUDIO,
    KOSM_BUS_HOST_SVC_FS, KOSM_BUS_HOST_SVC_INPUT, KOSM_BUS_HOST_SVC_MEMCTRL, KOSM_BUS_HOST_SVC_NET,
    KOSM_BUS_HOST_SVC_STREAM, KosmBusHost, NetConfig, RaiseMsixHandler,
};

use crate::pci::bus::{BarDef, BarKind, PciBdf, PciDevice};
use crate::pci::msix::{MSIX_CAP_SIZE, MsixState};
use crate::traits::{IrqSink, Stage2Mapper};

const MSIX_CAP_OFFSET: u16 = 0x40;
const PCI_STATUS_CAP_LIST: u16 = 1 << 4;

/// Parse a Kosm-Bus service specification string (e.g. `"input+stream+fs+net+audio"`).
pub fn parse_kosm_bus_services(spec: &str) -> Result<u32, String> {
    parse_service_mask(spec)
}

/// Parse a Kosm-Bus service bitmask from a delimited list of service names
/// (`input`, `fs`, `stream`, `net`, `audio`, `memctrl`).
pub fn parse_service_mask(spec: &str) -> Result<u32, String> {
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

/// Configuration for creating a native [`KosmBusPci`] hub with full Wave 2 services.
pub struct KosmBusPciConfig {
    pub bdf: PciBdf,
    pub run_dir: PathBuf,
    pub service_mask: u32,
    pub fs: Option<FsConfig>,
    pub net: Option<NetConfig>,
    pub audio: Option<AudioConfig>,
    pub clock_offset: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
}

struct MappedShmSlice {
    ptr: NonNull<u8>,
    size: usize,
    bar4_offset: u64,
    writable: bool,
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
    /// Create a native `KosmBusPci` hub at `bdf` (typically `00:10.1`) rooted in `run_dir`
    /// using default Wave 2 service configs.
    pub fn create(
        bdf: PciBdf,
        run_dir: PathBuf,
        service_mask: u32,
        irq_sink: Arc<dyn IrqSink>,
        stage2: Arc<dyn Stage2Mapper>,
        clock_offset: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> io::Result<Self> {
        Self::create_with_config(
            KosmBusPciConfig {
                bdf,
                run_dir,
                service_mask,
                fs: None,
                net: None,
                audio: None,
                clock_offset: Some(clock_offset),
            },
            irq_sink,
            stage2,
        )
    }

    /// Create a native `KosmBusPci` hub with explicit [`KosmBusPciConfig`] (FS, Net, Audio,
    /// and live vTimer clock-offset callback).
    pub fn create_with_config(
        cfg: KosmBusPciConfig,
        irq_sink: Arc<dyn IrqSink>,
        stage2: Arc<dyn Stage2Mapper>,
    ) -> io::Result<Self> {
        Self::create_with_helpers(cfg, None, None, irq_sink, stage2)
    }

    pub fn create_with_helpers(
        cfg: KosmBusPciConfig,
        net_helper_socket: Option<&std::path::Path>,
        audio_helper_socket: Option<&std::path::Path>,
        irq_sink: Arc<dyn IrqSink>,
        stage2: Arc<dyn Stage2Mapper>,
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
        let clock_offset = match cfg.clock_offset {
            Some(f) => ClockOffsetHandler::Rust(f),
            None => ClockOffsetHandler::None,
        };
        let callbacks = HostCallbacks {
            raise_msix: RaiseMsixHandler::Rust(Arc::new(move |vec| {
                msix_cb.raise(vec as u16, irq_cb.as_ref());
            })),
            clock_offset,
        };

        let host = KosmBusHost::create_with_helpers(
            HostConfig {
                run_dir: cfg.run_dir,
                service_mask: cfg.service_mask,
                callbacks,
                fs: cfg.fs,
                net: cfg.net,
                audio: cfg.audio,
            },
            net_helper_socket,
            audio_helper_socket,
        )?;

        let mut slices = Vec::with_capacity(host.slices().len());
        for s in host.slices() {
            if s.fd < 0 || s.size == 0 {
                continue;
            }
            if s.bar4_offset.checked_add(s.size).is_none_or(|end| end > KOSM_BUS_BAR4_DEFAULT_SIZE) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("kosm-bus slice {}/{} exceeds BAR 4 aperture", s.service_id, s.slice_id),
                ));
            }
            let size = usize::try_from(s.size)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "slice size overflows usize"))?;
            // Map the Kosm-Bus admin descriptor/telemetry slice read-only in Stage-2 (and in this
            // host Stage-2 mapping) so an untrusted guest cannot mutate host-authored admin state.
            let writable = s.service_id != KOSM_BUS_SVC_ADMIN;
            let prot = if writable { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
            // SAFETY: `s.fd` is a valid SHM file descriptor owned by `host` for the lifetime of `Self`.
            let raw = unsafe { libc::mmap(core::ptr::null_mut(), size, prot, libc::MAP_SHARED, s.fd, 0) };
            if raw == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let ptr = NonNull::new(raw.cast::<u8>())
                .ok_or_else(|| io::Error::other("mmap returned null for kosm-bus slice"))?;
            slices.push(MappedShmSlice { ptr, size, bar4_offset: s.bar4_offset, writable });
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
            bdf: cfg.bdf,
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

    /// Read and/or update the atomic Kosm-Audio mixer `(level_0_255, muted)`.
    /// Returns `None` when the Audio service is not active on this hub.
    pub fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Option<(u8, bool)> {
        match desired {
            Some((level, muted)) => self.host.audio_mixer(true, level, muted),
            None => self.host.audio_mixer(false, 0, false),
        }
    }

    /// Underlying [`KosmBusHost`] reference.
    pub fn host(&self) -> &KosmBusHost {
        &self.host
    }

    fn unmap_bar4_locked(&self, mapped_ipa: &mut Option<u64>) {
        if let Some(old_base) = mapped_ipa.take() {
            for slice in self.slices.iter().rev() {
                if let Some(slice_ipa) = old_base.checked_add(slice.bar4_offset) {
                    let _ = self.stage2.unmap(slice_ipa, slice.size);
                }
            }
        }
    }
}

impl Drop for KosmBusPci {
    fn drop(&mut self) {
        let mut guard = self.mapped_bar4_ipa.lock().unwrap_or_else(|e| e.into_inner());
        self.unmap_bar4_locked(&mut guard);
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
        let mut guard = self.mapped_bar4_ipa.lock().unwrap_or_else(|e| e.into_inner());
        self.unmap_bar4_locked(&mut guard);
        for (idx, slice) in self.slices.iter().enumerate() {
            let Some(slice_ipa) = ipa.checked_add(slice.bar4_offset) else {
                eprintln!(
                    "guesthouse-vmm: kosm-bus BAR 4 slice offset overflow at base 0x{ipa:x} + 0x{:x}",
                    slice.bar4_offset
                );
                for prev in self.slices[..idx].iter().rev() {
                    if let Some(prev_ipa) = ipa.checked_add(prev.bar4_offset) {
                        let _ = self.stage2.unmap(prev_ipa, prev.size);
                    }
                }
                return;
            };
            if let Err(err) = self.stage2.map(slice.ptr.as_ptr(), slice_ipa, slice.size, slice.writable) {
                eprintln!("guesthouse-vmm: kosm-bus BAR 4 slice map at 0x{slice_ipa:x} failed: {err}");
                for prev in self.slices[..idx].iter().rev() {
                    if let Some(prev_ipa) = ipa.checked_add(prev.bar4_offset) {
                        let _ = self.stage2.unmap(prev_ipa, prev.size);
                    }
                }
                return;
            }
        }
        *guard = Some(ipa);
    }

    fn on_bar_unmapped(&self, bar: u8, _old_ipa: u64) {
        if bar != KOSM_BUS_BAR_SHM {
            return;
        }
        let mut guard = self.mapped_bar4_ipa.lock().unwrap_or_else(|e| e.into_inner());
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
        assert_eq!(mmio32.read(rel + u64::from(KOSM_BUS_REG_MAGIC), 4), u64::from(KOSM_BUS_MAGIC));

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
        // Audio is not enabled in input+stream, so audio_mixer returns None.
        assert_eq!(kb.audio_mixer(None), None);

        bus.reset_all();
        assert!(stage2.mappings().is_empty());
    }

    #[test]
    fn parse_service_mask_supports_all_wave2_services_and_delimiters() {
        let all = parse_service_mask("input+stream,fs:net|audio memctrl").unwrap();
        assert_eq!(
            all,
            KOSM_BUS_HOST_SVC_INPUT
                | KOSM_BUS_HOST_SVC_STREAM
                | KOSM_BUS_HOST_SVC_FS
                | KOSM_BUS_HOST_SVC_NET
                | KOSM_BUS_HOST_SVC_AUDIO
                | KOSM_BUS_HOST_SVC_MEMCTRL
        );
        assert_eq!(
            parse_kosm_bus_services("fs+net+audio").unwrap(),
            KOSM_BUS_HOST_SVC_FS | KOSM_BUS_HOST_SVC_NET | KOSM_BUS_HOST_SVC_AUDIO
        );
        assert_eq!(parse_service_mask("").unwrap(), 0);
        assert!(parse_service_mask("input+bogus").is_err());
    }

    #[test]
    fn kosm_bus_pci_full_wave2_services_stage2_slices_and_audio_mixer_roundtrip() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let share_dir = tempfile::tempdir_in("/tmp").unwrap();
        let irq = Arc::new(FakeIrqSink::new());
        let stage2 = Arc::new(FakeStage2Mapper::new());
        let bdf = PciBdf::new(0, 0x10, 1);

        let mask = parse_service_mask("input+stream+fs+net+audio").unwrap();
        let kb = Arc::new(
            KosmBusPci::create_with_config(
                KosmBusPciConfig {
                    bdf,
                    run_dir: dir.path().to_path_buf(),
                    service_mask: mask,
                    fs: Some(FsConfig {
                        share_path: share_dir.path().to_path_buf(),
                        fsd_bin: None,
                        tag: "guesthouse-fs".to_string(),
                        cache_ms: 5000,
                        writable: true,
                        project: false,
                        noflush: false,
                        quarantine: false,
                        fs_supervisor_socket: None,
                    }),
                    net: Some(NetConfig {
                        mac: [0x52, 0x54, 0x00, 0xab, 0xcd, 0xef],
                        num_queues: 2,
                        mtu: 32_768,
                        host_loopback: false,
                        host_fwds: Vec::new(),
                        guest_fwds: Vec::new(),
                    }),
                    audio: Some(AudioConfig {
                        sample_rate: 48_000,
                        channels: 2,
                        initial_volume: 204,
                        initial_muted: false,
                        enable_capture: false,
                    }),
                    clock_offset: Some(Arc::new(|| 0x5678)),
                },
                irq.clone(),
                stage2.clone(),
            )
            .unwrap(),
        );

        // Audio mixer roundtrip covers full 0..=255 volume range and mute flag.
        assert_eq!(kb.audio_mixer(None), Some((204, false)));
        assert_eq!(kb.audio_mixer(Some((128, true))), Some((128, true)));
        assert_eq!(kb.audio_mixer(None), Some((128, true)));
        assert_eq!(kb.audio_mixer(Some((255, false))), Some((255, false)));
        assert_eq!(kb.audio_mixer(None), Some((255, false)));

        let bus = Arc::new(PciBus::new());
        bus.add_device(kb.clone()).unwrap();
        let ecam = bus.ecam_device();
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));

        // 7 BAR 4 slices: input, fs, vdec, stream, net, audio, admin.
        assert_eq!(stage2.mappings().len(), 7);

        bus.reset_all();
        assert!(stage2.mappings().is_empty());
    }

    #[test]
    fn t_admin_ro_maps_admin_slice_readonly_and_service_slices_writable() {
        use guesthouse_kosm_bus_proto::{KOSM_BUS_BAR4_ADMIN_OFFSET, KOSM_BUS_BAR4_ADMIN_SIZE};

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let irq = Arc::new(FakeIrqSink::new());
        let stage2 = Arc::new(FakeStage2Mapper::new());
        let bdf = PciBdf::new(0, 0x10, 1);

        let mask = parse_kosm_bus_services("input+stream").unwrap();
        let kb = Arc::new(
            KosmBusPci::create(bdf, dir.path().to_path_buf(), mask, irq, stage2.clone(), Arc::new(|| 0x1234))
                .unwrap(),
        );

        let bus = Arc::new(PciBus::new());
        bus.add_device(kb).unwrap();
        let ecam = bus.ecam_device();
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));

        let bar4_ipa = bus.mapped_bar_ipa(bdf, KOSM_BUS_BAR_SHM).expect("BAR 4 mapped");
        let admin_ipa = bar4_ipa + KOSM_BUS_BAR4_ADMIN_OFFSET;
        let mappings = stage2.mappings();
        assert_eq!(mappings.len(), 4);

        let mut saw_admin = false;
        let mut writable_count = 0usize;
        for &(_, ipa, size, writable) in &mappings {
            if ipa == admin_ipa {
                assert_eq!(size, KOSM_BUS_BAR4_ADMIN_SIZE as usize);
                assert!(!writable, "admin slice must be mapped read-only in Stage-2");
                saw_admin = true;
            } else {
                assert!(writable, "service slice at 0x{ipa:x} must remain writable");
                writable_count += 1;
            }
        }
        assert!(saw_admin, "admin slice must be present in Stage-2 mappings");
        assert_eq!(writable_count, 3);

        bus.reset_all();
        assert!(stage2.mappings().is_empty());
    }

    #[test]
    fn t_bar_race_concurrent_command_and_bar4_toggles_keep_stage2_consistent() {
        use crate::layout::PCIE_MMIO64_BASE;
        use guesthouse_kosm_bus_proto::KOSM_BUS_BAR4_ADMIN_OFFSET;

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let irq = Arc::new(FakeIrqSink::new());
        let stage2 = Arc::new(FakeStage2Mapper::new());
        let bdf = PciBdf::new(0, 0x10, 1);

        let mask = parse_kosm_bus_services("input+stream").unwrap();
        let kb = Arc::new(
            KosmBusPci::create(bdf, dir.path().to_path_buf(), mask, irq, stage2.clone(), Arc::new(|| 0))
                .unwrap(),
        );
        let expected_slices: Vec<(u64, usize, bool)> =
            kb.slices.iter().map(|s| (s.bar4_offset, s.size, s.writable)).collect();
        assert_eq!(expected_slices.len(), 4);

        let bus = Arc::new(PciBus::new());
        bus.add_device(kb).unwrap();
        let ecam = bus.ecam_device();

        let bar4_a = PCIE_MMIO64_BASE + 0x0400_0000;
        let bar4_b = PCIE_MMIO64_BASE + 0x0800_0000;
        let cmd_off = PciEcamDevice::encode_offset(bdf, 0x04);
        let bar4_lo_off = PciEcamDevice::encode_offset(bdf, 0x20);
        let bar4_hi_off = PciEcamDevice::encode_offset(bdf, 0x24);
        ecam.write(bar4_lo_off, 4, bar4_a & 0xffff_ffff);
        ecam.write(bar4_hi_off, 4, bar4_a >> 32);

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let ecam1 = Arc::clone(&ecam);
        let b1 = Arc::clone(&barrier);
        let t_cmd = std::thread::spawn(move || {
            b1.wait();
            for i in 0..100_000u32 {
                let cmd = if i % 2 == 0 { u64::from(PCI_COMMAND_MEMORY) } else { 0 };
                ecam1.write(cmd_off, 2, cmd);
            }
        });

        let ecam2 = Arc::clone(&ecam);
        let b2 = Arc::clone(&barrier);
        let t_bar = std::thread::spawn(move || {
            b2.wait();
            for i in 0..100_000u32 {
                let target = if i % 2 == 0 { bar4_a } else { bar4_b };
                ecam2.write(bar4_lo_off, 4, target & 0xffff_ffff);
            }
        });

        t_cmd.join().unwrap();
        t_bar.join().unwrap();

        let mapped_ipa = bus.mapped_bar_ipa(bdf, KOSM_BUS_BAR_SHM);
        let mut actual: Vec<(u64, usize, bool)> =
            stage2.mappings().into_iter().map(|(_, ipa, size, w)| (ipa, size, w)).collect();
        actual.sort_by_key(|&(ipa, _, _)| ipa);

        match mapped_ipa {
            Some(base) => {
                let mut expected: Vec<(u64, usize, bool)> =
                    expected_slices.iter().map(|&(off, size, w)| (base + off, size, w)).collect();
                expected.sort_by_key(|&(ipa, _, _)| ipa);
                assert_eq!(actual, expected);
                assert!(actual.iter().any(|&(ipa, _, w)| ipa == base + KOSM_BUS_BAR4_ADMIN_OFFSET && !w));
            }
            None => {
                assert!(actual.is_empty(), "Stage-2 must be empty when BAR 4 is unmapped: {actual:?}");
            }
        }
        assert_eq!(bus.live_snapshot_count(), 1);

        bus.reset_all();
        assert!(stage2.mappings().is_empty());
    }

    #[test]
    fn t_bar_race_partial_map_failure_rolls_back_all_prior_slices() {
        use guesthouse_hvf_sys::HvError;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FailingStage2Mapper {
            inner: FakeStage2Mapper,
            fail_on_call: AtomicUsize,
            map_calls: AtomicUsize,
        }

        impl FailingStage2Mapper {
            fn new(fail_on_call: usize) -> Self {
                Self {
                    inner: FakeStage2Mapper::new(),
                    fail_on_call: AtomicUsize::new(fail_on_call),
                    map_calls: AtomicUsize::new(0),
                }
            }

            fn reset_fail(&self, next_fail: usize) {
                self.map_calls.store(0, Ordering::SeqCst);
                self.fail_on_call.store(next_fail, Ordering::SeqCst);
            }
        }

        impl Stage2Mapper for FailingStage2Mapper {
            fn map(&self, host_ptr: *mut u8, ipa: u64, size: usize, writable: bool) -> Result<(), HvError> {
                let call = self.map_calls.fetch_add(1, Ordering::SeqCst);
                if call == self.fail_on_call.load(Ordering::SeqCst) {
                    return Err(HvError::NoResources);
                }
                self.inner.map(host_ptr, ipa, size, writable)
            }

            fn unmap(&self, ipa: u64, size: usize) -> Result<(), HvError> {
                self.inner.unmap(ipa, size)
            }
        }

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let irq = Arc::new(FakeIrqSink::new());
        let stage2 = Arc::new(FailingStage2Mapper::new(0));
        let bdf = PciBdf::new(0, 0x10, 1);

        let mask = parse_kosm_bus_services("input+stream").unwrap();
        let kb = Arc::new(
            KosmBusPci::create(bdf, dir.path().to_path_buf(), mask, irq, stage2.clone(), Arc::new(|| 0))
                .unwrap(),
        );
        let num_slices = kb.slices.len();
        assert_eq!(num_slices, 4);

        let bus = Arc::new(PciBus::new());
        bus.add_device(kb).unwrap();
        let ecam = bus.ecam_device();
        let cmd_off = PciEcamDevice::encode_offset(bdf, 0x04);

        // Fail mapping on slice k = 0, 1, 2, 3 -> slices 0..k must all be rolled back cleanly.
        for k in 0..num_slices {
            stage2.reset_fail(k);
            ecam.write(cmd_off, 2, u64::from(PCI_COMMAND_MEMORY));
            assert!(
                stage2.inner.mappings().is_empty(),
                "failed map of slice {k} leaked partial Stage-2 mappings: {:?}",
                stage2.inner.mappings()
            );
            // Disable cleanly (must not fail or touch unmapped ranges).
            ecam.write(cmd_off, 2, 0);
            assert!(stage2.inner.mappings().is_empty());
        }

        // Clearing failure allows all 4 slices to map cleanly.
        stage2.reset_fail(usize::MAX);
        ecam.write(cmd_off, 2, u64::from(PCI_COMMAND_MEMORY));
        assert_eq!(stage2.inner.mappings().len(), num_slices);

        bus.reset_all();
        assert!(stage2.inner.mappings().is_empty());
    }
}
