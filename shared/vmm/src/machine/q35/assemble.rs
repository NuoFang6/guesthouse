// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The machine, put together from its devices. A host calls [`Q35Plan::new`], [`Q35Builder::new`] and
//! [`Q35Builder::finish`], and puts devices that only it has on the bus before the last one.

use super::high_mmio::Q35HighMmioLayout;
use super::*;

fn vmbus_acpi(cfg: &MachineConfig, layout: &Q35HighMmioLayout) -> Option<X86VmbusAcpiConfig> {
    layout.vmbus.map(|(mmio_base, mmio_size)| X86VmbusAcpiConfig {
        irq: VMBUS_DEFAULT_IRQ,
        mmio_base,
        mmio_size,
        mmio32: cfg.video == VideoCard::HyperV,
    })
}

pub(crate) fn build_x86_acpi_config(
    cfg: &MachineConfig,
    mem: &GuestMemory,
    smm_enabled: bool,
) -> Result<X86AcpiConfig, String> {
    let low_ram = mem.low_size() as u64;
    let high_ram = mem.high_size() as u64;
    let high_ram_end = X86_HIGH_RAM_BASE.saturating_add(high_ram);
    let layout = resolve_q35_high_mmio_layout(cfg, high_ram_end)?;
    let vmbus = vmbus_acpi(cfg, &layout);
    Ok(X86AcpiConfig {
        num_cpus: cfg.cpus,
        low_ram_size: low_ram,
        high_ram_size: high_ram,
        tpm_enabled: cfg.tpm_enabled(),
        smm_enabled,
        pci_mmio64_base: layout.pci_mmio64_base,
        pci_mmio64_size: layout.pci_mmio64_size,
        vmbus,
    })
}

/// What is settled before the first device is made: where each of them is on the bus and in the guest's
/// addresses.
pub(crate) struct Q35Plan {
    pub(crate) slots: PciSlotPlan,
    pub(crate) acpi: X86AcpiConfig,
    pub(crate) gpupv_arena: Option<Range<u64>>,
}

impl Q35Plan {
    pub(crate) fn new(
        cfg: &MachineConfig,
        mem: &GuestMemory,
        smm_enabled: bool,
        ovmf_gpa_limit: u64,
    ) -> Result<Self, String> {
        let slots = PciSlotPlan::from_config_with_reserved(cfg, Q35_RESERVED_PCI_SLOTS)?;
        let low_ram = mem.low_size() as u64;
        let high_ram = mem.high_size() as u64;
        let high_ram_end = X86_HIGH_RAM_BASE.saturating_add(high_ram);
        let mut high_mmio = resolve_q35_high_mmio_layout(cfg, high_ram_end)?;
        if cfg.kernel.is_none() {
            high_mmio.fit_ovmf_mmio64(high_ram_end, ovmf_gpa_limit)?;
        }
        let acpi = X86AcpiConfig {
            num_cpus: cfg.cpus,
            low_ram_size: low_ram,
            high_ram_size: high_ram,
            tpm_enabled: cfg.tpm_enabled(),
            smm_enabled,
            pci_mmio64_base: high_mmio.pci_mmio64_base,
            pci_mmio64_size: high_mmio.pci_mmio64_size,
            vmbus: vmbus_acpi(cfg, &high_mmio),
        };
        Ok(Self { slots, acpi, gpupv_arena: high_mmio.gpupv_arena })
    }
}

/// The machine with the devices every host gives it, while its own can still be added.
pub(crate) struct Q35Builder<'a> {
    cfg: &'a MachineConfig,
    mem: Arc<GuestMemory>,
    irq: Arc<dyn IrqChip>,
    pub(crate) plan: Q35Plan,
    smm: Option<Arc<SmmCoordinator>>,
    pub(crate) pci_bus: Arc<PciBus>,
    pub(crate) pci_irqs: Arc<Q35PciIrqs>,
    nvme_primary: Option<Arc<NvmePci>>,
    nvme_extras: Vec<Arc<NvmePci>>,
    blk_devices: Vec<Arc<VirtioBlkDevice>>,
    sata_disks: Vec<Arc<AhciPci>>,
    xhci: Option<Arc<XhciPci>>,
    ahci: Option<Arc<AhciPci>>,
    /// The firmware's variables, if this process keeps them.
    #[cfg(windows)]
    pub(crate) uefi_vars: Option<Arc<UefiVars>>,
}

