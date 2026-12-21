// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Live Apple Silicon Hypervisor.framework virtual machine assembly, control target,
//! signal handling, and clean teardown.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use guesthouse_hvf_sys::{Vm, VmConfig};
use guesthouse_kosm_bus_proto::{
    KOSM_DROP_SPACE_WAKE_FILE, KOSM_INPUT_SHM_FILE, KOSM_INPUT_WAKE_FILE, KOSM_STREAM_AGENT_SOCK,
    KOSM_STREAM_APPS_SOCK, KOSM_STREAM_CLIP_SOCK, KOSM_STREAM_SHM_FILE, KOSM_STREAM_VDEC_SOCK,
    KOSM_STREAM_WAKE_FILE,
};
use kosm_bus_host::{
    AudioConfig, FsConfig, KOSM_BUS_HOST_SVC_AUDIO, KOSM_BUS_HOST_SVC_FS, KOSM_BUS_HOST_SVC_INPUT,
    KOSM_BUS_HOST_SVC_NET, KOSM_BUS_HOST_SVC_STREAM, NetConfig,
};

use crate::acpi::{self, AcpiConfig};
use crate::control::ControlServer;
use crate::devices::fw_cfg::{ofw_pci_nvme_path, ofw_pci_sata_path, ofw_pci_virtio_blk_path};
use crate::devices::{
    AcpiGed, BuiltinTpm2Backend, FwCfg, Ged, Pl011, Pl031, SwtpmBackend, TpmBackend, TpmCrb,
};
use crate::dtb::{DtbConfig, build_guest_dtb};
use crate::firmware::{PFlashNvram, PFlashRom};
use crate::gic::GicController;
use crate::layout::{
    ACPI_GED_BASE, ACPI_GED_SIZE, DTB_GPA, FW_CFG_BASE, FW_CFG_SIZE, GED_BASE, GED_SIZE, INTID_PCIE_INTA,
    IPA_BITS, PCIE_ECAM_BASE, PCIE_ECAM_SIZE, PCIE_MMIO32_BASE, PCIE_MMIO32_SIZE, PCIE_MMIO64_BASE,
    PCIE_MMIO64_SIZE, PFLASH0_BASE, PFLASH0_SIZE, PFLASH1_BASE, PFLASH1_SIZE, PL011_BASE, PL011_SIZE,
    PL031_BASE, PL031_SIZE, RAM_BASE, TPM_CRB_BASE, TPM_CRB_SIZE,
};
use crate::machine::input::MachineInputRouter;
use crate::machine::{BootOrder, DiskController, MachineConfig, PciSlotPlan, validate_or_create_run_dir};
use crate::mem::{GuestMemory, HvfStage2Mapper};
use crate::mmio::MmioRouter;
use crate::pci::{
    AhciConfig, AhciPci, KosmBusPci, KosmBusPciConfig, NvmePci, NvmePciConfig, PciBdf, PciBus, PciDummyFunc0,
    PciHostBridge, PvgFwdConfig, PvgFwdPci, parse_kosm_bus_services,
};
use crate::psci::ExitReason;
use crate::sandbox::{HelperIsolation, SandboxReport, SandboxStatus};
use crate::smbios::{self, SmbiosConfig};
use crate::traits::{
    AccelStats, BlockStats, DiscError, IrqSink, Stage2Mapper, VmControlTarget, VmStatus, VmmInputEvent,
};
use crate::vcpu::{GuestPhysMap, VcpuManager, VcpuRunConfig, VmSyncState, host_counter_ticks};
use crate::virtio::{
    FileBlockBackend, RamSwapBackend, VirtioBalloonDevice, VirtioBlkDevice, VirtioNetConfig, VirtioNetDevice,
    VirtioPciDevice, VirtioRngDevice,
};

static SIGNAL_PIPE_WR: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    let fd = SIGNAL_PIPE_WR.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte: u8 = 1;
        // SAFETY: `write(2)` is async-signal-safe and `fd` is non-blocking.
        unsafe {
            libc::write(fd, (&raw const byte).cast(), 1);
        }
    }
}

struct MachineControlTarget {
    vcpus: Arc<VcpuManager>,
    ged: Arc<Ged>,
    acpi_ged: Option<Arc<AcpiGed>>,
    pflash1: Arc<PFlashNvram>,
    nvme_primary: Option<Arc<NvmePci>>,
    nvme_extras: Vec<Arc<NvmePci>>,
    blk_devices: Vec<Arc<VirtioBlkDevice>>,
    ahci: Option<Arc<AhciPci>>,
    pvg_fwd: Option<Arc<PvgFwdPci>>,
    kosm_bus: Option<Arc<KosmBusPci>>,
    input: MachineInputRouter,
    mixer: Mutex<(u8, bool)>,
    sandbox_report: Arc<OnceLock<SandboxReport>>,
}

impl VmControlTarget for MachineControlTarget {
    fn status(&self) -> VmStatus {
        self.vcpus.status()
    }

