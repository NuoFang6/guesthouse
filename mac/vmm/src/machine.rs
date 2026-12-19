// SPDX-License-Identifier: GPL-2.0-or-later
//! Complete ARM64 Hypervisor.framework virtual machine assembler (`MachineConfig` + `Machine`),
//! wiring firmware, DTB, platform peripherals, PCIe/VirtIO/Kosm-Bus devices, `<run_dir>/vmm.sock`
//! control server, `SIGTERM`/`SIGINT` handling, and clean shutdown teardown.

use std::path::PathBuf;

use crate::virtio::blk::BlockFlushMode;
use crate::virtio::net::{DEFAULT_GUEST_MAC, HostFwd, parse_mac};

/// Complete validated configuration for launching a native `guesthouse-vmm` instance.
#[derive(Clone, Debug)]
pub struct MachineConfig {
    pub run_dir: PathBuf,
    pub cpus: u32,
    pub memory_mb: u64,
    pub code_path: PathBuf,
    pub vars_path: PathBuf,
    pub disks: Vec<PathBuf>,
    pub disk_serial: String,
    pub disk_queues: u16,
    pub disk_flush: BlockFlushMode,
    pub disk_nocache: bool,
    pub ram_swap_mb: u64,
    pub mac: [u8; 6],
    pub hostfwds: Vec<HostFwd>,
    pub mtu: u16,
    pub fw_cfg: Vec<(String, Vec<u8>)>,
    pub tso: bool,
    pub kosm_bus: Option<String>,
    pub console_log: Option<PathBuf>,
    pub vmm_sock: Option<PathBuf>,
    pub pid_file: Option<PathBuf>,
}

impl Default for MachineConfig {
    fn default() -> Self {
        Self {
            run_dir: PathBuf::new(),
            cpus: 4,
            memory_mb: 2048,
            code_path: PathBuf::new(),
            vars_path: PathBuf::new(),
            disks: Vec::new(),
            disk_serial: "win0".to_string(),
            disk_queues: 4,
            disk_flush: BlockFlushMode::Barrier,
            disk_nocache: false,
            ram_swap_mb: 0,
            mac: DEFAULT_GUEST_MAC,
            hostfwds: Vec::new(),
            mtu: 1500,
            fw_cfg: Vec::new(),
            tso: true,
            kosm_bus: None,
            console_log: None,
            vmm_sock: None,
            pid_file: None,
        }
    }
}

impl MachineConfig {
    /// Parse CLI arguments (excluding argv[0]) into a [`MachineConfig`] or an early exit notice.
    pub fn parse_args<I, S>(args: I) -> Result<CliParseOutcome, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut cfg = Self::default();
        let mut iter = args.into_iter().map(|s| s.as_ref().to_owned());