/// What the last stage takes from the host.
pub(crate) struct Q35Host {
    pub(crate) vm_clock: Arc<dyn VmClock>,
    pub(crate) on_poweroff: Arc<dyn Fn() + Send + Sync>,
    pub(crate) on_reset: Arc<dyn Fn() + Send + Sync>,
    pub(crate) ramfb_sink: Option<Arc<dyn RamFbFrameSink>>,
    pub(crate) ovmf_vars: Option<(u64, u64, Arc<X86PFlash>)>,
    /// Whether the machine needs a timer chip because the hypervisor brings none.
    pub(crate) with_userspace_pit: bool,
    /// The timer chip, if it is one that interrupts. Otherwise its counters are only there to be read.
    pub(crate) pit: Option<Arc<PitSpeakerPort>>,
    /// The I/O APIC, if the hypervisor brings none.
    pub(crate) io_apic: Option<Arc<dyn MmioDevice>>,
}

/// The machine without what only some hosts add to it.
pub(crate) struct Q35Board {
    pub(crate) pci_bus: Arc<PciBus>,
    pub(crate) mmio: Arc<MmioRouter>,
    pub(crate) pio: Arc<PioRouter>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fw_cfg: Arc<FwCfg>,
    pub(crate) ramfb: Option<Arc<RamFb>>,
    pub(crate) com1: Arc<Com1Serial>,
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) acpi_ged: Arc<AcpiGed>,
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) ich9_pm: Arc<Ich9PmDevice>,
    pub(crate) smm: Option<Arc<SmmCoordinator>>,
    pub(crate) tpm_crb: Option<Arc<TpmCrb>>,
    pub(crate) tpm_ppi: Option<Arc<TpmPpi>>,
    pub(crate) nvme_primary: Option<Arc<NvmePci>>,
    pub(crate) nvme_extras: Vec<Arc<NvmePci>>,
    pub(crate) blk_devices: Vec<Arc<VirtioBlkDevice>>,
    /// Each SATA disk's controller.
    pub(crate) sata_disks: Vec<Arc<AhciPci>>,
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) xhci: Option<Arc<XhciPci>>,
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) ahci: Option<Arc<AhciPci>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) acpi_cfg: X86AcpiConfig,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) mmio64_window: (u64, u64),
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) gpupv_arena_bounds: Option<Range<u64>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) slot_plan: PciSlotPlan,
}