    fn stop(&self) -> Result<(), String> {
        // 1. Synchronously pause all vCPUs.
        self.vcpus.stop()?;
        // 2. Flush all block devices (NVMe + virtio-blk) and persistent UEFI NVRAM.
        if let Some(ref nvme) = self.nvme_primary {
            let _ = nvme.sync();
        }
        for nvme in &self.nvme_extras {
            let _ = nvme.sync();
        }
        for blk in &self.blk_devices {
            let _ = blk.flush_sync();
        }
        let _ = self.pflash1.sync();
        // 3. Notify Kosm-Bus and pvg-fwd that the VM is paused.
        if let Some(ref kb) = self.kosm_bus {
            kb.vm_state_change(false);
        }
        if let Some(ref pvg) = self.pvg_fwd {
            pvg.vm_state_change(false);
        }
        Ok(())
    }

    fn cont(&self) -> Result<(), String> {
        // 1. Resume all vCPUs and advance `vtimer_offset` for the paused interval.
        self.vcpus.cont()?;
        // 2. Strictly AFTER `vtimer_offset` is updated, resync pvg-fwd and Kosm-Bus clocks.
        if let Some(ref pvg) = self.pvg_fwd {
            pvg.vm_state_change(true);
        }
        if let Some(ref kb) = self.kosm_bus {
            kb.vm_state_change(true);
        }
        Ok(())
    }

    fn powerdown(&self) -> Result<(), String> {
        if let Some(ref ag) = self.acpi_ged {
            ag.trigger_powerdown();
        }
        self.ged.trigger_powerdown();
        Ok(())
    }

    fn reset(&self) -> Result<(), String> {
        self.vcpus.request_shutdown(ExitReason::Reset);
        Ok(())
    }

    fn quit(&self) {
        self.vcpus.request_shutdown(ExitReason::Quit);
    }

    fn send_key(&self, qcode: &str) -> Result<(), String> {
        self.input.send_key(qcode)
    }

    fn send_input(&self, events: &[VmmInputEvent]) -> Result<(), String> {
        self.input.send_input(events)
    }

    fn block_stats(&self) -> BlockStats {
        let mut wr = 0u64;
        let mut rd = 0u64;
        if let Some(ref nvme) = self.nvme_primary {
            wr = nvme.wr_bytes();
            rd = nvme.rd_bytes();
        } else if let Some(primary) = self.blk_devices.first() {
            wr = primary.wr_bytes();
            rd = primary.rd_bytes();
        }
        let cd_rd = self.ahci.as_ref().map_or(0, |a| a.cd_rd_bytes());
        BlockStats { hd_wr_bytes: wr, hd_rd_bytes: rd, cd_rd_bytes: cd_rd }
    }

    fn change_disc(&self, path: Option<&str>, force: bool) -> Result<(), String> {
        let Some(ref ahci) = self.ahci else {
            return Err("disc drive is not attached".to_string());
        };
        ahci.change_disc(0, path.map(Path::new), force)
    }

    fn change_disc_fd(&self, fd: OwnedFd, force: bool) -> Result<(), DiscError> {
        let Some(ref ahci) = self.ahci else {
            return Err(DiscError::Unsupported("disc drive is not attached".to_string()));
        };
        ahci.change_disc_fd(fd, force)
    }

    fn eject_disc(&self) -> Result<(), String> {
        let Some(ref ahci) = self.ahci else {
            return Err("disc drive is not attached".to_string());
        };
        ahci.eject_disc(0, false)
    }

    fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<(u8, bool), String> {
        if let Some(ref kb) = self.kosm_bus
            && let Some(state) = kb.audio_mixer(desired)
        {
            return Ok(state);
        }
        let mut g = self.mixer.lock().unwrap();
        if let Some((lvl, muted)) = desired {
            *g = (lvl, muted);
        }
        Ok(*g)
    }

    fn accel_stats(&self) -> AccelStats {
        self.vcpus.accel_stats()
    }

    fn tso_enabled(&self) -> bool {
        self.vcpus.tso_enabled()
    }

    fn sandbox_status(&self) -> (&'static str, Vec<String>) {
        match self.sandbox_report.get() {
            Some(r) => (r.state, r.reasons.iter().map(|s| (*s).to_string()).collect()),
            None => ("unknown", Vec::new()),
        }
    }
}

/// Assembled and runnable native ARM64 virtual machine.
pub struct Machine;

