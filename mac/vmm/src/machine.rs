// SPDX-License-Identifier: GPL-2.0-or-later
//! Complete ARM64 Hypervisor.framework virtual machine assembler (`MachineConfig` + `Machine`),
//! wiring firmware, DTB, platform peripherals, PCIe/VirtIO/Kosm-Bus devices, `<run_dir>/vmm.sock`
//! control server, `SIGTERM`/`SIGINT` handling, and clean shutdown teardown.

use std::net::Ipv4Addr;
use std::path::PathBuf;

use kosm_bus_host::{
    KOSM_BUS_HOST_SVC_FS, KOSM_BUS_HOST_SVC_NET, NetGuestFwd, NetHostFwd,
};

use crate::pci::PciBdf;
use crate::virtio::blk::BlockFlushMode;
use crate::virtio::net::{DEFAULT_GUEST_MAC, parse_mac};

const DEFAULT_VIRTIO_NET_MTU: u16 = 1500;
const DEFAULT_KOSM_NET_MTU: u16 = 32_768;
const DEFAULT_PVG_HOSTMEM_MB: u64 = 512;
const MIN_PVG_HOSTMEM_MB: u64 = 256;
const MAX_PVG_HOSTMEM_MB: u64 = 16_384;
const DEFAULT_LINUX_PVG_SLOT: u8 = 0x10;
const DEFAULT_WINDOWS_PVG_SLOT: u8 = 0x06;
const DEFAULT_FS_TAG: &str = "guesthouse-fs";
const DEFAULT_FS_CACHE_MS: u32 = 5000;
const DEFAULT_NET_QUEUES: u16 = 2;
const DEFAULT_AUDIO_RATE: u32 = 48_000;
const DEFAULT_AUDIO_CHANNELS: u16 = 2;
const DEFAULT_AUDIO_VOLUME: u8 = 204;

/// Target guest operating system profile controlling default ACPI, storage, and PCI layout.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum GuestOs {
    #[default]
    Linux,
    Windows,
}

impl GuestOs {
    /// Parse a `--guest` value (`"linux"` or `"windows"`).
    pub fn parse(v: &str) -> Result<Self, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "linux" => Ok(Self::Linux),
            "windows" => Ok(Self::Windows),
            other => Err(format!("invalid --guest '{other}' (expected linux or windows)")),
        }
    }
}

/// Primary boot disk controller type attached at `00:02.0` (unless displaced by `--pvg-slot`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum DiskController {
    #[default]
    Virtio,
    Nvme,
}

impl DiskController {
    /// Parse a `--disk-controller` value (`"virtio"` or `"nvme"`).
    pub fn parse(v: &str) -> Result<Self, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "virtio" => Ok(Self::Virtio),
            "nvme" => Ok(Self::Nvme),
            other => Err(format!("invalid --disk-controller '{other}' (expected virtio or nvme)")),
        }
    }
}

/// Complete validated configuration for launching a native `guesthouse-vmm` instance.
#[derive(Clone, Debug)]
pub struct MachineConfig {
    pub guest: GuestOs,
    pub acpi: bool,
    pub smbios: bool,
    pub smbios_oem: Vec<String>,
    pub run_dir: PathBuf,
    pub cpus: u32,
    pub memory_mb: u64,
    pub code_path: PathBuf,
    pub vars_path: PathBuf,
    pub disks: Vec<PathBuf>,
    pub disk_controller: DiskController,
    pub disk_serial: String,
    pub disk_queues: u16,
    pub disk_flush: BlockFlushMode,
    pub disk_nocache: bool,
    pub ram_swap_mb: u64,
    pub no_net: bool,
    pub mac: [u8; 6],
    pub hostfwds: Vec<NetHostFwd>,
    pub mtu: u16,
    pub fw_cfg: Vec<(String, Vec<u8>)>,
    pub tso: bool,
    pub kosm_bus: Option<String>,
    pub console_log: Option<PathBuf>,
    pub vmm_sock: Option<PathBuf>,
    pub pid_file: Option<PathBuf>,
    pub tpm_socket: Option<PathBuf>,
    pub tpm_builtin: bool,
    pub pvg_slot: u8,
    pub pvg_socket: Option<PathBuf>,
    pub pvg_rom: Option<PathBuf>,
    pub pvg_hostmem_mb: u64,
    pub pvg_kosm_only: bool,
    pub fs_path: Option<PathBuf>,
    pub fs_bin: Option<PathBuf>,
    pub fs_tag: String,
    pub fs_writable: bool,
    pub fs_project: bool,
    pub fs_noflush: bool,
    pub fs_quarantine: bool,
    pub fs_cache_ms: u32,
    pub net_queues: u16,
    pub net_host_loopback: bool,
    pub net_guestfwds: Vec<NetGuestFwd>,
    pub audio_rate: u32,
    pub audio_channels: u16,
    pub audio_volume: u8,
    pub audio_muted: bool,
    pub audio_capture: bool,
    pub balloon: bool,
}