/// The TPM's other end: `swtpm` on a socket, the full one in a process of its own, which may run already, or the one
/// that is built in.
fn tpm_backend(cfg: &MachineConfig) -> Result<Option<Arc<dyn TpmBackend>>, String> {
    #[cfg(unix)]
    if let Some(ref sock) = cfg.tpm_socket {
        let backend = SwtpmBackend::connect(sock)
            .map_err(|e| format!("connect --tpm-socket {}: {e}", sock.display()))?;
        return Ok(Some(Arc::new(backend)));
    }
    #[cfg(windows)]
    if let Some(option) = &cfg.tpm_handles {
        let backend = tpm_handles(option).and_then(TpmProcess::adopt);
        return Ok(Some(Arc::new(backend.map_err(|e| format!("the TPM that was handed over: {e}"))?)));
    }
    if let Some(path) = &cfg.tpm_state {
        let refused = |e: std::io::Error, new: &str| {
            let path = path.display();
            let instead = match e.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData => format!(
                    ". No new TPM takes its place, as the keys in the old one would be lost. A new machine's \
                     state is made with {new}"
                ),
                _ => String::new(),
            };
            format!("the TPM's state in {path} can't be used: {e}{instead}")
        };
        #[cfg(windows)]
        if let Some(program) = &cfg.tpm_program {
            // Its files are out of reach there too, and a TPM's state isn't what is wrong.
            if guesthouse_jail::windows::applied().contained() {
                return Err(
                    "--tpm-program: in a container the VMM can start no other program. Whoever starts \
                            it there starts the TPM too, and hands it over with --tpm-handles"
                        .to_string(),
                );
            }
            if !program.is_file() {
                return Err(format!("--tpm-program {}: there is no such file", program.display()));
            }
            let backend = TpmProcess::start(program, path).map_err(|e| match e.kind() {
                std::io::ErrorKind::Other => format!("the TPM can't be started: {e}"),
                _ => refused(e, "--new-full-tpm-state"),
            })?;
            return Ok(Some(Arc::new(backend)));
        }
        let backend = BuiltinTpm2Backend::open(path).map_err(|e| refused(e, "--new-tpm-state"))?;
        return Ok(Some(Arc::new(backend)));
    }
    if cfg.tpm_builtin {
        let backend = BuiltinTpm2Backend::try_new().map_err(|e| format!("init builtin TPM2: {e}"))?;
        return Ok(Some(Arc::new(backend)));
    }
    Ok(None)
}

