// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[cfg(target_os = "macos")]
#[test]
fn profil_b_multifunc_topology_and_pause_resume_clock_resync() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use guesthouse_kosm_bus_proto::KOSM_BUS_MSIX_TABLE_OFFSET;
    use kosm_bus_host::{AudioConfig, NetConfig};

    use crate::gic::{FakeIrqSink, IrqEvent};
    use crate::layout::{GICM_DOORBELL_IPA, HOST_PAGE_SIZE, MSI_INTID_BASE, PCIE_MMIO32_BASE, RAM_BASE};
    use crate::mem::{FakeStage2Mapper, GuestMemory};
    use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBus, PciHostBridge};
    use crate::pci::ecam::PciEcamDevice;
    use crate::pci::kosm_bus::{KosmBusPci, KosmBusPciConfig, parse_service_mask};
    use crate::pci::pvg_fwd::{
        PVG_FWD_CLOCK, PVG_FWD_DOORBELL, PVG_FWD_HELLO, PVG_FWD_KOSM_ONLY_BIT, PVG_FWD_KOSM_PAGE,
        PVG_FWD_KOSM_READY_BIT, PVG_FWD_KOSM_SETUP, PVG_FWD_MESSAGE_BYTES, PVG_FWD_RANGE, PVG_FWD_READY,
        PVG_FWD_SETUP_KOSM, PvgFwdConfig, PvgFwdMessage, PvgFwdPci,
    };
    use crate::psci::PsciCoordinator;
    use crate::vcpu::{VmSyncState, host_counter_ticks};
    use crate::virtio::{VirtioBalloonDevice, VirtioPciDevice};

    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 16 * HOST_PAGE_SIZE).unwrap());
    let irq = Arc::new(FakeIrqSink::new());
    let stage2 = Arc::new(FakeStage2Mapper::new());

    let initial_offset = host_counter_ticks();
    let sync = Arc::new(VmSyncState::new(1, initial_offset));
    let psci = PsciCoordinator::new(1, Arc::new(|| {}));
    sync.set_parked(0, true);

    let (clk_tx, clk_rx) = std::sync::mpsc::channel();
    let (vmm_stream, mut helper_stream) = UnixStream::pair().unwrap();
    let helper = thread::spawn(move || {
        let read_msg = |s: &mut UnixStream| -> Option<PvgFwdMessage> {
            let mut buf = [0u8; PVG_FWD_MESSAGE_BYTES];
            s.read_exact(&mut buf).ok()?;
            Some(PvgFwdMessage::from_wire(&buf))
        };
        assert_eq!(read_msg(&mut helper_stream).unwrap().kind, PVG_FWD_HELLO);
        assert_eq!(read_msg(&mut helper_stream).unwrap().kind, PVG_FWD_RANGE);
        let ready = PvgFwdMessage {
            kind: PVG_FWD_READY,
            arg: 0,
            a: 1920 | (1080u64 << 32),
            b: 0,
            c: PVG_FWD_KOSM_READY_BIT | PVG_FWD_KOSM_ONLY_BIT,
        };
        helper_stream.write_all(&ready.to_wire()).unwrap();

        assert_eq!(read_msg(&mut helper_stream).unwrap().kind, PVG_FWD_DOORBELL);
        let init_clk = read_msg(&mut helper_stream).unwrap();
        assert_eq!(init_clk.kind, PVG_FWD_CLOCK);
        assert_eq!(init_clk.a, initial_offset);

        // Setup sequence sends CLOCK + SETUP_KOSM.
        let setup_clk = read_msg(&mut helper_stream).unwrap();
        assert_eq!(setup_clk.kind, PVG_FWD_CLOCK);
        assert_eq!(read_msg(&mut helper_stream).unwrap().kind, PVG_FWD_SETUP_KOSM);

        // Pause/resume must send a fresh CLOCK with strictly greater vtimer_offset.
        let resume_clk = read_msg(&mut helper_stream).unwrap();
        assert_eq!(resume_clk.kind, PVG_FWD_CLOCK);
        let _ = clk_tx.send(resume_clk.a);

        // Keep socket open and answer PVG_FWD_RESET until VMM drops pvg-fwd cleanly.
        while let Some(msg) = read_msg(&mut helper_stream) {
            if msg.kind == crate::pci::pvg_fwd::PVG_FWD_RESET {
                let reply = PvgFwdMessage { kind: crate::pci::pvg_fwd::PVG_FWD_REPLY, ..Default::default() };
                let _ = helper_stream.write_all(&reply.to_wire());
            }
        }
    });

    let sync_pvg = Arc::clone(&sync);
    let pvg = Arc::new(
        PvgFwdPci::from_stream(
            vmm_stream,
            PvgFwdConfig::kosm_only(dir.path().join("host.sock")),
            Arc::clone(&mem),
            Arc::clone(&irq) as Arc<dyn crate::traits::IrqSink>,
            Arc::clone(&stage2) as Arc<dyn crate::traits::Stage2Mapper>,
            Arc::new(move || sync_pvg.vtimer_offset()),
        )
        .unwrap(),
    );

    let sync_kb = Arc::clone(&sync);
    let kb = Arc::new(
        KosmBusPci::create_with_config(
            KosmBusPciConfig {
                bdf: PciBdf::new(0, 0x10, 1),
                run_dir: dir.path().to_path_buf(),
                service_mask: parse_service_mask("input+stream+net+audio").unwrap(),
                fs: None,
                net: Some(NetConfig::default()),
                audio: Some(AudioConfig {
                    sample_rate: 48_000,
                    channels: 2,
                    initial_volume: 204,
                    initial_muted: false,
                    enable_capture: false,
                }),
                clock_offset: Some(Arc::new(move || sync_kb.vtimer_offset())),
            },
            Arc::clone(&irq) as Arc<dyn crate::traits::IrqSink>,
            Arc::clone(&stage2) as Arc<dyn crate::traits::Stage2Mapper>,
        )
        .unwrap(),
    );

    let balloon = Arc::new(VirtioBalloonDevice::new());

    let bus = Arc::new(PciBus::new());
    bus.add_device(Arc::new(PciHostBridge::new())).unwrap();
    bus.add_device(Arc::new(VirtioPciDevice::new(
        PciBdf::new(0, 5, 0),
        balloon,
        Arc::clone(&mem),
        Arc::clone(&irq) as Arc<dyn crate::traits::IrqSink>,
    )))
    .unwrap();
    bus.add_device(pvg.clone()).unwrap();
    bus.add_device(kb.clone()).unwrap();

    let ecam = bus.ecam_device();
    let mmio32 = bus.mmio32_device();

    // 00:01.0 omitted when Kosm-Net is active.
    assert_eq!(ecam.read(PciEcamDevice::encode_offset(PciBdf::new(0, 1, 0), 0x00), 4), 0xffff_ffff);
    // 00:05.0 virtio-balloon-pci (1af4:1045).
    assert_eq!(ecam.read(PciEcamDevice::encode_offset(PciBdf::new(0, 5, 0), 0x00), 4), 0x1045_1af4);
    // 00:10.0 pvg-fwd (1af4:10f1) has multi-function bit (0x80) set due to 00:10.1.
    assert_eq!(ecam.read(PciEcamDevice::encode_offset(PciBdf::new(0, 0x10, 0), 0x00), 4), 0x10f1_1af4);
    assert_eq!(ecam.read(PciEcamDevice::encode_offset(PciBdf::new(0, 0x10, 0), 0x0e), 1), 0x80);
    // 00:10.1 kosm-bus-pci (1af4:10f2).
    assert_eq!(ecam.read(PciEcamDevice::encode_offset(PciBdf::new(0, 0x10, 1), 0x00), 4), 0x10f2_1af4);

    // Enable MEMORY decoding on both 00:10.0 and 00:10.1.
    ecam.write(PciEcamDevice::encode_offset(PciBdf::new(0, 0x10, 0), 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
    ecam.write(PciEcamDevice::encode_offset(PciBdf::new(0, 0x10, 1), 0x04), 2, u64::from(PCI_COMMAND_MEMORY));

    // Trigger PVG_FWD_KOSM_SETUP on BAR 4 Page 1 so `vm_state_change(true)` resends CLOCK.
    let pvg_bar4_rel = bus.mapped_bar_ipa(PciBdf::new(0, 0x10, 0), 4).unwrap() - PCIE_MMIO32_BASE;
    mmio32.write(pvg_bar4_rel + PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_SETUP, 8, 1);

    // Arm Kosm-Bus Admin MSI-X vector 0.
    let kb_bar0_rel = bus.mapped_bar_ipa(PciBdf::new(0, 0x10, 1), 0).unwrap() - PCIE_MMIO32_BASE;
    let tbl = kb_bar0_rel + u64::from(KOSM_BUS_MSIX_TABLE_OFFSET);
    mmio32.write(tbl, 8, GICM_DOORBELL_IPA);
    mmio32.write(tbl + 8, 4, u64::from(MSI_INTID_BASE));
    mmio32.write(tbl + 12, 4, 0);
    ecam.write(PciEcamDevice::encode_offset(PciBdf::new(0, 0x10, 1), 0x42), 2, 1 << 15);

    // Pause -> sleep -> resume -> notify pvg-fwd & kosm-bus in strict post-cont order.
    sync.stop(&psci).unwrap();
    kb.vm_state_change(false);
    pvg.vm_state_change(false);
    thread::sleep(Duration::from_millis(5));
    sync.cont().unwrap();
    let resumed_offset = sync.vtimer_offset();
    assert!(resumed_offset > initial_offset);
    pvg.vm_state_change(true);
    kb.vm_state_change(true);

    let helper_clock = clk_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(helper_clock, resumed_offset);
    assert_eq!(irq.take_events(), vec![IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid: MSI_INTID_BASE }]);

    bus.reset_all();
    drop(ecam);
    drop(mmio32);
    drop(pvg);
    drop(kb);
    drop(bus);
    helper.join().unwrap();
}