        let next_val = |flag: &str, it: &mut dyn Iterator<Item = String>| -> Result<String, String> {
            it.next().ok_or_else(|| format!("missing value for {flag}"))
        };

        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--version" | "-V" => return Ok(CliParseOutcome::Version),
                "--help" | "-h" => return Ok(CliParseOutcome::Help),
                "--run-dir" => cfg.run_dir = PathBuf::from(next_val("--run-dir", &mut iter)?),
                "--cpus" => {
                    let v = next_val("--cpus", &mut iter)?;
                    cfg.cpus = v.parse::<u32>().map_err(|_| format!("invalid --cpus '{v}'"))?;
                }
                "--memory-mb" => {
                    let v = next_val("--memory-mb", &mut iter)?;
                    cfg.memory_mb = v.parse::<u64>().map_err(|_| format!("invalid --memory-mb '{v}'"))?;
                }
                "--code" => cfg.code_path = PathBuf::from(next_val("--code", &mut iter)?),
                "--vars" => cfg.vars_path = PathBuf::from(next_val("--vars", &mut iter)?),
                "--disk" => cfg.disks.push(PathBuf::from(next_val("--disk", &mut iter)?)),
                "--disk-serial" => cfg.disk_serial = next_val("--disk-serial", &mut iter)?,
                "--disk-queues" => {
                    let v = next_val("--disk-queues", &mut iter)?;
                    cfg.disk_queues = v.parse::<u16>().map_err(|_| format!("invalid --disk-queues '{v}'"))?;
                }
                "--disk-flush" => {
                    let v = next_val("--disk-flush", &mut iter)?;
                    cfg.disk_flush = BlockFlushMode::parse(&v)?;
                }
                "--disk-nocache" => {
                    let v = next_val("--disk-nocache", &mut iter)?;
                    cfg.disk_nocache = parse_bool_flag("--disk-nocache", &v)?;
                }
                "--ram-swap-mb" => {
                    let v = next_val("--ram-swap-mb", &mut iter)?;
                    cfg.ram_swap_mb = v.parse::<u64>().map_err(|_| format!("invalid --ram-swap-mb '{v}'"))?;
                }
                "--mac" => {
                    let v = next_val("--mac", &mut iter)?;
                    cfg.mac = parse_mac(&v)?;
                }
                "--hostfwd" => {
                    let v = next_val("--hostfwd", &mut iter)?;
                    cfg.hostfwds.push(HostFwd::parse(&v)?);
                }
                "--mtu" => {
                    let v = next_val("--mtu", &mut iter)?;
                    cfg.mtu = v.parse::<u16>().map_err(|_| format!("invalid --mtu '{v}'"))?;
                }
                "--fw-cfg" => {
                    let v = next_val("--fw-cfg", &mut iter)?;
                    let (name, val) = v
                        .split_once('=')
                        .ok_or_else(|| format!("invalid --fw-cfg '{v}' (expected name=value)"))?;
                    if name.is_empty() {
                        return Err("--fw-cfg name must not be empty".to_string());
                    }
                    cfg.fw_cfg.push((name.to_owned(), val.as_bytes().to_vec()));
                }
                "--tso" => {
                    let v = next_val("--tso", &mut iter)?;
                    cfg.tso = parse_bool_flag("--tso", &v)?;
                }
                "--kosm-bus" => {
                    let v = next_val("--kosm-bus", &mut iter)?;
                    // Validate service tokens eagerly.
                    let _ = crate::pci::parse_kosm_bus_services(&v)?;
                    cfg.kosm_bus = Some(v);
                }
                "--console-log" => cfg.console_log = Some(PathBuf::from(next_val("--console-log", &mut iter)?)),
                "--vmm-sock" => cfg.vmm_sock = Some(PathBuf::from(next_val("--vmm-sock", &mut iter)?)),
                "--pid-file" => cfg.pid_file = Some(PathBuf::from(next_val("--pid-file", &mut iter)?)),
                other => return Err(format!("unknown argument '{other}' (try --help)")),
            }
        }

        cfg.validate()?;
        Ok(CliParseOutcome::Run(Box::new(cfg)))
    }

    /// Validate required fields and numeric ranges before creating a VM.
    pub fn validate(&self) -> Result<(), String> {
        if self.cpus == 0 || self.cpus > 64 {
            return Err(format!("--cpus {} must be in 1..=64", self.cpus));
        }
        if self.memory_mb < 64 {
            return Err(format!("--memory-mb {} must be at least 64 MiB", self.memory_mb));
        }
        let ram_bytes = self
            .memory_mb
            .checked_mul(1024 * 1024)
            .ok_or_else(|| "--memory-mb overflow".to_string())?;
        if ram_bytes > crate::layout::MAX_RAM_SIZE {
            return Err(format!("--memory-mb {} exceeds 40-bit IPA RAM ceiling", self.memory_mb));
        }
        if self.code_path.as_os_str().is_empty() {
            return Err("--code <edk2-aarch64-code.fd> is required".to_string());
        }
        if self.vars_path.as_os_str().is_empty() {
            return Err("--vars <vars.fd> is required".to_string());
        }
        if self.disk_queues == 0 || self.disk_queues > 8 {
            return Err(format!("--disk-queues {} must be in 1..=8", self.disk_queues));
        }
        if self.mtu < 576 {
            return Err(format!("--mtu {} must be at least 576", self.mtu));
        }
        if self.kosm_bus.is_some() && self.run_dir.as_os_str().is_empty() {
            return Err("--kosm-bus requires --run-dir <path>".to_string());
        }
        Ok(())
    }

    /// Resolved control socket path (`--vmm-sock` or `<run_dir>/vmm.sock`).
    pub fn resolved_vmm_sock(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.vmm_sock {
            Some(p.clone())
        } else if !self.run_dir.as_os_str().is_empty() {
            Some(self.run_dir.join("vmm.sock"))
        } else {
            None
        }
    }

    /// Resolved PID file path (`--pid-file` or `<run_dir>/vmm.pid`).
    pub fn resolved_pid_file(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.pid_file {
            Some(p.clone())
        } else if !self.run_dir.as_os_str().is_empty() {
            Some(self.run_dir.join("vmm.pid"))
        } else {
            None
        }
    }

    /// Resolved serial console log path (`--console-log` or `<run_dir>/console.log`).
    pub fn resolved_console_log(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.console_log {
            Some(p.clone())
        } else if !self.run_dir.as_os_str().is_empty() {
            Some(self.run_dir.join("console.log"))
        } else {
            None
        }
    }
}