impl Default for MachineConfig {
    fn default() -> Self {
        Self {
            guest: GuestOs::Linux,
            acpi: false,
            smbios: true,
            smbios_oem: Vec::new(),
            run_dir: PathBuf::new(),
            cpus: 4,
            memory_mb: 2048,
            code_path: PathBuf::new(),
            vars_path: PathBuf::new(),
            disks: Vec::new(),
            disk_controller: DiskController::Virtio,
            disk_serial: "win0".to_string(),
            disk_queues: 4,
            disk_flush: BlockFlushMode::Barrier,
            disk_nocache: false,
            ram_swap_mb: 0,
            no_net: false,
            mac: DEFAULT_GUEST_MAC,
            hostfwds: Vec::new(),
            mtu: DEFAULT_VIRTIO_NET_MTU,
            fw_cfg: Vec::new(),
            tso: true,
            kosm_bus: None,
            console_log: None,
            vmm_sock: None,
            pid_file: None,
            tpm_socket: None,
            tpm_builtin: false,
            pvg_slot: DEFAULT_LINUX_PVG_SLOT,
            pvg_socket: None,
            pvg_rom: None,
            pvg_hostmem_mb: 0,
            pvg_kosm_only: true,
            fs_path: None,
            fs_bin: None,
            fs_tag: DEFAULT_FS_TAG.to_string(),
            fs_writable: false,
            fs_project: false,
            fs_noflush: false,
            fs_quarantine: false,
            fs_cache_ms: DEFAULT_FS_CACHE_MS,
            net_queues: DEFAULT_NET_QUEUES,
            net_host_loopback: false,
            net_guestfwds: Vec::new(),
            audio_rate: DEFAULT_AUDIO_RATE,
            audio_channels: DEFAULT_AUDIO_CHANNELS,
            audio_volume: DEFAULT_AUDIO_VOLUME,
            audio_muted: false,
            audio_capture: false,
            balloon: true,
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
        let mut guest_opt: Option<GuestOs> = None;
        let mut acpi_opt: Option<bool> = None;
        let mut smbios_opt: Option<bool> = None;
        let mut disk_controller_opt: Option<DiskController> = None;
        let mut pvg_slot_opt: Option<u8> = None;
        let mut tpm_builtin_opt: Option<bool> = None;
        let mut mtu_explicit = false;
        let mut pvg_hostmem_explicit = false;

        let next_val = |flag: &str, it: &mut dyn Iterator<Item = String>| -> Result<String, String> {
            it.next().ok_or_else(|| format!("missing value for {flag}"))
        };

        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--version" | "-V" => return Ok(CliParseOutcome::Version),
                "--help" | "-h" => return Ok(CliParseOutcome::Help),
                "--guest" => {
                    let v = next_val("--guest", &mut iter)?;
                    guest_opt = Some(GuestOs::parse(&v)?);
                }
                "--acpi" => {
                    let v = next_val("--acpi", &mut iter)?;
                    acpi_opt = Some(parse_bool_flag("--acpi", &v)?);
                }
                "--smbios" => {
                    let v = next_val("--smbios", &mut iter)?;
                    smbios_opt = Some(parse_bool_flag("--smbios", &v)?);
                }
                "--smbios-oem" => {
                    cfg.smbios_oem.push(next_val("--smbios-oem", &mut iter)?);
                }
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
                "--disk-controller" => {
                    let v = next_val("--disk-controller", &mut iter)?;
                    disk_controller_opt = Some(DiskController::parse(&v)?);
                }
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
                "--no-net" => {
                    let v = next_val("--no-net", &mut iter)?;
                    cfg.no_net = parse_bool_flag("--no-net", &v)?;
                }
                "--mac" => {
                    let v = next_val("--mac", &mut iter)?;
                    cfg.mac = parse_mac(&v)?;
                }
                "--hostfwd" => {
                    let v = next_val("--hostfwd", &mut iter)?;
                    cfg.hostfwds.push(parse_hostfwd(&v)?);
                }
                "--mtu" => {
                    let v = next_val("--mtu", &mut iter)?;
                    cfg.mtu = v.parse::<u16>().map_err(|_| format!("invalid --mtu '{v}'"))?;
                    mtu_explicit = true;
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
                "--tpm-socket" => cfg.tpm_socket = Some(PathBuf::from(next_val("--tpm-socket", &mut iter)?)),
                "--tpm-builtin" => {
                    let v = next_val("--tpm-builtin", &mut iter)?;
                    tpm_builtin_opt = Some(parse_bool_flag("--tpm-builtin", &v)?);
                }
                "--pvg-slot" => {
                    let v = next_val("--pvg-slot", &mut iter)?;
                    pvg_slot_opt = Some(parse_pci_slot("--pvg-slot", &v)?);
                }
                "--pvg-socket" => cfg.pvg_socket = Some(PathBuf::from(next_val("--pvg-socket", &mut iter)?)),
                "--pvg-rom" => cfg.pvg_rom = Some(PathBuf::from(next_val("--pvg-rom", &mut iter)?)),
                "--pvg-hostmem-mb" => {
                    let v = next_val("--pvg-hostmem-mb", &mut iter)?;
                    cfg.pvg_hostmem_mb =
                        v.parse::<u64>().map_err(|_| format!("invalid --pvg-hostmem-mb '{v}'"))?;
                    pvg_hostmem_explicit = true;
                }
                "--pvg-kosm-only" => {
                    let v = next_val("--pvg-kosm-only", &mut iter)?;
                    cfg.pvg_kosm_only = parse_bool_flag("--pvg-kosm-only", &v)?;
                }
                "--fs-path" => cfg.fs_path = Some(PathBuf::from(next_val("--fs-path", &mut iter)?)),
                "--fs-bin" => cfg.fs_bin = Some(PathBuf::from(next_val("--fs-bin", &mut iter)?)),
                "--fs-tag" => cfg.fs_tag = next_val("--fs-tag", &mut iter)?,
                "--fs-writable" => {
                    let v = next_val("--fs-writable", &mut iter)?;
                    cfg.fs_writable = parse_bool_flag("--fs-writable", &v)?;
                }
                "--fs-project" => {
                    let v = next_val("--fs-project", &mut iter)?;
                    cfg.fs_project = parse_bool_flag("--fs-project", &v)?;
                }
                "--fs-noflush" => {
                    let v = next_val("--fs-noflush", &mut iter)?;
                    cfg.fs_noflush = parse_bool_flag("--fs-noflush", &v)?;
                }
                "--fs-quarantine" => {
                    let v = next_val("--fs-quarantine", &mut iter)?;
                    cfg.fs_quarantine = parse_bool_flag("--fs-quarantine", &v)?;
                }
                "--fs-cache-ms" => {
                    let v = next_val("--fs-cache-ms", &mut iter)?;
                    cfg.fs_cache_ms = v.parse::<u32>().map_err(|_| format!("invalid --fs-cache-ms '{v}'"))?;
                }
                "--net-queues" => {
                    let v = next_val("--net-queues", &mut iter)?;
                    cfg.net_queues = v
                        .parse::<u16>()
                        .map_err(|_| format!("invalid --net-queues '{v}'"))?
                        .clamp(1, 4);
                }
                "--net-host-loopback" => {
                    let v = next_val("--net-host-loopback", &mut iter)?;
                    cfg.net_host_loopback = parse_bool_flag("--net-host-loopback", &v)?;
                }
                "--net-guestfwd" => {
                    let v = next_val("--net-guestfwd", &mut iter)?;
                    cfg.net_guestfwds.push(parse_net_guestfwd(&v)?);
                }
                "--audio-rate" => {
                    let v = next_val("--audio-rate", &mut iter)?;
                    cfg.audio_rate = v.parse::<u32>().map_err(|_| format!("invalid --audio-rate '{v}'"))?;
                }
                "--audio-channels" => {
                    let v = next_val("--audio-channels", &mut iter)?;
                    cfg.audio_channels =
                        v.parse::<u16>().map_err(|_| format!("invalid --audio-channels '{v}'"))?;
                }
                "--audio-volume" => {
                    let v = next_val("--audio-volume", &mut iter)?;
                    cfg.audio_volume =
                        v.parse::<u8>().map_err(|_| format!("invalid --audio-volume '{v}'"))?;
                }
                "--audio-muted" => {
                    let v = next_val("--audio-muted", &mut iter)?;
                    cfg.audio_muted = parse_bool_flag("--audio-muted", &v)?;
                }
                "--audio-capture" => {
                    let v = next_val("--audio-capture", &mut iter)?;
                    cfg.audio_capture = parse_bool_flag("--audio-capture", &v)?;
                }
                "--balloon" => {
                    let v = next_val("--balloon", &mut iter)?;
                    cfg.balloon = parse_bool_flag("--balloon", &v)?;
                }
                other => return Err(format!("unknown argument '{other}' (try --help)")),
            }
        }

        // Apply `--guest` defaults for any unset option regardless of flag order.
        cfg.guest = guest_opt.unwrap_or(GuestOs::Linux);
        cfg.acpi = acpi_opt.unwrap_or(matches!(cfg.guest, GuestOs::Windows));
        cfg.smbios = smbios_opt.unwrap_or(true);
        cfg.disk_controller = disk_controller_opt.unwrap_or(match cfg.guest {
            GuestOs::Linux => DiskController::Virtio,
            GuestOs::Windows => DiskController::Nvme,
        });
        cfg.pvg_slot = pvg_slot_opt.unwrap_or(match cfg.guest {
            GuestOs::Linux => DEFAULT_LINUX_PVG_SLOT,
            GuestOs::Windows => DEFAULT_WINDOWS_PVG_SLOT,
        });
        cfg.tpm_builtin = tpm_builtin_opt.unwrap_or(false);

        if !mtu_explicit {
            cfg.mtu = if cfg.kosm_net_active() { DEFAULT_KOSM_NET_MTU } else { DEFAULT_VIRTIO_NET_MTU };
        }
        if !pvg_hostmem_explicit {
            cfg.pvg_hostmem_mb = if cfg.pvg_socket.is_some() && cfg.pvg_kosm_only {
                DEFAULT_PVG_HOSTMEM_MB
            } else {
                0
            };
        }

        cfg.validate()?;
        Ok(CliParseOutcome::Run(Box::new(cfg)))
    }

    /// Parsed Kosm-Bus service bitmask (`0` when `--kosm-bus` is unset).
    pub fn kosm_bus_service_mask(&self) -> u32 {
        self.kosm_bus
            .as_deref()
            .and_then(|spec| crate::pci::parse_kosm_bus_services(spec).ok())
            .unwrap_or(0)
    }

    /// Whether `net` is enabled in `--kosm-bus` (omitting `virtio-net-pci` at `00:01.0`).
    pub fn kosm_net_active(&self) -> bool {
        (self.kosm_bus_service_mask() & KOSM_BUS_HOST_SVC_NET) != 0
    }