#[test]
fn wave5_windows11_mmio_and_pci_topology_wires_acpi_smbios_tpm_nvme_and_slot06() {
    use std::sync::Arc;

    use crate::acpi::{self, AcpiConfig};
    use crate::devices::{ACPI_GED_EVT_PWRBTN, AcpiGed, BuiltinTpm2Backend, FwCfg, TpmCrb};
    use crate::gic::{FakeIrqSink, IrqEvent};
    use crate::layout::{
        ACPI_GED_BASE, ACPI_GED_SIZE, FW_CFG_BASE, FW_CFG_SIZE, HOST_PAGE_SIZE, INTID_ACPI_GED,
        INTID_PCIE_INTA, PCIE_ECAM_BASE, PCIE_ECAM_SIZE, PCIE_MMIO32_BASE, PCIE_MMIO32_SIZE,
        PCIE_MMIO64_BASE, PCIE_MMIO64_SIZE, RAM_BASE, TPM_CRB_BASE, TPM_CRB_SIZE,
    };
    use crate::mem::GuestMemory;
    use crate::mmio::MmioRouter;
    use crate::pci::ecam::PciEcamDevice;
    use crate::pci::{NvmePci, NvmePciConfig, PciBus, PciDummyFunc0, PciHostBridge};
    use crate::smbios::{self, SmbiosConfig};
    use crate::virtio::RamSwapBackend;

    let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 16 * HOST_PAGE_SIZE).unwrap());
    let irq = Arc::new(FakeIrqSink::new());

    // 1. Install ACPI + SMBIOS into fw_cfg.
    let fw_cfg = Arc::new(FwCfg::new(4, Arc::clone(&mem)));
    let acpi_blobs = acpi::build_acpi_tables(&AcpiConfig {
        num_cpus: 4,
        ram_size: 8 * 1024 * 1024 * 1024,
        tpm_enabled: true,
    });
    acpi::install_fw_cfg(&fw_cfg, &acpi_blobs);
    let smbios_blobs =
        smbios::build_smbios3(&SmbiosConfig { num_cpus: 4, memory_mb: 8192, ..SmbiosConfig::default() });
    smbios::install_fw_cfg(&fw_cfg, &smbios_blobs);

    // 2. Wire ACPI GED (`ACPI0013`) and TPM 2.0 CRB (`MSFT0101`).
    let acpi_ged = Arc::new(AcpiGed::new(Arc::clone(&irq) as Arc<dyn crate::traits::IrqSink>));
    let tpm_crb = Arc::new(TpmCrb::new(Arc::new(BuiltinTpm2Backend::new())));

    // 3. Wire PCIe bus: host bridge 00:00.0, NVMe 00:02.0 (swizzled INTx 38),
    //    Profil B multi-function stub at 00:06.0.
    let pci_bus = Arc::new(PciBus::new());
    pci_bus.add_device(Arc::new(PciHostBridge::new())).unwrap();
    let disk_backend = Arc::new(RamSwapBackend::new(1024 * 1024).unwrap());
    let nvme_bdf = PciBdf::new(0, 2, 0);
    let nvme_intx = INTID_PCIE_INTA + (u32::from(nvme_bdf.dev) % 4);
    assert_eq!(nvme_intx, 38);
    let nvme = Arc::new(NvmePci::new(
        NvmePciConfig { bdf: nvme_bdf, serial: "win0".to_string(), max_io_queues: 4, intx_intid: nvme_intx },
        disk_backend,
        Arc::clone(&mem),
        Arc::clone(&irq) as Arc<dyn crate::traits::IrqSink>,
    ));
    pci_bus.add_device(nvme.clone()).unwrap();
    pci_bus.add_device(Arc::new(PciDummyFunc0::new(0, 0x06))).unwrap();

    // 4. Register all Wave 5 MMIO regions on MmioRouter with zero overlap.
    let mut rb = MmioRouter::builder();
    rb.register(FW_CFG_BASE, FW_CFG_SIZE, fw_cfg)
        .register(ACPI_GED_BASE, ACPI_GED_SIZE, acpi_ged.clone())
        .register(TPM_CRB_BASE, TPM_CRB_SIZE, tpm_crb.clone())
        .register(PCIE_ECAM_BASE, PCIE_ECAM_SIZE, pci_bus.ecam_device())
        .register(PCIE_MMIO32_BASE, PCIE_MMIO32_SIZE, pci_bus.mmio32_device())
        .register(PCIE_MMIO64_BASE, PCIE_MMIO64_SIZE, pci_bus.mmio64_device());
    let mmio = rb.build().unwrap();

    // Verify ACPI GED graceful powerdown asserts SPI 40 and clears on MMIO read.
    acpi_ged.trigger_powerdown();
    assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: true }]);
    assert_eq!(mmio.read(ACPI_GED_BASE, 4), Some(u64::from(ACPI_GED_EVT_PWRBTN)));
    assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: false }]);

    // Verify TPM 2.0 CRB INTF_ID register is live at TPM_CRB_BASE + 0x30.
    assert_eq!(mmio.read(TPM_CRB_BASE + 0x30, 4).unwrap() & 0x0F, 0x01);

    // Verify NVMe PCIe VID:DID (`1b36:0010`) and class (`01:08:02`) at 00:02.0.
    let nvme_vid_did = mmio.read(PCIE_ECAM_BASE + PciEcamDevice::encode_offset(nvme_bdf, 0x00), 4).unwrap();
    assert_eq!(nvme_vid_did, 0x0010_1b36);
    let nvme_class = mmio.read(PCIE_ECAM_BASE + PciEcamDevice::encode_offset(nvme_bdf, 0x08), 4).unwrap();
    assert_eq!(nvme_class >> 8, 0x01_08_02);

    // Verify NVMe sync/stats/shutdown and TPM shutdown cleanly succeed.
    assert_eq!(nvme.rd_bytes(), 0);
    assert_eq!(nvme.wr_bytes(), 0);
    nvme.sync().unwrap();
    nvme.shutdown();
    tpm_crb.shutdown();
}