/// Result of parsing `guesthouse-vmm` CLI flags.
#[derive(Debug)]
pub enum CliParseOutcome {
    Version,
    Help,
    Run(Box<MachineConfig>),
}

fn parse_bool_flag(flag: &str, v: &str) -> Result<bool, String> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Ok(true),
        "0" | "false" | "off" | "no" => Ok(false),
        other => Err(format!("invalid {flag} '{other}' (expected 0 or 1)")),
    }
}

/// Usage help text printed by `--help`.
pub const CLI_USAGE: &str = "\
Usage: guesthouse-vmm [OPTIONS]

Options:
  --run-dir <path>              Runtime directory (default for vmm.sock, vmm.pid, console.log)
  --cpus <N>                    Number of vCPUs (1..=64, default: 4)
  --memory-mb <MiB>             Guest RAM size in MiB (default: 2048)
  --code <path>                 Read-only UEFI code flash image (edk2-aarch64-code.fd)
  --vars <path>                 Persistent UEFI NVRAM flash image (vars.fd)
  --disk <path>                 Raw disk image (repeatable; first is primary boot disk)
  --disk-serial <str>           Primary virtio-blk serial (default: win0)
  --disk-queues <N>             Virtio-blk queue count (1..=8, default: 4)
  --disk-flush <mode>           Flush mode: barrier | full | none (default: barrier)
  --disk-nocache <0|1>          Use Darwin F_NOCACHE on disk files (default: 0)
  --ram-swap-mb <MiB>           Built-in ram-swap (pv-hswap) size in MiB (default: 0)
  --mac <xx:xx:xx:xx:xx:xx>     Guest virtio-net MAC address
  --hostfwd <tcp:host:guest>    Forward 127.0.0.1:host -> 10.0.2.15:guest (repeatable)
  --mtu <bytes>                 Virtio-net MTU (default: 1500)
  --fw-cfg <name=value>         Register fw_cfg file entry (repeatable)
  --tso <0|1>                   Enable Apple Silicon ACTLR_EL1.EnTSO (default: 1)
  --kosm-bus <services>         Attach native kosm-bus-pci at 00:10.1 (e.g. input+stream)
  --console-log <path>          PL011 serial console log file path
  --vmm-sock <path>             Control Unix socket path (default: <run-dir>/vmm.sock)
  --pid-file <path>             PID file path (default: <run-dir>/vmm.pid)
  -V, --version                 Print version
  -h, --help                    Show this help";