    /// Whether a TPM 2.0 CRB device (`swtpm` socket or built-in emulator) is enabled.
    pub fn tpm_enabled(&self) -> bool {
        self.tpm_socket.is_some() || self.tpm_builtin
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
        if !(1..=31).contains(&self.pvg_slot) {
            return Err(format!(
                "--pvg-slot {} (0x{:02x}) must be in 1..=31",
                self.pvg_slot, self.pvg_slot
            ));
        }
        if let Some(ref sock) = self.tpm_socket
            && sock.as_os_str().is_empty()
        {
            return Err("--tpm-socket path must not be empty".to_string());
        }
        if self.tpm_socket.is_some() && self.tpm_builtin {
            return Err("--tpm-socket and --tpm-builtin 1 are mutually exclusive".to_string());
        }
        if self.no_net && self.kosm_net_active() {
            return Err("--no-net 1 conflicts with --kosm-bus containing 'net'".to_string());
        }
        let _ = PciSlotPlan::from_config(self)?;
        if self.disk_queues == 0 || self.disk_queues > 8 {
            return Err(format!("--disk-queues {} must be in 1..=8", self.disk_queues));
        }
        if self.mtu < 576 {
            return Err(format!("--mtu {} must be at least 576", self.mtu));
        }
        if self.pvg_hostmem_mb != 0 {
            if !self.pvg_hostmem_mb.is_power_of_two()
                || !(MIN_PVG_HOSTMEM_MB..=MAX_PVG_HOSTMEM_MB).contains(&self.pvg_hostmem_mb)
            {
                return Err(format!(
                    "--pvg-hostmem-mb {} must be 0 or a power of 2 in {MIN_PVG_HOSTMEM_MB}..={MAX_PVG_HOSTMEM_MB}",
                    self.pvg_hostmem_mb
                ));
            }
            if self.pvg_socket.is_some() && !self.pvg_kosm_only {
                return Err("--pvg-hostmem-mb requires --pvg-kosm-only 1".to_string());
            }
        }
        if let Some(ref spec) = self.kosm_bus {
            if self.run_dir.as_os_str().is_empty() {
                return Err("--kosm-bus requires --run-dir <path>".to_string());
            }
            let mask = crate::pci::parse_kosm_bus_services(spec)?;
            if (mask & KOSM_BUS_HOST_SVC_FS) != 0 && self.fs_path.is_none() {
                return Err("--kosm-bus includes 'fs' which requires --fs-path <path>".to_string());
            }
        }
        if self.net_queues == 0 || self.net_queues > 4 {
            return Err(format!("--net-queues {} must be in 1..=4", self.net_queues));
        }
        if self.audio_rate == 0 {
            return Err("--audio-rate must be greater than 0".to_string());
        }
        if self.audio_channels == 0 || self.audio_channels > 2 {
            return Err(format!("--audio-channels {} must be 1 or 2", self.audio_channels));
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

fn parse_pci_slot(flag: &str, v: &str) -> Result<u8, String> {
    let s = v.trim();
    let parsed = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16)
    } else {
        s.parse::<u8>()
    }
    .map_err(|_| format!("invalid {flag} '{v}' (expected PCI slot 1..=31 or 0x01..=0x1f)"))?;
    if !(1..=31).contains(&parsed) {
        return Err(format!("{flag} {parsed} (0x{parsed:02x}) must be in 1..=31"));
    }
    Ok(parsed)
}

fn parse_hostfwd(spec: &str) -> Result<NetHostFwd, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    match parts.as_slice() {
        [proto, host_s, guest_s] if *proto == "tcp" || *proto == "udp" => {
            let host_port = host_s
                .parse::<u16>()
                .map_err(|_| format!("invalid --hostfwd host port '{host_s}' in '{spec}'"))?;
            let guest_port = guest_s
                .parse::<u16>()
                .map_err(|_| format!("invalid --hostfwd guest port '{guest_s}' in '{spec}'"))?;
            Ok(NetHostFwd { host_port, guest_port, udp: *proto == "udp" })
        }
        _ => Err(format!(
            "invalid --hostfwd '{spec}' (expected tcp:<host_port>:<guest_port> or udp:<host_port>:<guest_port>)"
        )),
    }
}

fn parse_net_guestfwd(spec: &str) -> Result<NetGuestFwd, String> {
    let mut parts = spec.splitn(3, ':');
    let Some(ip_s) = parts.next() else {
        return Err(format!("invalid --net-guestfwd '{spec}' (expected <ipv4>:<port>:<unix_path>)"));
    };
    let Some(port_s) = parts.next() else {
        return Err(format!("invalid --net-guestfwd '{spec}' (expected <ipv4>:<port>:<unix_path>)"));
    };
    let Some(path_s) = parts.next() else {
        return Err(format!("invalid --net-guestfwd '{spec}' (expected <ipv4>:<port>:<unix_path>)"));
    };
    let ip: Ipv4Addr = ip_s
        .parse()
        .map_err(|_| format!("invalid --net-guestfwd IPv4 '{ip_s}' in '{spec}'"))?;
    let guest_port: u16 = port_s
        .parse()
        .map_err(|_| format!("invalid --net-guestfwd port '{port_s}' in '{spec}'"))?;
    if guest_port == 0 {
        return Err(format!("invalid --net-guestfwd port 0 in '{spec}'"));
    }
    if path_s.is_empty() {
        return Err(format!("invalid --net-guestfwd empty unix path in '{spec}'"));
    }
    Ok(NetGuestFwd {
        guest_ipv4: ip.to_bits(),
        guest_port,
        unix_path: PathBuf::from(path_s),
    })
}

/// Non-overlapping PCI bus 0 device-slot plan guaranteed never to collide with `pvg_slot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PciSlotPlan {
    pub net_bdf: Option<PciBdf>,
    pub primary_disk_bdf: Option<PciBdf>,
    pub ram_swap_bdf: Option<PciBdf>,
    pub rng_bdf: PciBdf,
    pub balloon_bdf: Option<PciBdf>,
    pub extra_disk_bdfs: Vec<PciBdf>,
    pub pvg_slot: u8,
}

impl PciSlotPlan {
    /// Compute deterministic non-overlapping bus 0 slots for `cfg`, reserving slot `0` for the
    /// host bridge and `cfg.pvg_slot` exclusively for Profil B (`pvg-fwd` + `kosm-bus`).
    pub(crate) fn from_config(cfg: &MachineConfig) -> Result<Self, String> {
        if !(1..=31).contains(&cfg.pvg_slot) {
            return Err(format!(
                "--pvg-slot {} (0x{:02x}) must be in 1..=31",
                cfg.pvg_slot, cfg.pvg_slot
            ));
        }

        let mut used_mask: u32 = (1u32 << 0) | (1u32 << cfg.pvg_slot);

        let alloc_from = |mask: &mut u32, start: u8, err_msg: &str| -> Result<PciBdf, String> {
            for slot in start..32 {
                if (*mask & (1u32 << slot)) == 0 {
                    *mask |= 1u32 << slot;
                    return Ok(PciBdf::new(0, slot, 0));
                }
            }
            Err(err_msg.to_string())
        };

        let alloc_preferred = |mask: &mut u32, preferred: u8| -> Result<PciBdf, String> {
            if (1..32).contains(&preferred) && (*mask & (1u32 << preferred)) == 0 {
                *mask |= 1u32 << preferred;
                return Ok(PciBdf::new(0, preferred, 0));
            }
            alloc_from(mask, 6, "no free PCI bus 0 slots")
                .or_else(|_| alloc_from(mask, 1, "no free PCI bus 0 slots"))
        };

        let net_bdf = if !cfg.no_net && !cfg.kosm_net_active() {
            Some(alloc_preferred(&mut used_mask, 1)?)
        } else {
            None
        };
        let primary_disk_bdf =
            if !cfg.disks.is_empty() { Some(alloc_preferred(&mut used_mask, 2)?) } else { None };
        let ram_swap_bdf =
            if cfg.ram_swap_mb > 0 { Some(alloc_preferred(&mut used_mask, 3)?) } else { None };
        let rng_bdf = alloc_preferred(&mut used_mask, 4)?;
        let balloon_bdf = if cfg.balloon { Some(alloc_preferred(&mut used_mask, 5)?) } else { None };

        let extra_count = cfg.disks.len().saturating_sub(1);
        let mut extra_disk_bdfs = Vec::with_capacity(extra_count);
        for _ in 0..extra_count {
            extra_disk_bdfs.push(alloc_from(
                &mut used_mask,
                6,
                "too many --disk devices for PCI bus 0",
            )?);
        }

        Ok(Self {
            net_bdf,
            primary_disk_bdf,
            ram_swap_bdf,
            rng_bdf,
            balloon_bdf,
            extra_disk_bdfs,
            pvg_slot: cfg.pvg_slot,
        })
    }
}

/// Assigns PCIe BDF for extra `--disk` index `extra_idx` (0-based, after primary `00:02.0`),
/// starting at `00:06.0` and skipping `pvg_slot` reserved for `pvg-fwd` + `kosm-bus`.
#[cfg(test)]
pub(crate) fn extra_disk_bdf(extra_idx: usize, pvg_slot: u8) -> Result<PciBdf, String> {
    let mut dev = 6usize + extra_idx;
    if pvg_slot >= 6 && dev >= usize::from(pvg_slot) {
        dev += 1;
    }
    if dev >= 32 {
        return Err("too many --disk devices for PCI bus 0".to_string());
    }
    Ok(PciBdf::new(0, dev as u8, 0))
}

/// Usage help text printed by `--help`.
pub const CLI_USAGE: &str = "\
Usage: guesthouse-vmm [OPTIONS]