impl Machine {
    /// Create, boot, and run the VM until shutdown (`PowerOff`, `Reset`, `Quit`, or signal).
    pub fn run(mut cfg: MachineConfig) -> Result<ExitReason, String> {
        cfg.validate()?;
        let helpers = HelperIsolation {
            has_fs_supervisor: cfg.fs_supervisor_sock.is_some(),
            has_audio_helper: cfg.audio_helper_sock.is_some(),
            has_net_helper: cfg.net_helper_sock.is_some(),
        };
        if cfg.require_sandbox
            && let Err(reasons) = crate::sandbox::check_strict_eligibility_with_helpers(&cfg, helpers)
        {
            return Err(format!(
                "--require-sandbox 1 refused startup: strict Seatbelt deferred ({})",
                reasons.join(", ")
            ));
        }
        validate_or_create_run_dir(&cfg.run_dir)?;
        if !cfg.run_dir.as_os_str().is_empty()
            && let Ok(canon) = fs::canonicalize(&cfg.run_dir)
        {
            cfg.run_dir = canon;
        }
        if let Some(sock) = cfg.serial_sock.take() {
            cfg.serial_sock = Some(canonicalize_parent_for_unlink(sock));
        }

        // 1. Create Hypervisor.framework VM with 40-bit IPA space.
        let mut vm_cfg = VmConfig::new().map_err(|e| format!("VmConfig::new: {e}"))?;
        let max_ipa = VmConfig::max_ipa_size().unwrap_or(IPA_BITS);
        if max_ipa < IPA_BITS {
            return Err(format!("host max IPA {max_ipa}-bit is below required {IPA_BITS}-bit"));
        }
        vm_cfg.set_ipa_size(IPA_BITS).map_err(|e| format!("set_ipa_size({IPA_BITS}): {e}"))?;
        let vm = Arc::new(Vm::create(Some(&vm_cfg)).map_err(|e| format!("hv_vm_create: {e}"))?);

        // 2. Create in-kernel GICv3 controller.
        let gic: Arc<dyn IrqSink> =
            Arc::new(GicController::create(&vm).map_err(|e| format!("GicController::create: {e}"))?);
        let stage2: Arc<dyn Stage2Mapper> = Arc::new(HvfStage2Mapper::new(Arc::clone(&vm)));

        // 3. Allocate and map guest physical RAM.
        // Prefer anonymous POSIX SHM (`shm_open` + `shm_unlink`) over a disk-backed file in
        // `run_dir`: macOS backs POSIX SHM with anonymous VM objects instead of APFS file
        // vnodes, avoiding UBC dirty-page SSD writeback and enabling `MADV_FREE_REUSABLE`
        // balloon reclaim while preserving `SCM_RIGHTS` FD sharing with `pvg-host`.
        let ram_size = usize::try_from(cfg.memory_mb * 1024 * 1024)
            .map_err(|_| "RAM size overflows usize".to_string())?;
        let mem = match GuestMemory::new(ram_size) {
            Ok(m) => m,
            Err(shm_err) if !cfg.run_dir.as_os_str().is_empty() => {
                eprintln!(
                    "guesthouse-vmm: POSIX SHM guest RAM allocation failed ({shm_err}); falling back to run_dir file"
                );
                GuestMemory::new_in_dir(&cfg.run_dir, RAM_BASE, ram_size)
                    .map_err(|e| format!("GuestMemory allocation ({} MiB): {e}", cfg.memory_mb))?
            }
            Err(e) => return Err(format!("GuestMemory allocation ({} MiB): {e}", cfg.memory_mb)),
        };
        let mem = Arc::new(mem);
        mem.map_into_vm(&vm).map_err(|e| format!("GuestMemory::map_into_vm: {e}"))?;

        // 4. Load pflash0 (UEFI code ROM, Stage-2 RO+EXEC) and pflash1 (persistent vars.fd).
        let pflash0 = Arc::new(
            PFlashRom::from_file(&cfg.code_path)
                .map_err(|e| format!("load --code {}: {e}", cfg.code_path.display()))?,
        );
        pflash0.map_into_vm(&vm).map_err(|e| format!("PFlashRom::map_into_vm: {e}"))?;

        let pflash1 = Arc::new(
            PFlashNvram::open(&cfg.vars_path)
                .map_err(|e| format!("open --vars {}: {e}", cfg.vars_path.display()))?,
        );

        // 5. Build Flattened Device Tree (FDT v17) and place at RAM_BASE (0x4000_0000).
        let mut kaslr_bytes = [0u8; 8];
        // SAFETY: 8-byte stack buffer <= 256 bytes for `getentropy`.
        if unsafe { libc::getentropy(kaslr_bytes.as_mut_ptr().cast(), kaslr_bytes.len()) } != 0 {
            return Err(format!("getentropy failed for KASLR seed: {}", std::io::Error::last_os_error()));
        }
        let dtb = build_guest_dtb(&DtbConfig {
            num_vcpus: cfg.cpus,
            ram_size: ram_size as u64,
            bootargs: None,
            kaslr_seed: Some(u64::from_le_bytes(kaslr_bytes)),
        })?;
        mem.write_bytes(DTB_GPA, &dtb).ok_or_else(|| "failed to write DTB into guest RAM".to_string())?;

        // 6. Instantiate platform devices: PL011, PL031, fw_cfg (+ ACPI/SMBIOS),
        //    GED/PL061, optional ACPI GED (`ACPI0013`), and optional TPM 2.0 CRB (`MSFT0101`).
        let console_path = cfg.resolved_console_log();
        let pl011 = Arc::new(
            Pl011::new(Arc::clone(&gic), console_path.as_deref())
                .map_err(|e| format!("open console log: {e}"))?,
        );
        let serial_sock_guard = match cfg.serial_sock {
            Some(ref sock) => Some(
                pl011
                    .attach_socket(sock)
                    .map_err(|e| format!("attach --serial-sock {}: {e}", sock.display()))?,
            ),
            None => None,
        };
        let pl031 = Arc::new(Pl031::new(Arc::clone(&gic)));
        let fw_cfg = Arc::new(FwCfg::new(cfg.cpus, Arc::clone(&mem)));
        if let Some(ref kernel) = cfg.kernel {
            fw_cfg
                .set_direct_boot(kernel, cfg.initrd.as_deref(), cfg.append.as_deref())
                .map_err(|e| format!("configure direct boot --kernel {}: {e}", kernel.display()))?;
        }
        let tpm_enabled = cfg.tpm_enabled();
        if cfg.acpi {
            let acpi_blobs = acpi::build_acpi_tables(&AcpiConfig {
                num_cpus: cfg.cpus,
                ram_size: ram_size as u64,
                tpm_enabled,
            });
            acpi::install_fw_cfg(&fw_cfg, &acpi_blobs);
        }
        if cfg.smbios {
            let smbios_cfg = SmbiosConfig {
                num_cpus: cfg.cpus,
                memory_mb: cfg.memory_mb,
                oem_strings: cfg.smbios_oem.clone(),
                ..SmbiosConfig::default()
            };
            let smbios_blobs = smbios::build_smbios3(&smbios_cfg);
            smbios::install_fw_cfg(&fw_cfg, &smbios_blobs);
        }
        for (name, data) in &cfg.fw_cfg {
            fw_cfg.add_file(name, data.clone());
        }
        let ged = Arc::new(Ged::new(Arc::clone(&gic)));
        let acpi_ged = if cfg.acpi { Some(Arc::new(AcpiGed::new(Arc::clone(&gic)))) } else { None };
        let tpm_crb = if let Some(ref sock) = cfg.tpm_socket {
            let backend: Arc<dyn TpmBackend> = Arc::new(
                SwtpmBackend::connect(sock)
                    .map_err(|e| format!("connect --tpm-socket {}: {e}", sock.display()))?,
            );
            Some(Arc::new(TpmCrb::new(backend)))
        } else if cfg.tpm_builtin {
            let backend: Arc<dyn TpmBackend> =
                Arc::new(BuiltinTpm2Backend::try_new().map_err(|e| format!("init builtin TPM2: {e}"))?);
            Some(Arc::new(TpmCrb::new(backend)))
        } else {
            None
        };

        // 7. Create shared `VmSyncState` BEFORE PCIe devices so `PvgFwdPci` and `KosmBusPci`
        //    observe the live `vtimer_offset` from initial handshake through every pause/resume.
        let sync = Arc::new(VmSyncState::new(cfg.cpus, host_counter_ticks()));

        let kosm_svc_mask = match cfg.kosm_bus.as_deref() {
            Some(spec) => parse_kosm_bus_services(spec)?,
            None => 0,
        };
        let kosm_net_active = (kosm_svc_mask & KOSM_BUS_HOST_SVC_NET) != 0;
        let slot_plan = PciSlotPlan::from_config(&cfg)?;

        // 8. Assemble PCIe Root Complex and exact non-overlapping Profil B devices.
        let pci_bus = Arc::new(PciBus::new());
        // 00:00.0 PCIe host bridge
        pci_bus.add_device(Arc::new(PciHostBridge::new()))?;

        // 00:01.0 virtio-net-pci (omitted when Kosm-Net is active so guest has one clean eth0)
        if let Some(net_bdf) = slot_plan.net_bdf {
            let mut net_spec = VirtioNetConfig {
                mac: cfg.mac,
                mtu: cfg.mtu,
                host_loopback: cfg.net_host_loopback,
                hostfwds: Vec::new(),
            }
            .with_net_hostfwds(&cfg.hostfwds)
            .with_guest_fwds(cfg.net_guestfwds.clone())
            .with_run_dir(cfg.run_dir.clone());
            if let Some(ref helper_sock) = cfg.net_helper_sock {
                net_spec = net_spec.with_net_helper_socket(helper_sock.clone());
            }
            let net_dev = Arc::new(VirtioNetDevice::new(net_spec));
            if cfg.net_helper_sock.is_some() {
                net_dev.connect_helper().map_err(|e| format!("connect virtio-net helper: {e}"))?;
            }
            pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                net_bdf,
                net_dev,
                Arc::clone(&mem),
                Arc::clone(&gic),
            )))?;
        }

        // Primary boot disk at 00:02.0 (NVMe 1.4 or virtio-blk-pci) + secondary disks
        // on unused slots (always skipping `cfg.pvg_slot`), honoring per-disk `--disk-spec`
        // `read_only`, `controller`, and `serial` overrides.
        let mut nvme_primary: Option<Arc<NvmePci>> = None;
        let mut nvme_extras: Vec<Arc<NvmePci>> = Vec::new();
        let mut blk_devices: Vec<Arc<VirtioBlkDevice>> = Vec::new();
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
            let backend = Arc::new(
                FileBlockBackend::open(
                    &disk.path,
                    serial.clone(),
                    cfg.disk_flush,
                    cfg.disk_nocache,
                    disk.read_only,
                )
                .map_err(|e| format!("open --disk {}: {e}", disk.path.display()))?,
            );
            match controller {
                DiskController::Nvme => {
                    let intx_intid = INTID_PCIE_INTA + (u32::from(bdf.dev) % 4);
                    let nvme = Arc::new(NvmePci::new(
                        NvmePciConfig { bdf, serial, max_io_queues: cfg.disk_queues, intx_intid },
                        backend,
                        Arc::clone(&mem),
                        Arc::clone(&gic),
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
                        Arc::clone(&gic),
                    )))?;
                    blk_devices.push(blk);
                }
            }
        }

        // 00:03.0 optional built-in ram-swap (pv-hswap)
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
                Arc::clone(&gic),
            )))?;
        }

        // 00:04.0 virtio-rng-pci
        let rng_dev = Arc::new(VirtioRngDevice::new());
        pci_bus.add_device(Arc::new(VirtioPciDevice::new(
            slot_plan.rng_bdf,
            rng_dev,
            Arc::clone(&mem),
            Arc::clone(&gic),
        )))?;

        // 00:05.0 optional virtio-balloon-pci (free-page reporting + deflate-on-oom)
        if let Some(balloon_bdf) = slot_plan.balloon_bdf {
            let balloon_dev = Arc::new(VirtioBalloonDevice::new());
            pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                balloon_bdf,
                balloon_dev,
                Arc::clone(&mem),
                Arc::clone(&gic),
            )))?;
        }

        // Optional AHCI 1.3.1 ATAPI CD-ROM controller (Port 0 = `--cdrom`, Port 1 = `--answer-disc`)
        // attached strictly after permanent devices & extra disks so PCI topology never shifts.
        let ahci = if let Some(ahci_bdf) = slot_plan.ahci_bdf {
            let mut ports = vec![cfg.cdrom.clone()];
            if cfg.answer_disc.is_some() {
                ports.push(cfg.answer_disc.clone());
            }
            let intx_intid = INTID_PCIE_INTA + (u32::from(ahci_bdf.dev) % 4);
            let ctrl = Arc::new(
                AhciPci::new(
                    AhciConfig { bdf: ahci_bdf, intx_intid, ports },
                    Arc::clone(&mem),
                    Arc::clone(&gic),
                )
                .map_err(|e| format!("create AHCI CD-ROM controller: {e}"))?,
            );
            pci_bus.add_device(ctrl.clone())?;
            Some(ctrl)
        } else {
            None
        };

        if let Some(order) = cfg.boot_order {
            let cd_ofw = slot_plan.ahci_bdf.map(|bdf| ofw_pci_sata_path(bdf, 0));
            let hd_ofw = slot_plan.primary_disk_bdf.map(|bdf| {
                let ctrl = cfg
                    .disks
                    .first()
                    .map_or(cfg.disk_controller, |d| d.effective_controller(cfg.disk_controller));
                match ctrl {
                    DiskController::Nvme => ofw_pci_nvme_path(bdf, 1),
                    DiskController::Virtio => ofw_pci_virtio_blk_path(bdf),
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

        // 00:<pvg_slot>.0 pvg-fwd (Profil B Function 0) or benign multi-function stub when
        // only 00:<pvg_slot>.1 is attached.
        let pvg_fwd = if let Some(ref pvg_socket) = cfg.pvg_socket {
            let hostmem_size = cfg
                .pvg_hostmem_mb
                .checked_mul(1024 * 1024)
                .ok_or_else(|| "--pvg-hostmem-mb overflow".to_string())?;
            let sync_pvg = Arc::clone(&sync);
            let pvg = Arc::new(
                PvgFwdPci::connect(
                    PvgFwdConfig {
                        bdf: PciBdf::new(0, slot_plan.pvg_slot, 0),
                        socket_path: pvg_socket.clone(),
                        kosm_only: cfg.pvg_kosm_only,
                        hostmem_size,
                        rom_path: cfg.pvg_rom.clone(),
                        rom_bytes: None,
                        connect_timeout: Duration::from_secs(5),
                        max_ipa_bits: max_ipa,
                    },
                    Arc::clone(&mem),
                    Arc::clone(&gic),
                    Arc::clone(&stage2),
                    Arc::new(move || sync_pvg.vtimer_offset()),
                )
                .map_err(|e| format!("connect pvg-fwd ({}): {e}", pvg_socket.display()))?,
            );
            pci_bus.add_device(pvg.clone())?;
            Some(pvg)
        } else {
            if cfg.kosm_bus.is_some() {
                // Attach benign multi-function function 0 at `00:<pvg_slot>.0` so EDK2 and
                // guest PCIe enumeration scan function 1 (`kosm-bus-pci`).
                pci_bus.add_device(Arc::new(PciDummyFunc0::new(0, slot_plan.pvg_slot)))?;
            }
            None
        };

        // 00:<pvg_slot>.1 optional native Kosm-Bus PCIe hub (Profil B Function 1)
        let kosm_bus = if cfg.kosm_bus.is_some() {
            let fs_cfg = if (kosm_svc_mask & KOSM_BUS_HOST_SVC_FS) != 0 {
                let share_path = match (&cfg.fs_path, &cfg.fs_supervisor_sock) {
                    (Some(p), _) => p.clone(),
                    (None, Some(_)) => PathBuf::new(),
                    (None, None) => {
                        return Err(
                            "--kosm-bus includes 'fs' which requires --fs-path <path> or --fs-supervisor-sock <path>"
                                .to_string(),
                        );
                    }
                };
                Some(FsConfig {
                    share_path,
                    fsd_bin: cfg.fs_bin.clone(),
                    tag: cfg.fs_tag.clone(),
                    cache_ms: cfg.fs_cache_ms,
                    writable: cfg.fs_writable,
                    project: cfg.fs_project,
                    noflush: cfg.fs_noflush,
                    quarantine: cfg.fs_quarantine,
                    fs_supervisor_socket: cfg.fs_supervisor_sock.clone(),
                })
            } else {
                None
            };
            let net_cfg = if kosm_net_active {
                Some(NetConfig {
                    mac: cfg.mac,
                    num_queues: cfg.net_queues.clamp(1, 4),
                    mtu: u32::from(cfg.mtu),
                    host_loopback: cfg.net_host_loopback,
                    host_fwds: cfg.hostfwds.clone(),
                    guest_fwds: cfg.net_guestfwds.clone(),
                })
            } else {
                None
            };
            let audio_cfg = if (kosm_svc_mask & KOSM_BUS_HOST_SVC_AUDIO) != 0 {
                Some(AudioConfig {
                    sample_rate: cfg.audio_rate,
                    channels: cfg.audio_channels,
                    initial_volume: cfg.audio_volume,
                    initial_muted: cfg.audio_muted,
                    enable_capture: cfg.audio_capture,
                })
            } else {
                None
            };
            let sync_kb = Arc::clone(&sync);
            let kb = Arc::new(
                KosmBusPci::create_with_helpers(
                    KosmBusPciConfig {
                        bdf: PciBdf::new(0, slot_plan.pvg_slot, 1),
                        run_dir: cfg.run_dir.clone(),
                        service_mask: kosm_svc_mask,
                        fs: fs_cfg,
                        net: net_cfg,
                        audio: audio_cfg,
                        clock_offset: Some(Arc::new(move || sync_kb.vtimer_offset())),
                    },
                    cfg.net_helper_sock.as_deref(),
                    cfg.audio_helper_sock.as_deref(),
                    Arc::clone(&gic),
                    Arc::clone(&stage2),
                )
                .map_err(|e| format!("create kosm-bus-pci: {e}"))?,
            );
            pci_bus.add_device(kb.clone())?;
            Some(kb)
        } else {
            None
        };

        // 9. Build lock-free MMIO router.
        let mut router_b = MmioRouter::builder();
        router_b
            .register(PFLASH0_BASE, PFLASH0_SIZE, pflash0.clone())
            .register(PFLASH1_BASE, PFLASH1_SIZE, pflash1.clone())
            .register(PL011_BASE, PL011_SIZE, pl011.clone())
            .register(PL031_BASE, PL031_SIZE, pl031)
            .register(FW_CFG_BASE, FW_CFG_SIZE, fw_cfg)
            .register(GED_BASE, GED_SIZE, ged.clone())
            .register(PCIE_ECAM_BASE, PCIE_ECAM_SIZE, pci_bus.ecam_device())
            .register(PCIE_MMIO32_BASE, PCIE_MMIO32_SIZE, pci_bus.mmio32_device())
            .register(PCIE_MMIO64_BASE, PCIE_MMIO64_SIZE, pci_bus.mmio64_device());
        if let Some(ref ag) = acpi_ged {
            router_b.register(ACPI_GED_BASE, ACPI_GED_SIZE, ag.clone());
        }
        if let Some(ref tpm) = tpm_crb {
            router_b.register(TPM_CRB_BASE, TPM_CRB_SIZE, tpm.clone());
        }
        let mmio = Arc::new(router_b.build().map_err(|e| format!("MmioRouter: {e}"))?);

        // 10. Write PID file before starting vCPUs/control server.
        let pid_file = cfg.resolved_pid_file().map(canonicalize_parent_for_unlink);
        if let Some(ref pf) = pid_file {
            if let Some(parent) = pf.parent()
                && !parent.as_os_str().is_empty()
            {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .map_err(|e| format!("mkdir pid_file parent: {e}"))?;
            }
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(pf)
                .map_err(|e| format!("open pid_file {}: {e}", pf.display()))?;
            writeln!(f, "{}", std::process::id())
                .map_err(|e| format!("write pid_file {}: {e}", pf.display()))?;
        }

        // 11. Spawn vCPU threads parked behind `start_guard` so control-socket bind and strict
        //     Seatbelt confinement finish strictly BEFORE guest instruction 0 executes.
        let phys = Arc::new(GuestPhysMap::new(Arc::clone(&mem), Some(Arc::clone(&pflash0))));
        let (vcpus, start_guard) = VcpuManager::spawn_with_sync_held(
            Arc::clone(&vm),
            VcpuRunConfig {
                num_vcpus: cfg.cpus,
                entry_pc: PFLASH0_BASE,
                boot_x0: DTB_GPA,
                tso: cfg.tso,
                require_tso: cfg.tso,
            },
            phys,
            mmio,
            Arc::clone(&sync),
        )?;
        let vcpus = Arc::new(vcpus);

        // 12. Start quiescent `<run_dir>/vmm.sock` control server.
        let sandbox_report = Arc::new(OnceLock::new());
        let control_target: Arc<dyn VmControlTarget> = Arc::new(MachineControlTarget {
            vcpus: Arc::clone(&vcpus),
            ged: Arc::clone(&ged),
            acpi_ged: acpi_ged.clone(),
            pflash1: Arc::clone(&pflash1),
            nvme_primary: nvme_primary.clone(),
            nvme_extras: nvme_extras.clone(),
            blk_devices: blk_devices.clone(),
            ahci: ahci.clone(),
            pvg_fwd: pvg_fwd.clone(),
            kosm_bus: kosm_bus.clone(),
            input: MachineInputRouter::new(kosm_bus.clone(), Arc::clone(&pl011)),
            mixer: Mutex::new((cfg.audio_volume, cfg.audio_muted)),
            sandbox_report: Arc::clone(&sandbox_report),
        });
        let vmm_sock_path = cfg.resolved_vmm_sock().map(canonicalize_parent_for_unlink);
        let mut control = match vmm_sock_path.clone() {
            Some(sock) => Some(
                ControlServer::start(sock, control_target)
                    .map_err(|e| format!("start ControlServer: {e}"))?,
            ),
            None => None,
        };

        // 13. Install async-signal-safe SIGTERM/SIGINT handler via self-pipe (0 idle wakeups/s).
        let sig_guard = SignalWatcher::install(Arc::clone(&vcpus));

        // 13b. Enter strict `(deny default)` Seatbelt confinement if all active subsystems are
        //      sandbox-eligible, strictly BEFORE releasing vCPU 0 to execute guest code.
        let unlink_owned =
            collect_strict_unlink_paths(&cfg, kosm_svc_mask, pid_file.as_deref(), vmm_sock_path.as_deref());
        let unlink_refs: Vec<&Path> = unlink_owned.iter().map(PathBuf::as_path).collect();
        let sandbox_status =
            match crate::sandbox::enter_strict_if_eligible_with_helpers(&cfg, helpers, &unlink_refs) {
                Ok(status) => status,
                Err(err) => {
                    if let Some(ref pf) = pid_file {
                        let _ = fs::remove_file(pf);
                    }
                    return Err(err);
                }
            };
        let report = SandboxReport::from_status(&sandbox_status);
        let unlink_rules = match sandbox_status {
            SandboxStatus::Applied { unlink_rules } => Some(unlink_rules),
            _ => None,
        };
        eprintln!("{}", report.startup_log_line(unlink_rules));
        let _ = sandbox_report.set(report);

        // 14. Release vCPUs and block until guest powers off, resets, or host requests quit/signal.
        start_guard.release();
        let exit_reason = vcpus.wait();

        // 15. Clean deterministic teardown order.
        drop(sig_guard);
        if let Some(ref mut srv) = control {
            srv.shutdown();
        }
        drop(control);
        drop(serial_sock_guard);
        ged.shutdown();
        if let Some(ref pvg) = pvg_fwd {
            pvg.begin_shutdown();
        }
        pci_bus.reset_all();
        if let Some(ref nvme) = nvme_primary {
            nvme.shutdown();
        }
        for nvme in &nvme_extras {
            nvme.shutdown();
        }
        for blk in &blk_devices {
            let _ = blk.flush_sync();
        }
        if let Some(ref tpm) = tpm_crb {
            tpm.shutdown();
        }
        let _ = pflash1.sync();
        pl011.flush();

        // Keep `host.sock` open across slow Stage-2 unmap / `hv_vm_destroy()` so
        // `guesthouse-pvg-host` only observes EOF when the kernel reaps this process at exit.
        let pvg_exit_hold = pvg_fwd.as_ref().and_then(|p| p.defer_socket_close_for_exit());

        // Drop PCIe & platform devices (unmapping BAR 2/4 and joining helper threads) before unmapping RAM.
        drop(ahci);
        drop(nvme_extras);
        drop(nvme_primary);
        drop(pvg_fwd);
        drop(kosm_bus);
        drop(pci_bus);
        drop(tpm_crb);
        drop(acpi_ged);

        // Unmap Stage-2 RAM and ROM before dropping VM.
        let _ = pflash0.unmap_from_vm(&vm);
        let _ = mem.unmap_from_vm(&vm);

        if let Some(ref pf) = pid_file {
            let _ = fs::remove_file(pf);
        }

        std::mem::forget(pvg_exit_hold);
        Ok(exit_reason)
    }
}

fn canonicalize_parent_for_unlink(path: PathBuf) -> PathBuf {
    let Some(name) = path.file_name() else {
        return path;
    };
    let Some(parent) = path.parent() else {
        return path;
    };
    if parent.as_os_str().is_empty() {
        return path;
    }
    match fs::canonicalize(parent) {
        Ok(real_parent) => real_parent.join(name),
        Err(_) => path,
    }
}

fn collect_strict_unlink_paths(
    cfg: &MachineConfig,
    kosm_svc_mask: u32,
    pid_file: Option<&Path>,
    vmm_sock: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(p) = pid_file {
        paths.push(p.to_path_buf());
    }
    if let Some(p) = vmm_sock {
        paths.push(p.to_path_buf());
    }
    if let Some(ref p) = cfg.serial_sock {
        paths.push(p.clone());
    }
    if !cfg.run_dir.as_os_str().is_empty() {
        if (kosm_svc_mask & KOSM_BUS_HOST_SVC_INPUT) != 0 {
            paths.push(cfg.run_dir.join(KOSM_INPUT_SHM_FILE));
            paths.push(cfg.run_dir.join(KOSM_INPUT_WAKE_FILE));
        }
        if (kosm_svc_mask & KOSM_BUS_HOST_SVC_STREAM) != 0 {
            paths.push(cfg.run_dir.join(KOSM_STREAM_SHM_FILE));
            paths.push(cfg.run_dir.join(KOSM_STREAM_WAKE_FILE));
            paths.push(cfg.run_dir.join(KOSM_DROP_SPACE_WAKE_FILE));
            paths.push(cfg.run_dir.join(KOSM_STREAM_AGENT_SOCK));
            paths.push(cfg.run_dir.join(KOSM_STREAM_CLIP_SOCK));
            paths.push(cfg.run_dir.join(KOSM_STREAM_APPS_SOCK));
            paths.push(cfg.run_dir.join(KOSM_STREAM_VDEC_SOCK));
        }
    }
    paths
}

struct SignalWatcher {
    write_fd: OwnedFd,
    thread: Option<thread::JoinHandle<()>>,
}

impl SignalWatcher {
    fn install(vcpus: Arc<VcpuManager>) -> Option<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: valid 2-int array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: descriptors came from `pipe()`.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        unsafe {
            let flags = libc::fcntl(write_fd.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(write_fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            libc::fcntl(read_fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(write_fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let thread = thread::Builder::new()
            .name("signal-watch".into())
            .spawn(move || {
                let mut byte = [0u8; 1];
                loop {
                    // SAFETY: blocking read of 1 byte on owned read_fd.
                    let n = unsafe { libc::read(read_fd.as_raw_fd(), byte.as_mut_ptr().cast(), 1) };
                    if n < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if n == 0 || byte[0] == 2 {
                        // Normal shutdown sentinel.
                        break;
                    }
                    // Byte 1 = SIGTERM/SIGINT received -> clean VM quit.
                    vcpus.request_shutdown(ExitReason::Quit);
                    break;
                }
            })
            .ok()?;

        // Publish pipe fd and install handlers strictly AFTER thread spawn succeeds so a
        // failed spawn can never leave a closed fd published in `SIGNAL_PIPE_WR`.
        SIGNAL_PIPE_WR.store(write_fd.as_raw_fd(), Ordering::Release);
        // SAFETY: `handle_termination_signal` only calls async-signal-safe `write(2)`.
        unsafe {
            libc::signal(libc::SIGTERM, handle_termination_signal as *const () as libc::sighandler_t);
            libc::signal(libc::SIGINT, handle_termination_signal as *const () as libc::sighandler_t);
        }

        Some(Self { write_fd, thread: Some(thread) })
    }
}

impl Drop for SignalWatcher {
    fn drop(&mut self) {
        SIGNAL_PIPE_WR.store(-1, Ordering::Release);
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
        }
        let sentinel = [2u8; 1];
        // SAFETY: non-blocking write to wake the watcher thread with sentinel 2.
        let _ = unsafe { libc::write(self.write_fd.as_raw_fd(), sentinel.as_ptr().cast(), 1) };
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}