// ---------------------------------------------------------------------------
// Live Apple Silicon Hypervisor.framework Machine Assembly & Execution
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod runtime {
    use std::fs;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::thread;

    use guesthouse_hvf_sys::{Vm, VmConfig};

    use crate::control::ControlServer;
    use crate::devices::{FwCfg, Ged, Pl011, Pl031};
    use crate::dtb::{DtbConfig, build_guest_dtb};
    use crate::firmware::{PFlashNvram, PFlashRom};
    use crate::gic::GicController;
    use crate::layout::{
        DTB_GPA, FW_CFG_BASE, FW_CFG_SIZE, GED_BASE, GED_SIZE, IPA_BITS, PCIE_ECAM_BASE,
        PCIE_ECAM_SIZE, PCIE_MMIO32_BASE, PCIE_MMIO32_SIZE, PCIE_MMIO64_BASE, PCIE_MMIO64_SIZE,
        PFLASH0_BASE, PFLASH0_SIZE, PFLASH1_BASE, PFLASH1_SIZE, PL011_BASE, PL011_SIZE,
        PL031_BASE, PL031_SIZE, RAM_BASE,
    };
    use crate::machine::MachineConfig;
    use crate::mem::{GuestMemory, HvfStage2Mapper};
    use crate::mmio::MmioRouter;
    use crate::pci::{
        KosmBusPci, PciBdf, PciBus, PciDummyFunc0, PciHostBridge, parse_kosm_bus_services,
    };
    use crate::psci::ExitReason;
    use crate::traits::{AccelStats, BlockStats, IrqSink, Stage2Mapper, VmControlTarget, VmStatus};
    use crate::vcpu::{GuestPhysMap, VcpuManager, VcpuRunConfig};
    use crate::virtio::{
        FileBlockBackend, RamSwapBackend, VirtioBlkDevice, VirtioNetConfig, VirtioNetDevice,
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
        pflash1: Arc<PFlashNvram>,
        blk_devices: Vec<Arc<VirtioBlkDevice>>,
        kosm_bus: Option<Arc<KosmBusPci>>,
        mixer: Mutex<(u8, bool)>,
    }

    impl VmControlTarget for MachineControlTarget {
        fn status(&self) -> VmStatus {
            self.vcpus.status()
        }

        fn stop(&self) -> Result<(), String> {
            self.vcpus.stop()?;
            if let Some(ref kb) = self.kosm_bus {
                kb.vm_state_change(false);
            }
            for blk in &self.blk_devices {
                let _ = blk.flush_sync();
            }
            let _ = self.pflash1.sync();
            Ok(())
        }

        fn cont(&self) -> Result<(), String> {
            self.vcpus.cont()?;
            // Notify Kosm-Bus strictly after `vcpus.cont()` updates `vtimer_offset`.
            if let Some(ref kb) = self.kosm_bus {
                kb.vm_state_change(true);
            }
            Ok(())
        }

        fn powerdown(&self) -> Result<(), String> {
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

        fn send_key(&self, _qcode: &str) -> Result<(), String> {
            Ok(())
        }

        fn block_stats(&self) -> BlockStats {
            let mut wr = 0u64;
            let mut rd = 0u64;
            if let Some(primary) = self.blk_devices.first() {
                wr = primary.wr_bytes();
                rd = primary.rd_bytes();
            }
            BlockStats { hd_wr_bytes: wr, hd_rd_bytes: rd, cd_rd_bytes: 0 }
        }

        fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<(u8, bool), String> {
            let mut g = self.mixer.lock().unwrap();
            if let Some((lvl, muted)) = desired {
                *g = (lvl.min(100), muted);
            }
            Ok(*g)
        }

        fn accel_stats(&self) -> AccelStats {
            self.vcpus.accel_stats()
        }
    }

    /// Assembled and runnable native ARM64 virtual machine.
    pub struct Machine;

    impl Machine {
        /// Create, boot, and run the VM until shutdown (`PowerOff`, `Reset`, `Quit`, or signal).
        pub fn run(cfg: MachineConfig) -> Result<ExitReason, String> {
            cfg.validate()?;

            if !cfg.run_dir.as_os_str().is_empty() {
                fs::create_dir_all(&cfg.run_dir)
                    .map_err(|e| format!("create run_dir {}: {e}", cfg.run_dir.display()))?;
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
            let ram_size = usize::try_from(cfg.memory_mb * 1024 * 1024)
                .map_err(|_| "RAM size overflows usize".to_string())?;
            let mem = if !cfg.run_dir.as_os_str().is_empty() {
                GuestMemory::new_in_dir(&cfg.run_dir, RAM_BASE, ram_size)
            } else {
                GuestMemory::new(ram_size)
            }
            .map_err(|e| format!("GuestMemory allocation ({} MiB): {e}", cfg.memory_mb))?;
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
            let _ = unsafe { libc::getentropy(kaslr_bytes.as_mut_ptr().cast(), kaslr_bytes.len()) };
            let dtb = build_guest_dtb(&DtbConfig {
                num_vcpus: cfg.cpus,
                ram_size: ram_size as u64,
                bootargs: None,
                kaslr_seed: Some(u64::from_le_bytes(kaslr_bytes)),
            })?;
            mem.write_bytes(DTB_GPA, &dtb)
                .ok_or_else(|| "failed to write DTB into guest RAM".to_string())?;

            // 6. Instantiate platform devices: PL011, PL031, fw_cfg, GED/PL061.
            let console_path = cfg.resolved_console_log();
            let pl011 = Arc::new(
                Pl011::new(Arc::clone(&gic), console_path.as_deref())
                    .map_err(|e| format!("open console log: {e}"))?,
            );
            let pl031 = Arc::new(Pl031::new(Arc::clone(&gic)));
            let fw_cfg = Arc::new(FwCfg::new(cfg.cpus, Arc::clone(&mem)));
            for (name, data) in &cfg.fw_cfg {
                fw_cfg.add_file(name, data.clone());
            }
            let ged = Arc::new(Ged::new(Arc::clone(&gic)));

            // 7. Assemble PCIe Root Complex and devices.
            let pci_bus = Arc::new(PciBus::new());
            pci_bus.add_device(Arc::new(PciHostBridge::new()))?;

            // 00:01.0 virtio-net-pci
            let net_dev = Arc::new(VirtioNetDevice::new(VirtioNetConfig {
                mac: cfg.mac,
                mtu: cfg.mtu,
                host_loopback: false,
                hostfwds: cfg.hostfwds.clone(),
            }));
            pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                PciBdf::new(0, 1, 0),
                net_dev,
                Arc::clone(&mem),
                Arc::clone(&gic),
            )))?;

            // 00:02.0 primary virtio-blk-pci (+ 00:05.0+ extra disks if repeated)
            let mut blk_devices: Vec<Arc<VirtioBlkDevice>> = Vec::new();
            for (idx, disk_path) in cfg.disks.iter().enumerate() {
                let (bdf, serial) = if idx == 0 {
                    (PciBdf::new(0, 2, 0), cfg.disk_serial.clone())
                } else {
                    (PciBdf::new(0, 4 + idx as u8, 0), format!("extra{idx}"))
                };
                let backend = Arc::new(
                    FileBlockBackend::open(disk_path, serial, cfg.disk_flush, cfg.disk_nocache, false)
                        .map_err(|e| format!("open --disk {}: {e}", disk_path.display()))?,
                );
                let blk = Arc::new(VirtioBlkDevice::new(backend, cfg.disk_queues));
                pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                    bdf,
                    blk.clone(),
                    Arc::clone(&mem),
                    Arc::clone(&gic),
                )))?;
                blk_devices.push(blk);
            }

            // 00:03.0 optional built-in ram-swap (pv-hswap)
            if cfg.ram_swap_mb > 0 {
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
                    PciBdf::new(0, 3, 0),
                    swap_blk,
                    Arc::clone(&mem),
                    Arc::clone(&gic),
                )))?;
            }

            // 00:04.0 virtio-rng-pci
            let rng_dev = Arc::new(VirtioRngDevice::new());
            pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                PciBdf::new(0, 4, 0),
                rng_dev,
                Arc::clone(&mem),
                Arc::clone(&gic),
            )))?;

            // 00:10.1 optional native Kosm-Bus PCIe hub (Profil B)
            let vcpu_clock_ref: Arc<OnceLock<Arc<VcpuManager>>> = Arc::new(OnceLock::new());
            let kosm_bus = if let Some(ref services_spec) = cfg.kosm_bus {
                let svc_mask = parse_kosm_bus_services(services_spec)?;
                // Attach benign multi-function function 0 at 00:10.0 so EDK2 and Linux scan 00:10.1.
                pci_bus.add_device(Arc::new(PciDummyFunc0::new(0, 0x10)))?;
                let clock_ref = Arc::clone(&vcpu_clock_ref);
                let kb = Arc::new(
                    KosmBusPci::create(
                        PciBdf::new(0, 0x10, 1),
                        cfg.run_dir.clone(),
                        svc_mask,
                        Arc::clone(&gic),
                        Arc::clone(&stage2),
                        Arc::new(move || clock_ref.get().map_or(0, |m| m.vtimer_offset())),
                    )
                    .map_err(|e| format!("create kosm-bus-pci: {e}"))?,
                );
                pci_bus.add_device(kb.clone())?;
                Some(kb)
            } else {
                None
            };

            // 8. Build lock-free MMIO router.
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
            let mmio = Arc::new(router_b.build().map_err(|e| format!("MmioRouter: {e}"))?);

            // 9. Write PID file before starting vCPUs/control server.
            let pid_file = cfg.resolved_pid_file();
            if let Some(ref pf) = pid_file {
                if let Some(parent) = pf.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent).map_err(|e| format!("mkdir pid_file parent: {e}"))?;
                }
                fs::write(pf, format!("{}\n", std::process::id()))
                    .map_err(|e| format!("write pid_file {}: {e}", pf.display()))?;
            }

            // 10. Spawn vCPU threads (vCPU 0 boots at PC=0, X0=RAM_BASE, TSO per config).
            let phys = Arc::new(GuestPhysMap::new(Arc::clone(&mem), Some(Arc::clone(&pflash0))));
            let vcpus = Arc::new(VcpuManager::spawn(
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
            )?);
            let _ = vcpu_clock_ref.set(Arc::clone(&vcpus));

            // 11. Start quiescent `<run_dir>/vmm.sock` control server.
            let control_target: Arc<dyn VmControlTarget> = Arc::new(MachineControlTarget {
                vcpus: Arc::clone(&vcpus),
                ged,
                pflash1: Arc::clone(&pflash1),
                blk_devices: blk_devices.clone(),
                kosm_bus: kosm_bus.clone(),
                mixer: Mutex::new((100, false)),
            });
            let mut control = match cfg.resolved_vmm_sock() {
                Some(sock) => Some(
                    ControlServer::start(sock, control_target)
                        .map_err(|e| format!("start ControlServer: {e}"))?,
                ),
                None => None,
            };

            // 12. Install async-signal-safe SIGTERM/SIGINT handler via self-pipe (0 idle wakeups/s).
            let sig_guard = SignalWatcher::install(Arc::clone(&vcpus));

            // 13. Block until guest powers off, resets, or host requests quit/signal.
            let exit_reason = vcpus.wait();

            // 14. Clean deterministic teardown order.
            drop(sig_guard);
            if let Some(ref mut srv) = control {
                srv.shutdown();
            }
            pci_bus.reset_all();
            for blk in &blk_devices {
                let _ = blk.flush_sync();
            }
            let _ = pflash1.sync();
            pl011.flush();

            // Unmap Stage-2 RAM and ROM before dropping VM.
            let _ = pflash0.unmap_from_vm(&vm);
            let _ = mem.unmap_from_vm(&vm);
            drop(kosm_bus);
            drop(pci_bus);

            if let Some(ref pf) = pid_file {
                let _ = fs::remove_file(pf);
            }

            Ok(exit_reason)
        }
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
            SIGNAL_PIPE_WR.store(write_fd.as_raw_fd(), Ordering::Release);
            // SAFETY: `handle_termination_signal` only calls async-signal-safe `write(2)`.
            unsafe {
                libc::signal(libc::SIGTERM, handle_termination_signal as *const () as libc::sighandler_t);
                libc::signal(libc::SIGINT, handle_termination_signal as *const () as libc::sighandler_t);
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
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use runtime::Machine;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parser_handles_all_required_flags_and_defaults() {
        let outcome = MachineConfig::parse_args([
            "--run-dir",
            "/tmp/test-run",
            "--cpus",
            "6",
            "--memory-mb",
            "4096",
            "--code",
            "/tmp/edk2-aarch64-code.fd",
            "--vars",
            "/tmp/vars.fd",
            "--disk",
            "/tmp/disk.raw",
            "--disk-serial",
            "win0",
            "--disk-queues",
            "4",
            "--disk-flush",
            "barrier",
            "--disk-nocache",
            "1",
            "--ram-swap-mb",
            "1024",
            "--mac",
            "52:54:00:aa:bb:cc",
            "--hostfwd",
            "tcp:2252:22",
            "--hostfwd",
            "tcp:8080:80",
            "--mtu",
            "32768",
            "--fw-cfg",
            "opt/com.ruxn.guesthouse/tso=1",
            "--fw-cfg",
            "opt/com.ruxn.guesthouse/graphics=kosm",
            "--tso",
            "1",
            "--kosm-bus",
            "input+stream",
        ])
        .unwrap();

        let CliParseOutcome::Run(cfg) = outcome else {
            panic!("expected Run outcome");
        };
        assert_eq!(cfg.cpus, 6);
        assert_eq!(cfg.memory_mb, 4096);
        assert_eq!(cfg.disks.len(), 1);
        assert_eq!(cfg.disk_serial, "win0");
        assert_eq!(cfg.disk_queues, 4);
        assert_eq!(cfg.disk_flush, BlockFlushMode::Barrier);
        assert!(cfg.disk_nocache);
        assert_eq!(cfg.ram_swap_mb, 1024);
        assert_eq!(cfg.mac, [0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc]);
        assert_eq!(
            cfg.hostfwds,
            vec![HostFwd { host_port: 2252, guest_port: 22 }, HostFwd { host_port: 8080, guest_port: 80 }]
        );
        assert_eq!(cfg.mtu, 32768);
        assert_eq!(cfg.fw_cfg.len(), 2);
        assert!(cfg.tso);
        assert_eq!(cfg.kosm_bus.as_deref(), Some("input+stream"));
        assert_eq!(cfg.resolved_vmm_sock(), Some(PathBuf::from("/tmp/test-run/vmm.sock")));
        assert_eq!(cfg.resolved_pid_file(), Some(PathBuf::from("/tmp/test-run/vmm.pid")));
        assert_eq!(cfg.resolved_console_log(), Some(PathBuf::from("/tmp/test-run/console.log")));
    }

    #[test]
    fn cli_parser_rejects_missing_required_or_invalid_flags() {
        assert!(MachineConfig::parse_args(["--cpus", "4"]).is_err());
        assert!(MachineConfig::parse_args(["--code", "a", "--vars", "b", "--disk-flush", "bogus"]).is_err());
        assert!(MachineConfig::parse_args(["--code", "a", "--vars", "b", "--hostfwd", "udp:1:2"]).is_err());
        assert!(MachineConfig::parse_args(["--code", "a", "--vars", "b", "--mac", "ff:ff:ff:ff:ff:ff"]).is_err());
        assert!(matches!(MachineConfig::parse_args(["--version"]).unwrap(), CliParseOutcome::Version));
        assert!(matches!(MachineConfig::parse_args(["--help"]).unwrap(), CliParseOutcome::Help));
    }
}