Options:
  --guest <linux|windows>         Guest OS profile controlling ACPI/NVMe/pvg-slot defaults (default: linux)
  --acpi <0|1>                    Expose ARM64 ACPI 6.4+ tables + ACPI GED (default: 0 Linux, 1 Windows)
  --smbios <0|1>                  Expose SMBIOS 3.0 tables via fw_cfg (default: 1)
  --smbios-oem <str>              Append SMBIOS Type 11 OEM string, e.g. ds=nocloud (repeatable)
  --run-dir <path>                Runtime directory (default for vmm.sock, vmm.pid, console.log)
  --cpus <N>                      Number of vCPUs (1..=64, default: 4)
  --memory-mb <MiB>               Guest RAM size in MiB (default: 2048)
  --code <path>                   Read-only UEFI code flash image (edk2-aarch64-code.fd)
  --vars <path>                   Persistent UEFI NVRAM flash image (vars.fd)
  --disk <path>                   Raw disk image (repeatable; first is primary boot disk)
  --disk-controller <virtio|nvme> Primary boot disk controller (default: virtio Linux, nvme Windows)
  --disk-serial <str>             Primary disk serial (default: win0)
  --disk-queues <N>               Primary disk I/O queue count (1..=8, default: 4)
  --disk-flush <mode>             Flush mode: barrier | full | none (default: barrier)
  --disk-nocache <0|1>            Use Darwin F_NOCACHE on disk files (default: 0)
  --ram-swap-mb <MiB>             Built-in ram-swap (pv-hswap) size in MiB (default: 0)
  --no-net <0|1>                  Disable networking (omit 00:01.0 virtio-net-pci; default: 0)
  --mac <xx:xx:xx:xx:xx:xx>       Guest MAC address
  --hostfwd <tcp|udp:host:guest>  Forward 127.0.0.1:host -> 10.0.2.15:guest (repeatable)
  --mtu <bytes>                   NIC MTU (default: 32768 with Kosm-Net, else 1500)
  --fw-cfg <name=value>           Register fw_cfg file entry (repeatable)
  --tso <0|1>                     Enable Apple Silicon ACTLR_EL1.EnTSO (default: 1)
  --balloon <0|1>                 Attach virtio-balloon-pci at 00:05.0 (default: 1)
  --tpm-socket <path>             Attach TPM 2.0 CRB backed by external swtpm Unix control socket
  --tpm-builtin <0|1>             Attach TPM 2.0 CRB backed by built-in in-process emulator (default: 0)
  --pvg-slot <slot>               Profil B PCI slot 1..=31 or hex (default: 0x10 Linux, 0x06 Windows)
  --pvg-socket <path>             Attach pvg-fwd at 00:<pvg-slot>.0 connected to host.sock
  --pvg-rom <path>                PCI Option ROM (kosmfb.rom) for pvg-fwd
  --pvg-hostmem-mb <MiB>          pvg-fwd BAR 2 hostmem in MiB (default: 512, 0 disables)
  --pvg-kosm-only <0|1>           Expose Kosmodrom-only 1af4:10f1 identity (default: 1)
  --kosm-bus <services>           Attach kosm-bus-pci at 00:<pvg-slot>.1 (input+stream+fs+net+audio)
  --fs-path <path>                Shared folder root path for Kosm-FS
  --fs-bin <path>                 Optional path to guesthouse-fsd helper binary
  --fs-tag <str>                  Kosm-FS mount tag (default: guesthouse-fs)
  --fs-writable <0|1>             Allow writes in Kosm-FS (default: 0)
  --fs-project <0|1>              Project-files optimization in Kosm-FS (default: 0)
  --fs-noflush <0|1>              Disable fsync in Kosm-FS (default: 0)
  --fs-quarantine <0|1>           Quarantine guest-created files in Kosm-FS (default: 0)
  --fs-cache-ms <ms>              Kosm-FS metadata cache timeout in ms (default: 5000)
  --net-queues <N>                Kosm-Net queue pairs (1..=4, default: 2)
  --net-host-loopback <0|1>       Allow guest access to host loopback (default: 0)
  --net-guestfwd <ip:port:sock>   Forward guest TCP IP:port to host Unix socket (repeatable)
  --audio-rate <hz>               Kosm-Audio sample rate in Hz (default: 48000)
  --audio-channels <N>            Kosm-Audio channel count (1 or 2, default: 2)
  --audio-volume <0..255>         Kosm-Audio initial volume (default: 204)
  --audio-muted <0|1>             Kosm-Audio initial mute state (default: 0)
  --audio-capture <0|1>           Enable Kosm-Audio capture ring (default: 0)
  --console-log <path>            PL011 serial console log file path
  --vmm-sock <path>               Control Unix socket path (default: <run-dir>/vmm.sock)
  --pid-file <path>               PID file path (default: <run-dir>/vmm.pid)
  -V, --version                   Print version
  -h, --help                      Show this help";