impl<'a> Q35Builder<'a> {
    pub(crate) fn new(
        cfg: &'a MachineConfig,
        mem: Arc<GuestMemory>,
        irq: Arc<dyn IrqChip>,
        plan: Q35Plan,
        smm: Option<Arc<SmmCoordinator>>,
    ) -> Result<Self, String> {
        let slot_plan = &plan.slots;
        // 1. PCIe Root Complex with Q35 MMIO32 / MMIO64 apertures.
        let pci_bus = Arc::new(PciBus::new_with_windows(
            X86_PCIE_MMIO32_BASE,
            X86_PCIE_MMIO32_SIZE,
            plan.acpi.pci_mmio64_base,
            plan.acpi.pci_mmio64_size,
        ));
        // 00:00.0 Q35 MCH host bridge & 00:1f.0 ICH9 LPC bridge.
        if let Some(ref smm) = smm {
            pci_bus.add_device(Arc::new(Q35HostBridge::new_with_smm(Arc::clone(smm))))?;
            pci_bus.add_device(Arc::new(Ich9LpcBridge::new_with_smm(Arc::clone(smm))))?;
        } else {
            pci_bus.add_device(Arc::new(Q35HostBridge::new()))?;
            pci_bus.add_device(Arc::new(Ich9LpcBridge::new()))?;
        }

        let pci_irqs = Arc::new(Q35PciIrqs::new(Arc::clone(&irq)));

        // 2. Storage controllers (NVMe 1.4 or VirtIO-Blk backed by io_uring / CoW / raw).
        let mut nvme_primary: Option<Arc<NvmePci>> = None;
        let mut nvme_extras: Vec<Arc<NvmePci>> = Vec::new();
        let mut blk_devices: Vec<Arc<VirtioBlkDevice>> = Vec::new();
        let mut sata_disks: Vec<Arc<AhciPci>> = Vec::new();
        for (idx, disk) in cfg.disks.iter().enumerate() {
            let controller = disk.effective_controller(cfg.disk_controller);
            let (bdf, serial) = if idx == 0 {
                (
                    slot_plan.primary_disk_bdf.expect("primary_disk_bdf present"),
                    disk.serial.clone().unwrap_or_else(|| cfg.disk_serial.clone()),
                )
            } else {
                (
                    slot_plan.extra_disk_bdfs[idx - 1],
                    disk.serial.clone().unwrap_or_else(|| format!("extra{idx}")),
                )
            };
            let backend = open_machine_disk(cfg, disk, serial.clone())?;
            match controller {
                DiskController::Nvme => {
                    let intx_intid = GSI_PCIE_INTA + (u32::from(bdf.dev) % 4);
                    let nvme = Arc::new(NvmePci::new(
                        NvmePciConfig { bdf, serial, max_io_queues: cfg.disk_queues, intx_intid },
                        backend,
                        Arc::clone(&mem),
                        pci_irqs.for_device(bdf),
                    ));
                    pci_bus.add_device(nvme.clone())?;
                    if idx == 0 {
                        nvme_primary = Some(nvme);
                    } else {
                        nvme_extras.push(nvme);
                    }
                }
                DiskController::Virtio => {
                    let blk = Arc::new(VirtioBlkDevice::new(backend, cfg.disk_queues));
                    pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                        bdf,
                        blk.clone(),
                        Arc::clone(&mem),
                        pci_irqs.for_device(bdf),
                    )))?;
                    blk_devices.push(blk);
                }
                DiskController::Sata => {
                    let intx_intid = GSI_PCIE_INTA + (u32::from(bdf.dev) % 4);
                    let disk = AhciPci::with_disk(
                        bdf,
                        intx_intid,
                        backend,
                        Arc::clone(&mem),
                        pci_irqs.for_device(bdf),
                    );
                    let disk = Arc::new(disk.map_err(|e| format!("create SATA disk {idx}: {e}"))?);
                    pci_bus.add_device(disk.clone())?;
                    sata_disks.push(disk);
                }
            }
        }

        // 3. Optional built-in ram-swap (pv-hswap).
        if let Some(swap_bdf) = slot_plan.ram_swap_bdf {
            let swap_bytes = cfg
                .ram_swap_mb
                .checked_mul(1024 * 1024)
                .ok_or_else(|| "--ram-swap-mb overflow".to_string())?;
            let swap_backend = Arc::new(
                RamSwapBackend::new(swap_bytes)
                    .map_err(|e| format!("create ram-swap ({} MiB): {e}", cfg.ram_swap_mb))?,
            );
            let swap_queues = (cfg.cpus.clamp(1, 4)) as u16;
            let swap_blk = Arc::new(VirtioBlkDevice::new(swap_backend, swap_queues));
            pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                swap_bdf,
                swap_blk,
                Arc::clone(&mem),
                pci_irqs.for_device(swap_bdf),
            )))?;
        }

        // 4. VirtIO RNG & optional VirtIO Balloon.
        let rng_dev = Arc::new(VirtioRngDevice::new());
        pci_bus.add_device(Arc::new(VirtioPciDevice::new(
            slot_plan.rng_bdf,
            rng_dev,
            Arc::clone(&mem),
            pci_irqs.for_device(slot_plan.rng_bdf),
        )))?;

        if let Some(balloon_bdf) = slot_plan.balloon_bdf {
            let balloon_dev = Arc::new(VirtioBalloonDevice::new());
            pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                balloon_bdf,
                balloon_dev,
                Arc::clone(&mem),
                pci_irqs.for_device(balloon_bdf),
            )))?;
        }

        // 5. Optional xHCI 1.1 or AHCI 1.3.1 removable CD-ROM controller.
        let xhci = if let Some(xhci_bdf) = slot_plan.xhci_bdf {
            let intx_intid = GSI_PCIE_INTA + (u32::from(xhci_bdf.dev) % 4);
            let ctrl = Arc::new(
                XhciPci::new(
                    XhciConfig {
                        bdf: xhci_bdf,
                        intx_intid,
                        cdrom: cfg.cdrom.clone(),
                        answer_disc: cfg.answer_disc.clone(),
                        usb_stick: cfg.usb_stick.clone(),
                        relative_mouse: true,
                    },
                    Arc::clone(&mem),
                    pci_irqs.for_device(xhci_bdf),
                )
                .map_err(|e| format!("create xHCI controller: {e}"))?,
            );
            pci_bus.add_device(ctrl.clone())?;
            Some(ctrl)
        } else {
            None
        };

        let ahci = if let Some(ahci_bdf) = slot_plan.ahci_bdf {
            let mut ports = vec![cfg.cdrom.clone()];
            if cfg.answer_disc.is_some() {
                ports.push(cfg.answer_disc.clone());
            }
            let intx_intid = GSI_PCIE_INTA + (u32::from(ahci_bdf.dev) % 4);
            let ctrl = Arc::new(
                AhciPci::new(
                    AhciConfig { bdf: ahci_bdf, intx_intid, ports },
                    Arc::clone(&mem),
                    pci_irqs.for_device(ahci_bdf),
                )
                .map_err(|e| format!("create AHCI CD-ROM controller: {e}"))?,
            );
            pci_bus.add_device(ctrl.clone())?;
            Some(ctrl)
        } else {
            None
        };

        Ok(Self {
            cfg,
            mem,
            irq,
            plan,
            smm,
            pci_bus,
            pci_irqs,
            nvme_primary,
            nvme_extras,
            blk_devices,
            sata_disks,
            xhci,
            ahci,
            #[cfg(windows)]
            uefi_vars: None,
        })
    }

    pub(crate) fn finish(self, host: Q35Host) -> Result<Q35Board, String> {
        let Self { cfg, mem, irq, plan, smm, pci_bus, .. } = self;
        let Q35Plan { slots: slot_plan, acpi: acpi_cfg, gpupv_arena: gpupv_arena_bounds } = plan;
        let Q35Host {
            vm_clock,
            on_poweroff,
            on_reset,
            ramfb_sink,
            ovmf_vars,
            with_userspace_pit,
            pit,
            io_apic,
        } = host;
        let (low_ram, high_ram) = (acpi_cfg.low_ram_size, acpi_cfg.high_ram_size);
        let (mmio64_base, mmio64_size) = (acpi_cfg.pci_mmio64_base, acpi_cfg.pci_mmio64_size);

        // 7. Firmware configuration (`fw_cfg`), `etc/e820`, x86_64 ACPI, SMBIOS 3.0, `ramfb`, `bootorder`.
        let fw_cfg = Arc::new(FwCfg::new(cfg.cpus, Arc::clone(&mem)));
        let ramfb = ramfb_sink.map(|sink| RamFb::install(&fw_cfg, Arc::clone(&mem), sink));
        fw_cfg.add_file("etc/e820", build_fw_cfg_e820(low_ram, high_ram));
        if cfg.tpm_enabled() {
            fw_cfg.add_file(TPM_PPI_CONFIG_FILE, tpm_ppi_config());
        }

        #[cfg(windows)]
        if self.uefi_vars.is_some() {
            fw_cfg.add_file(HARDWARE_INFO_FILE, hardware_info(X86_UEFI_VARS_BASE));
        }

        let acpi_blobs = build_x86_acpi_tables(&acpi_cfg);
        acpi_fw::install_fw_cfg(&fw_cfg, &acpi_blobs);
        if let Some(ref smm) = smm {
            smm.install_fw_cfg(&fw_cfg);
        }

        if cfg.smbios {
            let smbios_cfg = SmbiosConfig {
                num_cpus: cfg.cpus,
                memory_mb: cfg.memory_mb,
                product: "Guesthouse x86_64".to_string(),
                oem_strings: cfg.smbios_oem.clone(),
                platform: SmbiosPlatform::Pc {
                    processor: PcProcessor::of_this_pc(),
                    low_ram: mem.low_size() as u64,
                },
                ..SmbiosConfig::default()
            };
            let smbios_blobs = smbios::build_smbios3(&smbios_cfg);
            smbios::install_fw_cfg(&fw_cfg, &smbios_blobs);
        }

        if let Some(order) = cfg.boot_order {
            let cd_ofw = if cfg.cdrom.is_some() {
                slot_plan
                    .xhci_bdf
                    .map(|bdf| ofw_pci_usb_storage_path(bdf, 5))
                    .or_else(|| slot_plan.ahci_bdf.map(|bdf| ofw_pci_sata_path(bdf, 0)))
            } else {
                None
            };
            let hd_ofw = slot_plan.primary_disk_bdf.map(|bdf| {
                let ctrl = cfg
                    .disks
                    .first()
                    .map_or(cfg.disk_controller, |d| d.effective_controller(cfg.disk_controller));
                match ctrl {
                    DiskController::Nvme => ofw_pci_nvme_path(bdf, 1),
                    DiskController::Virtio => ofw_pci_virtio_blk_path(bdf),
                    DiskController::Sata => ofw_pci_sata_path(bdf, 0),
                }
            });
            let mut entries = Vec::with_capacity(2);
            match order {
                BootOrder::CdHd => {
                    if let Some(cd) = cd_ofw {
                        entries.push(cd);
                    }
                    if let Some(hd) = hd_ofw {
                        entries.push(hd);
                    }
                }
                BootOrder::HdCd => {
                    if let Some(hd) = hd_ofw {
                        entries.push(hd);
                    }
                    if let Some(cd) = cd_ofw {
                        entries.push(cd);
                    }
                }
            }
            fw_cfg.set_bootorder(&entries);
        }

        // Keep the normal last-writer-wins precedence across --fw-cfg* options.
        let mut mmio64_hint = None;
        let mut add_file = |name: &str, data: Vec<u8>| {
            if cfg.kernel.is_none() && name == OVMF_MMIO64_MB {
                mmio64_hint = Some(data);
            } else {
                fw_cfg.add_file(name, data);
            }
        };
        for (name, data) in &cfg.fw_cfg {
            add_file(name, data.clone());
        }
        for (name, value) in &cfg.fw_cfg_strings {
            add_file(name, value.as_bytes().to_vec());
        }
        for (name, path) in &cfg.fw_cfg_files {
            add_file(name, read_fw_cfg_file(path, name)?);
        }
        if cfg.kernel.is_none() {
            install_ovmf_mmio64(&fw_cfg, mmio64_base, mmio64_size, mmio64_hint)?;
        }

        // 8. Platform MMIO devices: ACPI GED (`ACPI0013`) and optional TPM 2.0 CRB (`MSFT0101`).
        let acpi_ged = Arc::new(x86_acpi_ged(Arc::clone(&irq)));
        let tpm_crb = tpm_backend(cfg)?.map(|tpm| Arc::new(TpmCrb::new_at(tpm, X86_TPM_CRB_BASE)));

        // 9. Build lock-free MMIO router.
        let mut mmio_b = MmioRouter::builder();
        mmio_b
            .register(X86_PCIE_ECAM_BASE, X86_PCIE_ECAM_SIZE, pci_bus.ecam_device())
            .register(X86_PCIE_MMIO32_BASE, X86_PCIE_MMIO32_SIZE, pci_bus.mmio32_device())
            .register(X86_ACPI_GED_BASE, X86_ACPI_GED_SIZE, acpi_ged.clone())
            .register(mmio64_base, mmio64_size, pci_bus.mmio64_device());
        let tpm_ppi = tpm_crb.is_some().then(|| Arc::new(TpmPpi::new()));
        if let Some(ref ppi) = tpm_ppi {
            mmio_b.register(X86_TPM_PPI_BASE, X86_TPM_PPI_SIZE, ppi.clone());
        }
        if let Some(ref tpm) = tpm_crb {
            mmio_b.register(X86_TPM_CRB_BASE, X86_TPM_CRB_SIZE, tpm.clone());
        }
        if let Some(io_apic) = io_apic {
            mmio_b.register(X86_IOAPIC_BASE, 0x1000, io_apic);
        }
        if let Some((vars_base, vars_size, vars_dev)) = ovmf_vars {
            mmio_b.register(vars_base, vars_size, vars_dev);
        }
        #[cfg(windows)]
        if let Some(vars) = &self.uefi_vars {
            mmio_b.register(X86_UEFI_VARS_BASE, UEFI_VARS_SIZE, vars.clone());
        }
        let mmio = Arc::new(mmio_b.build().map_err(|e| format!("MmioRouter: {e}"))?);

        // 10. Build lock-free x86 PIO router (COM1 created unstarted so zero threads exist before jail).
        let console_path = cfg.resolved_console_log();
        let com1 = Arc::new(
            Com1Serial::new_unstarted(Arc::clone(&irq), console_path.as_deref())
                .map_err(|e| format!("open console log: {e}"))?,
        );
        if let Some(text) = &cfg.console_log_leave_out {
            com1.leave_out_of_log(text);
        }
        #[cfg(windows)]
        if let Some(vars) = &self.uefi_vars {
            let com1 = Arc::clone(&com1);
            vars.when_a_system_starts(move || com1.system_has_started());
        }
        // The RTC keeps UTC for Windows as well, like QEMU's `-rtc base=utc` in the launcher. The answer
        // file for Linux hosts (`guest/windows/autounattend.xml`) sets `RealTimeIsUniversal`, so local
        // time, which Windows expects by default, would put these guests off by the time zone.
        let cmos = Arc::new(CmosRtc::new(low_ram, high_ram, cfg.cpus));
        let pit_speaker = pit.unwrap_or_else(|| Arc::new(PitSpeakerPort::new()));
        let ich9_pm = Arc::new(
            Ich9PmDevice::new_with_smm(Arc::clone(&irq), on_poweroff, smm.clone()).with_clock(vm_clock),
        );
        let pci_cfg_pio = Arc::new(PciLegacyConfigPio::new(Arc::clone(&pci_bus), Arc::clone(&on_reset)));
        let fw_cfg_pio = Arc::new(FwCfgPio::new(Arc::clone(&fw_cfg)));

        let mut pio_b = PioRouter::builder();
        if with_userspace_pit {
            pio_b.register(PORT_PIT_BASE, 4, Arc::new(pit_speaker.pit_device()));
        }
        if let Some(ref smm) = smm {
            pio_b.register(PORT_APM_CTRL, 2, Arc::new(ApmSmiPort::new(Arc::clone(smm))));
        }
        if std::env::var_os("GUESTHOUSE_VMM_OVMF_DEBUG").is_some_and(|v| v == "1") {
            pio_b.register(0x0402, 1, Arc::new(OvmfDebugCon::new()));
        }
        pio_b
            .register(PORT_SPEAKER, 1, pit_speaker)
            .register(PORT_I8042_COMMAND, 1, Arc::new(I8042Reset(on_reset)))
            .register(PORT_CMOS_BASE, 2, cmos)
            .register(PORT_COM1_BASE, 8, com1.clone())
            .register(PORT_FW_CFG_BASE, 12, fw_cfg_pio)
            .register(PORT_PM_BASE, 64, ich9_pm.clone())
            .register(PORT_PCI_CFG_BASE, 8, pci_cfg_pio);
        let pio = Arc::new(pio_b.build().map_err(|e| format!("PioRouter: {e}"))?);

        Ok(Q35Board {
            pci_bus,
            mmio,
            pio,
            fw_cfg,
            ramfb,
            com1,
            acpi_ged,
            ich9_pm,
            smm,
            tpm_crb,
            tpm_ppi,
            nvme_primary: self.nvme_primary,
            nvme_extras: self.nvme_extras,
            blk_devices: self.blk_devices,
            sata_disks: self.sata_disks,
            xhci: self.xhci,
            ahci: self.ahci,
            acpi_cfg,
            mmio64_window: (mmio64_base, mmio64_size),
            gpupv_arena_bounds,
            slot_plan,
        })
    }
}