// ---------------------------------------------------------------------------
// Live Apple Silicon Hypervisor.framework Machine Assembly & Execution
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod runtime {
    use std::fs;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use guesthouse_hvf_sys::{Vm, VmConfig};
    use kosm_bus_host::{
        AudioConfig, FsConfig, KOSM_BUS_HOST_SVC_AUDIO, KOSM_BUS_HOST_SVC_FS,
        KOSM_BUS_HOST_SVC_NET, NetConfig,
    };

    use crate::acpi::{self, AcpiConfig};
    use crate::control::ControlServer;
    use crate::devices::{
        AcpiGed, BuiltinTpm2Backend, FwCfg, Ged, Pl011, Pl031, SwtpmBackend, TpmBackend, TpmCrb,
    };
    use crate::dtb::{DtbConfig, build_guest_dtb};
    use crate::firmware::{PFlashNvram, PFlashRom};
    use crate::gic::GicController;
    use crate::layout::{
        ACPI_GED_BASE, ACPI_GED_SIZE, DTB_GPA, FW_CFG_BASE, FW_CFG_SIZE, GED_BASE, GED_SIZE,
        INTID_PCIE_INTA, IPA_BITS, PCIE_ECAM_BASE, PCIE_ECAM_SIZE, PCIE_MMIO32_BASE,
        PCIE_MMIO32_SIZE, PCIE_MMIO64_BASE, PCIE_MMIO64_SIZE, PFLASH0_BASE, PFLASH0_SIZE,
        PFLASH1_BASE, PFLASH1_SIZE, PL011_BASE, PL011_SIZE, PL031_BASE, PL031_SIZE, RAM_BASE,
        TPM_CRB_BASE, TPM_CRB_SIZE,
    };
    use crate::machine::{DiskController, MachineConfig, PciSlotPlan};
    use crate::mem::{GuestMemory, HvfStage2Mapper};
    use crate::mmio::MmioRouter;
    use crate::pci::{
        KosmBusPci, KosmBusPciConfig, NvmePci, NvmePciConfig, PciBdf, PciBus, PciDummyFunc0,
        PciHostBridge, PvgFwdConfig, PvgFwdPci, parse_kosm_bus_services,
    };
    use crate::psci::ExitReason;
    use crate::smbios::{self, SmbiosConfig};
    use crate::traits::{AccelStats, BlockStats, IrqSink, Stage2Mapper, VmControlTarget, VmStatus};
    use crate::vcpu::{GuestPhysMap, VcpuManager, VcpuRunConfig, VmSyncState, host_counter_ticks};
    use crate::virtio::{
        FileBlockBackend, HostFwd, RamSwapBackend, VirtioBalloonDevice, VirtioBlkDevice,
        VirtioNetConfig, VirtioNetDevice, VirtioPciDevice, VirtioRngDevice,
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
        pvg_fwd: Option<Arc<PvgFwdPci>>,
        kosm_bus: Option<Arc<KosmBusPci>>,
        mixer: Mutex<(u8, bool)>,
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

        fn send_key(&self, _qcode: &str) -> Result<(), String> {
            Ok(())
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
            BlockStats { hd_wr_bytes: wr, hd_rd_bytes: rd, cd_rd_bytes: 0 }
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
            let _ = unsafe { libc::getentropy(kaslr_bytes.as_mut_ptr().cast(), kaslr_bytes.len()) };
            let dtb = build_guest_dtb(&DtbConfig {
                num_vcpus: cfg.cpus,
                ram_size: ram_size as u64,
                bootargs: None,
                kaslr_seed: Some(u64::from_le_bytes(kaslr_bytes)),
            })?;
            mem.write_bytes(DTB_GPA, &dtb)
                .ok_or_else(|| "failed to write DTB into guest RAM".to_string())?;

            // 6. Instantiate platform devices: PL011, PL031, fw_cfg (+ ACPI/SMBIOS),
            //    GED/PL061, optional ACPI GED (`ACPI0013`), and optional TPM 2.0 CRB (`MSFT0101`).
            let console_path = cfg.resolved_console_log();
            let pl011 = Arc::new(
                Pl011::new(Arc::clone(&gic), console_path.as_deref())
                    .map_err(|e| format!("open console log: {e}"))?,
            );
            let pl031 = Arc::new(Pl031::new(Arc::clone(&gic)));
            let fw_cfg = Arc::new(FwCfg::new(cfg.cpus, Arc::clone(&mem)));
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
            let acpi_ged =
                if cfg.acpi { Some(Arc::new(AcpiGed::new(Arc::clone(&gic)))) } else { None };
            let tpm_crb = if let Some(ref sock) = cfg.tpm_socket {
                let backend: Arc<dyn TpmBackend> = Arc::new(
                    SwtpmBackend::connect(sock)
                        .map_err(|e| format!("connect --tpm-socket {}: {e}", sock.display()))?,
                );
                Some(Arc::new(TpmCrb::new(backend)))
            } else if cfg.tpm_builtin {
                let backend: Arc<dyn TpmBackend> = Arc::new(BuiltinTpm2Backend::new());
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
                let tcp_hostfwds: Vec<HostFwd> = cfg
                    .hostfwds
                    .iter()
                    .filter(|f| !f.udp)
                    .map(|f| HostFwd { host_port: f.host_port, guest_port: f.guest_port })
                    .collect();
                let net_dev = Arc::new(VirtioNetDevice::new(VirtioNetConfig {
                    mac: cfg.mac,
                    mtu: cfg.mtu,
                    host_loopback: cfg.net_host_loopback,
                    hostfwds: tcp_hostfwds,
                }));
                pci_bus.add_device(Arc::new(VirtioPciDevice::new(
                    net_bdf,
                    net_dev,
                    Arc::clone(&mem),
                    Arc::clone(&gic),
                )))?;
            }

            // Primary boot disk at 00:02.0 (NVMe 1.4 or virtio-blk-pci) + secondary disks
            // on unused slots (always skipping `cfg.pvg_slot`), matching `cfg.disk_controller`.
            let mut nvme_primary: Option<Arc<NvmePci>> = None;
            let mut nvme_extras: Vec<Arc<NvmePci>> = Vec::new();
            let mut blk_devices: Vec<Arc<VirtioBlkDevice>> = Vec::new();
            for (idx, disk_path) in cfg.disks.iter().enumerate() {
                if idx == 0 {
                    let bdf = slot_plan.primary_disk_bdf.expect("primary_disk_bdf present");
                    let backend = Arc::new(
                        FileBlockBackend::open(
                            disk_path,
                            cfg.disk_serial.clone(),
                            cfg.disk_flush,
                            cfg.disk_nocache,
                            false,
                        )
                        .map_err(|e| format!("open --disk {}: {e}", disk_path.display()))?,
                    );
                    match cfg.disk_controller {
                        DiskController::Nvme => {
                            let intx_intid = INTID_PCIE_INTA + (u32::from(bdf.dev) % 4);
                            let nvme = Arc::new(NvmePci::new(
                                NvmePciConfig {
                                    bdf,
                                    serial: cfg.disk_serial.clone(),
                                    max_io_queues: cfg.disk_queues,
                                    intx_intid,
                                },
                                backend,
                                Arc::clone(&mem),
                                Arc::clone(&gic),
                            ));
                            pci_bus.add_device(nvme.clone())?;
                            nvme_primary = Some(nvme);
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
                } else {
                    let bdf = slot_plan.extra_disk_bdfs[idx - 1];
                    let serial = format!("extra{idx}");
                    let backend = Arc::new(
                        FileBlockBackend::open(disk_path, serial.clone(), cfg.disk_flush, cfg.disk_nocache, false)
                            .map_err(|e| format!("open --disk {}: {e}", disk_path.display()))?,
                    );
                    match cfg.disk_controller {
                        DiskController::Nvme => {
                            let intx_intid = INTID_PCIE_INTA + (u32::from(bdf.dev) % 4);
                            let nvme = Arc::new(NvmePci::new(
                                NvmePciConfig {
                                    bdf,
                                    serial,
                                    max_io_queues: cfg.disk_queues,
                                    intx_intid,
                                },
                                backend,
                                Arc::clone(&mem),
                                Arc::clone(&gic),
                            ));
                            pci_bus.add_device(nvme.clone())?;
                            nvme_extras.push(nvme);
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
                    let share_path = cfg.fs_path.clone().ok_or_else(|| {
                        "--kosm-bus includes 'fs' which requires --fs-path <path>".to_string()
                    })?;
                    Some(FsConfig {
                        share_path,
                        fsd_bin: cfg.fs_bin.clone(),
                        tag: cfg.fs_tag.clone(),
                        cache_ms: cfg.fs_cache_ms,
                        writable: cfg.fs_writable,
                        project: cfg.fs_project,
                        noflush: cfg.fs_noflush,
                        quarantine: cfg.fs_quarantine,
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
                    KosmBusPci::create_with_config(
                        KosmBusPciConfig {
                            bdf: PciBdf::new(0, slot_plan.pvg_slot, 1),
                            run_dir: cfg.run_dir.clone(),
                            service_mask: kosm_svc_mask,
                            fs: fs_cfg,
                            net: net_cfg,
                            audio: audio_cfg,
                            clock_offset: Some(Arc::new(move || sync_kb.vtimer_offset())),
                        },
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

            // 11. Spawn vCPU threads sharing `sync` (vCPU 0 boots at PC=0, X0=RAM_BASE).
            let phys = Arc::new(GuestPhysMap::new(Arc::clone(&mem), Some(Arc::clone(&pflash0))));
            let vcpus = Arc::new(VcpuManager::spawn_with_sync(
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
            )?);

            // 12. Start quiescent `<run_dir>/vmm.sock` control server.
            let control_target: Arc<dyn VmControlTarget> = Arc::new(MachineControlTarget {
                vcpus: Arc::clone(&vcpus),
                ged,
                acpi_ged: acpi_ged.clone(),
                pflash1: Arc::clone(&pflash1),
                nvme_primary: nvme_primary.clone(),
                nvme_extras: nvme_extras.clone(),
                blk_devices: blk_devices.clone(),
                pvg_fwd: pvg_fwd.clone(),
                kosm_bus: kosm_bus.clone(),
                mixer: Mutex::new((cfg.audio_volume, cfg.audio_muted)),
            });
            let mut control = match cfg.resolved_vmm_sock() {
                Some(sock) => Some(
                    ControlServer::start(sock, control_target)
                        .map_err(|e| format!("start ControlServer: {e}"))?,
                ),
                None => None,
            };

            // 13. Install async-signal-safe SIGTERM/SIGINT handler via self-pipe (0 idle wakeups/s).
            let sig_guard = SignalWatcher::install(Arc::clone(&vcpus));

            // 14. Block until guest powers off, resets, or host requests quit/signal.
            let exit_reason = vcpus.wait();

            // 15. Clean deterministic teardown order.
            drop(sig_guard);
            if let Some(ref mut srv) = control {
                srv.shutdown();
            }
            drop(control);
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
            vec![
                NetHostFwd { host_port: 2252, guest_port: 22, udp: false },
                NetHostFwd { host_port: 8080, guest_port: 80, udp: false },
            ]
        );
        assert_eq!(cfg.mtu, 32768);
        assert_eq!(cfg.fw_cfg.len(), 2);
        assert!(cfg.tso);
        assert!(cfg.balloon);
        assert_eq!(cfg.kosm_bus.as_deref(), Some("input+stream"));
        assert_eq!(cfg.resolved_vmm_sock(), Some(PathBuf::from("/tmp/test-run/vmm.sock")));
        assert_eq!(cfg.resolved_pid_file(), Some(PathBuf::from("/tmp/test-run/vmm.pid")));
        assert_eq!(cfg.resolved_console_log(), Some(PathBuf::from("/tmp/test-run/console.log")));
    }

    #[test]
    fn cli_parser_handles_full_wave4_profil_b_flags() {
        let outcome = MachineConfig::parse_args([
            "--run-dir",
            "/s/Run/fed",
            "--cpus",
            "6",
            "--memory-mb",
            "8192",
            "--code",
            "/fw/edk2-aarch64-code.fd",
            "--vars",
            "/vm/vars.fd",
            "--disk",
            "/vm/disk.img",
            "--disk",
            "/vm/data1.img",
            "--disk-serial",
            "win0",
            "--disk-queues",
            "4",
            "--disk-flush",
            "full",
            "--disk-nocache",
            "0",
            "--ram-swap-mb",
            "2048",
            "--mac",
            "52:54:00:ab:cd:ef",
            "--hostfwd",
            "tcp:2222:22",
            "--hostfwd",
            "udp:5353:5353",
            "--fw-cfg",
            "opt/com.ruxn.guesthouse/scale=2",
            "--tso",
            "1",
            "--balloon",
            "1",
            "--pvg-socket",
            "/s/Run/fed/host.sock",
            "--pvg-rom",
            "/fw/kosmfb.rom",
            "--pvg-hostmem-mb",
            "1024",
            "--pvg-kosm-only",
            "1",
            "--kosm-bus",
            "input+stream+fs+net+audio",
            "--fs-path",
            "/Users/alex/Work",
            "--fs-bin",
            "/helpers/guesthouse-fsd",
            "--fs-tag",
            "guesthouse-fs",
            "--fs-writable",
            "1",
            "--fs-project",
            "1",
            "--fs-noflush",
            "0",
            "--fs-quarantine",
            "1",
            "--fs-cache-ms",
            "1000",
            "--net-queues",
            "4",
            "--net-host-loopback",
            "1",
            "--net-guestfwd",
            "10.0.2.4:80:/s/Run/fed/share.sock",
            "--audio-rate",
            "48000",
            "--audio-channels",
            "2",
            "--audio-volume",
            "204",
            "--audio-muted",
            "0",
            "--audio-capture",
            "1",
        ])
        .unwrap();

        let CliParseOutcome::Run(cfg) = outcome else {
            panic!("expected Run outcome");
        };
        assert_eq!(cfg.disks.len(), 2);
        assert_eq!(cfg.pvg_socket, Some(PathBuf::from("/s/Run/fed/host.sock")));
        assert_eq!(cfg.pvg_rom, Some(PathBuf::from("/fw/kosmfb.rom")));
        assert_eq!(cfg.pvg_hostmem_mb, 1024);
        assert!(cfg.pvg_kosm_only);
        assert_eq!(cfg.kosm_bus.as_deref(), Some("input+stream+fs+net+audio"));
        assert!(cfg.kosm_net_active());
        assert_eq!(cfg.mtu, 32_768);
        assert_eq!(
            cfg.hostfwds,
            vec![
                NetHostFwd { host_port: 2222, guest_port: 22, udp: false },
                NetHostFwd { host_port: 5353, guest_port: 5353, udp: true },
            ]
        );
        assert_eq!(cfg.fs_path, Some(PathBuf::from("/Users/alex/Work")));
        assert_eq!(cfg.fs_bin, Some(PathBuf::from("/helpers/guesthouse-fsd")));
        assert_eq!(cfg.fs_tag, "guesthouse-fs");
        assert!(cfg.fs_writable);
        assert!(cfg.fs_project);
        assert!(!cfg.fs_noflush);
        assert!(cfg.fs_quarantine);
        assert_eq!(cfg.fs_cache_ms, 1000);
        assert_eq!(cfg.net_queues, 4);
        assert!(cfg.net_host_loopback);
        assert_eq!(
            cfg.net_guestfwds,
            vec![NetGuestFwd {
                guest_ipv4: Ipv4Addr::new(10, 0, 2, 4).to_bits(),
                guest_port: 80,
                unix_path: PathBuf::from("/s/Run/fed/share.sock"),
            }]
        );
        assert_eq!(cfg.audio_rate, 48_000);
        assert_eq!(cfg.audio_channels, 2);
        assert_eq!(cfg.audio_volume, 204);
        assert!(!cfg.audio_muted);
        assert!(cfg.audio_capture);
        assert!(cfg.balloon);
    }

    #[test]
    fn cli_parser_default_mtu_and_pvg_hostmem_follow_active_services() {
        // Without Kosm-Net: default MTU is 1500, default pvg_hostmem_mb is 0.
        let CliParseOutcome::Run(virtio_net_cfg) = MachineConfig::parse_args([
            "--run-dir",
            "/tmp/r",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/fw/vars.fd",
            "--kosm-bus",
            "input+stream",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert!(!virtio_net_cfg.kosm_net_active());
        assert_eq!(virtio_net_cfg.mtu, 1500);
        assert_eq!(virtio_net_cfg.pvg_hostmem_mb, 0);
        assert!(virtio_net_cfg.balloon);

        // With Kosm-Net + --pvg-socket (no explicit --mtu or --pvg-hostmem-mb):
        // default MTU is 32768 and default pvg_hostmem_mb is 512.
        let CliParseOutcome::Run(kosm_net_cfg) = MachineConfig::parse_args([
            "--run-dir",
            "/tmp/r",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/fw/vars.fd",
            "--pvg-socket",
            "/tmp/r/host.sock",
            "--kosm-bus",
            "input+stream+net",
            "--balloon",
            "0",
            "--net-queues",
            "9",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert!(kosm_net_cfg.kosm_net_active());
        assert_eq!(kosm_net_cfg.mtu, 32_768);
        assert_eq!(kosm_net_cfg.pvg_hostmem_mb, 512);
        assert!(!kosm_net_cfg.balloon);
        assert_eq!(kosm_net_cfg.net_queues, 4); // clamped 1..=4

        // Explicit --mtu and --pvg-hostmem-mb 0 override defaults.
        let CliParseOutcome::Run(override_cfg) = MachineConfig::parse_args([
            "--run-dir",
            "/tmp/r",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/fw/vars.fd",
            "--pvg-socket",
            "/tmp/r/host.sock",
            "--pvg-hostmem-mb",
            "0",
            "--kosm-bus",
            "net",
            "--mtu",
            "9000",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(override_cfg.mtu, 9000);
        assert_eq!(override_cfg.pvg_hostmem_mb, 0);
    }

    #[test]
    fn extra_disk_bdf_starts_at_slot_6_and_skips_pvg_slot() {
        // Linux default Profil B slot 0x10.
        assert_eq!(extra_disk_bdf(0, 0x10).unwrap(), PciBdf::new(0, 6, 0));
        assert_eq!(extra_disk_bdf(9, 0x10).unwrap(), PciBdf::new(0, 0x0f, 0));
        assert_eq!(extra_disk_bdf(10, 0x10).unwrap(), PciBdf::new(0, 0x11, 0));
        assert_eq!(extra_disk_bdf(24, 0x10).unwrap(), PciBdf::new(0, 0x1f, 0));
        assert!(extra_disk_bdf(25, 0x10).is_err());

        // Windows default Profil B slot 0x06 -> first extra disk shifts to 00:07.0.
        assert_eq!(extra_disk_bdf(0, 0x06).unwrap(), PciBdf::new(0, 7, 0));
        assert_eq!(extra_disk_bdf(24, 0x06).unwrap(), PciBdf::new(0, 0x1f, 0));
        assert!(extra_disk_bdf(25, 0x06).is_err());
    }

    #[test]
    fn cli_parser_wave5_guest_defaults_and_order_independent_overrides() {
        // Default (`--guest` omitted -> Linux): acpi=false, smbios=true, virtio, pvg_slot=0x10.
        let CliParseOutcome::Run(linux_default) = MachineConfig::parse_args([
            "--code",
            "/fw/code.fd",
            "--vars",
            "/vm/vars.fd",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(linux_default.guest, GuestOs::Linux);
        assert!(!linux_default.acpi);
        assert!(linux_default.smbios);
        assert!(linux_default.smbios_oem.is_empty());
        assert_eq!(linux_default.disk_controller, DiskController::Virtio);
        assert_eq!(linux_default.pvg_slot, 0x10);
        assert!(linux_default.tpm_socket.is_none());
        assert!(!linux_default.tpm_builtin);
        assert!(!linux_default.tpm_enabled());

        // `--guest linux` explicit defaults.
        let CliParseOutcome::Run(linux_cfg) = MachineConfig::parse_args([
            "--guest",
            "linux",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/vm/vars.fd",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(linux_cfg.guest, GuestOs::Linux);
        assert!(!linux_cfg.acpi);
        assert!(linux_cfg.smbios);
        assert_eq!(linux_cfg.disk_controller, DiskController::Virtio);
        assert_eq!(linux_cfg.pvg_slot, 0x10);

        // `--guest windows` defaults: acpi=true, smbios=true, nvme, pvg_slot=0x06.
        let CliParseOutcome::Run(win_cfg) = MachineConfig::parse_args([
            "--guest",
            "windows",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/vm/vars.fd",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(win_cfg.guest, GuestOs::Windows);
        assert!(win_cfg.acpi);
        assert!(win_cfg.smbios);
        assert_eq!(win_cfg.disk_controller, DiskController::Nvme);
        assert_eq!(win_cfg.pvg_slot, 0x06);
        assert!(!win_cfg.tpm_enabled());

        // Explicit overrides BEFORE `--guest linux` must NOT be clobbered by `--guest linux`.
        let CliParseOutcome::Run(override_before_linux) = MachineConfig::parse_args([
            "--pvg-slot",
            "0x06",
            "--acpi",
            "1",
            "--disk-controller",
            "nvme",
            "--tpm-builtin",
            "1",
            "--smbios-oem",
            "ds=nocloud",
            "--smbios-oem",
            "extra=1",
            "--guest",
            "linux",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/vm/vars.fd",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(override_before_linux.guest, GuestOs::Linux);
        assert!(override_before_linux.acpi);
        assert!(override_before_linux.smbios);
        assert_eq!(override_before_linux.smbios_oem, vec!["ds=nocloud", "extra=1"]);
        assert_eq!(override_before_linux.disk_controller, DiskController::Nvme);
        assert_eq!(override_before_linux.pvg_slot, 0x06);
        assert!(override_before_linux.tpm_builtin);
        assert!(override_before_linux.tpm_socket.is_none());
        assert!(override_before_linux.tpm_enabled());

        // Explicit overrides BEFORE `--guest windows` (decimal slot, false bools, `--tpm-socket`).
        let CliParseOutcome::Run(override_before_win) = MachineConfig::parse_args([
            "--acpi",
            "false",
            "--smbios",
            "false",
            "--disk-controller",
            "virtio",
            "--pvg-slot",
            "16",
            "--tpm-socket",
            "/tmp/swtpm.sock",
            "--tpm-builtin",
            "false",
            "--guest",
            "windows",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/vm/vars.fd",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(override_before_win.guest, GuestOs::Windows);
        assert!(!override_before_win.acpi);
        assert!(!override_before_win.smbios);
        assert_eq!(override_before_win.disk_controller, DiskController::Virtio);
        assert_eq!(override_before_win.pvg_slot, 16);
        assert_eq!(override_before_win.tpm_socket, Some(PathBuf::from("/tmp/swtpm.sock")));
        assert!(!override_before_win.tpm_builtin);
        assert!(override_before_win.tpm_enabled());

        // Boundary valid `--pvg-slot` values (`1` and `31` / `0x1f`).
        let CliParseOutcome::Run(slot1) = MachineConfig::parse_args([
            "--pvg-slot",
            "1",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/vm/vars.fd",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(slot1.pvg_slot, 1);

        let CliParseOutcome::Run(slot31) = MachineConfig::parse_args([
            "--pvg-slot",
            "0x1f",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/vm/vars.fd",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(slot31.pvg_slot, 31);
    }

    #[test]
    fn cli_parser_wave5_rejects_invalid_pvg_slot_guest_controller_and_tpm_conflict() {
        let base = ["--code", "/fw/code.fd", "--vars", "/vm/vars.fd"];
        for bad_slot in ["0", "0x00", "32", "0x20", "255", "-1", "bogus", "0xZZ"] {
            let mut args = base.to_vec();
            args.extend(["--pvg-slot", bad_slot]);
            assert!(
                MachineConfig::parse_args(args).is_err(),
                "--pvg-slot {bad_slot} must be rejected"
            );
        }

        // Invalid `--guest` and `--disk-controller`.
        assert!(
            MachineConfig::parse_args(["--code", "a", "--vars", "b", "--guest", "freebsd"]).is_err()
        );
        assert!(
            MachineConfig::parse_args(["--code", "a", "--vars", "b", "--disk-controller", "ahci"])
                .is_err()
        );

        // Mutually exclusive `--tpm-socket` + `--tpm-builtin 1`.
        assert!(
            MachineConfig::parse_args([
                "--code",
                "a",
                "--vars",
                "b",
                "--tpm-socket",
                "/tmp/tpm.sock",
                "--tpm-builtin",
                "1",
            ])
            .is_err()
        );
        // Empty `--tpm-socket`.
        assert!(
            MachineConfig::parse_args(["--code", "a", "--vars", "b", "--tpm-socket", ""]).is_err()
        );
    }

    #[test]
    fn cli_parser_accepts_exact_native_launch_windows11_and_linux_command_args() {
        // Exact CLI surface emitted by `mac/host/src/vmm/native.rs::NativeLaunch::command_args`
        // for Windows 11 ARM64 with swtpm, NVMe primary + extra disk, and Profil B at 00:06.0/1.
        let win11_args = [
            "--guest", "windows",
            "--acpi", "1",
            "--smbios", "1",
            "--run-dir", "/s/Run/win11",
            "--cpus", "4",
            "--memory-mb", "8192",
            "--code", "/fw/edk2-aarch64-secure-code.fd",
            "--vars", "/vm/win11/vars.fd",
            "--disk", "/vm/win11/disk.img",
            "--disk", "/vm/win11/games.img",
            "--disk-controller", "nvme",
            "--disk-serial", "win0",
            "--disk-queues", "4",
            "--disk-flush", "barrier",
            "--disk-nocache", "0",
            "--mac", "52:54:00:11:22:33",
            "--hostfwd", "tcp:3389:3389",
            "--mtu", "1500",
            "--tso", "0",
            "--balloon", "0",
            "--console-log", "/s/Run/win11/serial.log",
            "--vmm-sock", "/s/Run/win11/vmm.sock",
            "--pid-file", "/s/Run/win11/vmm.pid",
            "--tpm-socket", "/s/Run/win11/tpm.sock",
            "--pvg-slot", "0x06",
            "--pvg-socket", "/s/Run/win11/host.sock",
            "--pvg-rom", "/fw/kosmfb.rom",
            "--pvg-hostmem-mb", "0",
            "--pvg-kosm-only", "1",
            "--kosm-bus", "input+stream",
        ];
        let CliParseOutcome::Run(win_cfg) = MachineConfig::parse_args(win11_args).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(win_cfg.guest, GuestOs::Windows);
        assert!(win_cfg.acpi);
        assert!(win_cfg.smbios);
        assert_eq!(win_cfg.disk_controller, DiskController::Nvme);
        assert_eq!(win_cfg.pvg_slot, 0x06);
        assert_eq!(win_cfg.pvg_hostmem_mb, 0);
        assert_eq!(win_cfg.tpm_socket, Some(PathBuf::from("/s/Run/win11/tpm.sock")));
        assert!(!win_cfg.tpm_builtin);
        assert!(win_cfg.tpm_enabled());

        // Verify Windows PCI slot plan: primary NVMe at 00:02.0, Profil B at 00:06.0/1,
        // extra disk automatically skips 0x06 and lands at 00:07.0.
        let win_plan = PciSlotPlan::from_config(&win_cfg).unwrap();
        assert_eq!(win_plan.net_bdf, Some(PciBdf::new(0, 1, 0)));
        assert_eq!(win_plan.primary_disk_bdf, Some(PciBdf::new(0, 2, 0)));
        assert_eq!(win_plan.ram_swap_bdf, None);
        assert_eq!(win_plan.rng_bdf, PciBdf::new(0, 4, 0));
        assert_eq!(win_plan.balloon_bdf, None);
        assert_eq!(win_plan.pvg_slot, 0x06);
        assert_eq!(win_plan.extra_disk_bdfs, vec![PciBdf::new(0, 7, 0)]);

        // Exact CLI surface emitted by `native.rs` for Linux NVMe + ACPI override + NoCloud OEM.
        let linux_nvme_args = [
            "--guest", "linux",
            "--acpi", "1",
            "--smbios", "1",
            "--smbios-oem", "ds=nocloud",
            "--run-dir", "/s/Run/fed",
            "--cpus", "6",
            "--memory-mb", "8192",
            "--code", "/fw/edk2-aarch64-code.fd",
            "--vars", "/vm/vars.fd",
            "--disk", "/vm/disk.img",
            "--disk", "/vm/data1.img",
            "--disk-controller", "nvme",
            "--disk-serial", "win0",
            "--disk-queues", "4",
            "--disk-flush", "full",
            "--disk-nocache", "0",
            "--ram-swap-mb", "2048",
            "--mac", "52:54:00:ab:cd:ef",
            "--hostfwd", "tcp:2222:22",
            "--mtu", "32768",
            "--fw-cfg", "opt/com.ruxn.guesthouse/scale=2",
            "--tso", "1",
            "--balloon", "1",
            "--console-log", "/s/Run/fed/serial.log",
            "--vmm-sock", "/s/Run/fed/vmm.sock",
            "--pid-file", "/s/Run/fed/vmm.pid",
            "--pvg-slot", "0x10",
            "--pvg-socket", "/s/Run/fed/host.sock",
            "--pvg-rom", "/fw/kosmfb.rom",
            "--pvg-hostmem-mb", "1024",
            "--pvg-kosm-only", "1",
            "--kosm-bus", "input+stream+net",
            "--net-queues", "2",
            "--net-host-loopback", "0",
        ];
        let CliParseOutcome::Run(lin_cfg) = MachineConfig::parse_args(linux_nvme_args).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(lin_cfg.guest, GuestOs::Linux);
        assert!(lin_cfg.acpi);
        assert!(lin_cfg.smbios);
        assert_eq!(lin_cfg.smbios_oem, vec!["ds=nocloud"]);
        assert_eq!(lin_cfg.disk_controller, DiskController::Nvme);
        assert_eq!(lin_cfg.pvg_slot, 0x10);
        let lin_plan = PciSlotPlan::from_config(&lin_cfg).unwrap();
        assert_eq!(lin_plan.net_bdf, None);
        assert_eq!(lin_plan.primary_disk_bdf, Some(PciBdf::new(0, 2, 0)));
        assert_eq!(lin_plan.ram_swap_bdf, Some(PciBdf::new(0, 3, 0)));
        assert_eq!(lin_plan.rng_bdf, PciBdf::new(0, 4, 0));
        assert_eq!(lin_plan.balloon_bdf, Some(PciBdf::new(0, 5, 0)));
        assert_eq!(lin_plan.extra_disk_bdfs, vec![PciBdf::new(0, 6, 0)]);
        assert_eq!(lin_plan.pvg_slot, 0x10);
    }

    #[test]
    fn pci_slot_plan_never_collides_with_any_pvg_slot_in_1_to_31() {
        use std::collections::HashSet;

        for pvg_slot in 1..=31u8 {
            let cfg = MachineConfig {
                code_path: PathBuf::from("/fw/code.fd"),
                vars_path: PathBuf::from("/vm/vars.fd"),
                disks: vec![
                    PathBuf::from("/vm/d0.img"),
                    PathBuf::from("/vm/d1.img"),
                    PathBuf::from("/vm/d2.img"),
                ],
                ram_swap_mb: 512,
                balloon: true,
                pvg_slot,
                ..MachineConfig::default()
            };
            let plan = PciSlotPlan::from_config(&cfg).unwrap();
            let mut seen = HashSet::new();
            seen.insert(0u8); // host bridge
            assert!(seen.insert(plan.pvg_slot), "pvg_slot {pvg_slot} collided with host bridge");
            for bdf in [
                plan.net_bdf,
                plan.primary_disk_bdf,
                plan.ram_swap_bdf,
                Some(plan.rng_bdf),
                plan.balloon_bdf,
            ]
            .into_iter()
            .flatten()
            .chain(plan.extra_disk_bdfs.iter().copied())
            {
                assert_ne!(bdf.dev, pvg_slot, "device {:?} collided with pvg_slot {pvg_slot}", bdf);
                assert!(
                    seen.insert(bdf.dev),
                    "duplicate PCI slot {:?} for pvg_slot {pvg_slot}",
                    bdf
                );
            }
        }
    }

    #[test]
    fn cli_parser_rejects_missing_required_or_invalid_flags() {
        assert!(MachineConfig::parse_args(["--cpus", "4"]).is_err());
        assert!(MachineConfig::parse_args(["--code", "a", "--vars", "b", "--disk-flush", "bogus"]).is_err());
        assert!(MachineConfig::parse_args(["--code", "a", "--vars", "b", "--hostfwd", "icmp:1:2"]).is_err());
        assert!(MachineConfig::parse_args(["--code", "a", "--vars", "b", "--mac", "ff:ff:ff:ff:ff:ff"]).is_err());
        assert!(
            MachineConfig::parse_args([
                "--run-dir",
                "/tmp/r",
                "--code",
                "a",
                "--vars",
                "b",
                "--kosm-bus",
                "fs",
            ])
            .is_err()
        );
        assert!(
            MachineConfig::parse_args([
                "--code",
                "a",
                "--vars",
                "b",
                "--pvg-hostmem-mb",
                "300",
            ])
            .is_err()
        );
        assert!(
            MachineConfig::parse_args([
                "--code",
                "a",
                "--vars",
                "b",
                "--net-guestfwd",
                "10.0.2.4:0:/tmp/x.sock",
            ])
            .is_err()
        );
        assert!(matches!(MachineConfig::parse_args(["--version"]).unwrap(), CliParseOutcome::Version));
        assert!(matches!(MachineConfig::parse_args(["--help"]).unwrap(), CliParseOutcome::Help));
    }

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
            PVG_FWD_CLOCK, PVG_FWD_DOORBELL, PVG_FWD_HELLO, PVG_FWD_KOSM_ONLY_BIT,
            PVG_FWD_KOSM_PAGE, PVG_FWD_KOSM_READY_BIT, PVG_FWD_KOSM_SETUP, PVG_FWD_MESSAGE_BYTES,
            PVG_FWD_RANGE, PVG_FWD_READY, PVG_FWD_SETUP_KOSM, PvgFwdConfig, PvgFwdMessage,
            PvgFwdPci,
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
                    let reply = PvgFwdMessage {
                        kind: crate::pci::pvg_fwd::PVG_FWD_REPLY,
                        ..Default::default()
                    };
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
        ecam.write(
            PciEcamDevice::encode_offset(PciBdf::new(0, 0x10, 0), 0x04),
            2,
            u64::from(PCI_COMMAND_MEMORY),
        );
        ecam.write(
            PciEcamDevice::encode_offset(PciBdf::new(0, 0x10, 1), 0x04),
            2,
            u64::from(PCI_COMMAND_MEMORY),
        );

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
        assert_eq!(
            irq.take_events(),
            vec![IrqEvent::Msi { address: GICM_DOORBELL_IPA, intid: MSI_INTID_BASE }]
        );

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
            ACPI_GED_BASE, ACPI_GED_SIZE, FW_CFG_BASE, FW_CFG_SIZE, HOST_PAGE_SIZE,
            INTID_ACPI_GED, INTID_PCIE_INTA, PCIE_ECAM_BASE, PCIE_ECAM_SIZE, PCIE_MMIO32_BASE,
            PCIE_MMIO32_SIZE, PCIE_MMIO64_BASE, PCIE_MMIO64_SIZE, RAM_BASE, TPM_CRB_BASE,
            TPM_CRB_SIZE,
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
        let smbios_blobs = smbios::build_smbios3(&SmbiosConfig {
            num_cpus: 4,
            memory_mb: 8192,
            ..SmbiosConfig::default()
        });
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
            NvmePciConfig {
                bdf: nvme_bdf,
                serial: "win0".to_string(),
                max_io_queues: 4,
                intx_intid: nvme_intx,
            },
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
        let nvme_vid_did =
            mmio.read(PCIE_ECAM_BASE + PciEcamDevice::encode_offset(nvme_bdf, 0x00), 4).unwrap();
        assert_eq!(nvme_vid_did, 0x0010_1b36);
        let nvme_class =
            mmio.read(PCIE_ECAM_BASE + PciEcamDevice::encode_offset(nvme_bdf, 0x08), 4).unwrap();
        assert_eq!(nvme_class >> 8, 0x01_08_02);

        // Verify NVMe sync/stats/shutdown and TPM shutdown cleanly succeed.
        assert_eq!(nvme.rd_bytes(), 0);
        assert_eq!(nvme.wr_bytes(), 0);
        nvme.sync().unwrap();
        nvme.shutdown();
        tpm_crb.shutdown();
    }

    #[test]
    fn no_net_flag_omits_virtio_net_slot_and_rejects_kosm_net_conflict() {
        let base = [
            "--guest",
            "windows",
            "--run-dir",
            "/tmp/run",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/fw/vars.fd",
            "--kosm-bus",
            "input+stream",
        ];

        // Default (no --no-net): attaches virtio-net-pci at 00:01.0.
        let CliParseOutcome::Run(cfg_default) = MachineConfig::parse_args(base).unwrap() else {
            panic!("expected Run");
        };
        assert!(!cfg_default.no_net);
        let plan_default = PciSlotPlan::from_config(&cfg_default).unwrap();
        assert_eq!(plan_default.net_bdf, Some(PciBdf::new(0, 1, 0)));

        // --no-net 1: omits 00:01.0 virtio-net-pci completely.
        let mut offline_args = base.to_vec();
        offline_args.extend(["--no-net", "1"]);
        let CliParseOutcome::Run(cfg_offline) = MachineConfig::parse_args(offline_args).unwrap()
        else {
            panic!("expected Run");
        };
        assert!(cfg_offline.no_net);
        let plan_offline = PciSlotPlan::from_config(&cfg_offline).unwrap();
        assert_eq!(plan_offline.net_bdf, None);

        // --no-net 1 combined with --kosm-bus containing 'net' is rejected cleanly.
        let conflict = MachineConfig::parse_args([
            "--run-dir",
            "/tmp/run",
            "--code",
            "/fw/code.fd",
            "--vars",
            "/fw/vars.fd",
            "--kosm-bus",
            "input+net",
            "--no-net",
            "1",
        ]);
        assert!(conflict.is_err());
    }
}
