// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Complete ARM64 Hypervisor.framework virtual machine assembler (`MachineConfig` + `Machine`),
//! wiring firmware, DTB, platform peripherals, PCIe/VirtIO/Kosm-Bus devices, `<run_dir>/vmm.sock`
//! control server, `SIGTERM`/`SIGINT` handling, and clean shutdown teardown.

mod cli;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod control_target;
mod input;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod runtime;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod topology_tests;

use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use kosm_bus_host::{KOSM_BUS_HOST_SVC_FS, KOSM_BUS_HOST_SVC_NET, NetGuestFwd, NetHostFwd};

pub use cli::{CLI_USAGE, CliParseOutcome};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use runtime::Machine;

use crate::pci::PciBdf;
use crate::virtio::blk::BlockFlushMode;
use crate::virtio::net::DEFAULT_GUEST_MAC;

const DEFAULT_VIRTIO_NET_MTU: u16 = 1500;
const MIN_PVG_HOSTMEM_MB: u64 = 256;
const MAX_PVG_HOSTMEM_MB: u64 = 16_384;
const DEFAULT_LINUX_PVG_SLOT: u8 = 0x10;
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
            "virtio" | "virtio-blk" => Ok(Self::Virtio),
            "nvme" => Ok(Self::Nvme),
            other => Err(format!("invalid --disk-controller '{other}' (expected virtio or nvme)")),
        }
    }
}

/// UEFI boot order preference exposed via `fw_cfg` `"bootorder"` (`--boot-order cd,hd|hd,cd`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BootOrder {
    CdHd,
    HdCd,
}

impl BootOrder {
    /// Parse a `--boot-order` value (`"cd,hd"` or `"hd,cd"`).
    pub fn parse(v: &str) -> Result<Self, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "cd,hd" => Ok(Self::CdHd),
            "hd,cd" => Ok(Self::HdCd),
            other => Err(format!("invalid --boot-order '{other}' (expected cd,hd or hd,cd)")),
        }
    }
}

/// Per-disk attachment specification (`--disk <path>` or `--disk-spec <json>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskSpec {
    pub path: PathBuf,
    pub read_only: bool,
    /// Explicit per-disk controller (`None` inherits `MachineConfig::disk_controller`).
    pub controller: Option<DiskController>,
    /// Optional explicit serial (`None` uses `cfg.disk_serial` for primary, `extra{idx}` for extras).
    pub serial: Option<String>,
}

impl DiskSpec {
    /// Construct a read-write disk inheriting `MachineConfig::disk_controller`.
    pub fn from_path(path: PathBuf) -> Self {
        Self { path, read_only: false, controller: None, serial: None }
    }

    /// Resolve the concrete controller for this disk given the VM default `default`.
    #[inline]
    pub fn effective_controller(&self, default: DiskController) -> DiskController {
        self.controller.unwrap_or(default)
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
    pub ipa_bits: Option<u32>,
    pub code_path: PathBuf,
    pub vars_path: PathBuf,
    pub disks: Vec<DiskSpec>,
    pub cdrom: Option<PathBuf>,
    pub answer_disc: Option<PathBuf>,
    pub usb_stick: Option<PathBuf>,
    pub xhci: Option<bool>,
    pub camera_sock: Option<PathBuf>,
    pub usb_helper_sock: Option<PathBuf>,
    pub boot_order: Option<BootOrder>,
    pub kernel: Option<PathBuf>,
    pub initrd: Option<PathBuf>,
    pub append: Option<String>,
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
    pub serial_sock: Option<PathBuf>,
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
    pub fs_supervisor_sock: Option<PathBuf>,
    pub audio_helper_sock: Option<PathBuf>,
    pub net_helper_sock: Option<PathBuf>,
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
    pub require_sandbox: bool,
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
            ipa_bits: None,
            code_path: PathBuf::new(),
            vars_path: PathBuf::new(),
            disks: Vec::new(),
            cdrom: None,
            answer_disc: None,
            usb_stick: None,
            xhci: None,
            camera_sock: None,
            usb_helper_sock: None,
            boot_order: None,
            kernel: None,
            initrd: None,
            append: None,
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
            serial_sock: None,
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
            fs_supervisor_sock: None,
            audio_helper_sock: None,
            net_helper_sock: None,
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
            require_sandbox: false,
        }
    }
}

impl MachineConfig {
    /// Parsed Kosm-Bus service bitmask (`0` when `--kosm-bus` is unset).
    pub fn kosm_bus_service_mask(&self) -> u32 {
        self.kosm_bus.as_deref().and_then(|spec| crate::pci::parse_kosm_bus_services(spec).ok()).unwrap_or(0)
    }

    /// Whether the xHCI 1.1 controller (`qemu-xhci`) should be attached.
    /// Defaults to `true` whenever `--cdrom`, `--answer-disc`, or `--usb-stick` is present (so
    /// stock EDK2 can boot ISOs and WinPE sees removable USB media), unless explicitly disabled
    /// with `--xhci 0`.
    pub fn xhci_active(&self) -> bool {
        self.xhci.unwrap_or(
            self.cdrom.is_some()
                || self.answer_disc.is_some()
                || self.usb_stick.is_some()
                || self.camera_sock.is_some()
                || self.usb_helper_sock.is_some(),
        )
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
        let ram_bytes =
            self.memory_mb.checked_mul(1024 * 1024).ok_or_else(|| "--memory-mb overflow".to_string())?;
        if let Some(bits) = self.ipa_bits
            && !matches!(bits, 36 | 40)
        {
            return Err(format!("--ipa-bits {bits} must be 36 or 40"));
        }
        let max_ram_size = match self.ipa_bits {
            Some(bits) => crate::layout::IpaLayout::for_max_ipa_bits(bits)?.max_ram_size,
            None => crate::layout::MAX_RAM_SIZE,
        };
        if ram_bytes > max_ram_size {
            let label = self.ipa_bits.unwrap_or(crate::layout::IPA_BITS);
            return Err(format!("--memory-mb {} exceeds {label}-bit IPA RAM ceiling", self.memory_mb));
        }
        if self.code_path.as_os_str().is_empty() {
            return Err("--code <edk2-aarch64-code.fd> is required".to_string());
        }
        if self.vars_path.as_os_str().is_empty() {
            return Err("--vars <vars.fd> is required".to_string());
        }
        if !(1..=31).contains(&self.pvg_slot) {
            return Err(format!("--pvg-slot {} (0x{:02x}) must be in 1..=31", self.pvg_slot, self.pvg_slot));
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
        for (idx, disk) in self.disks.iter().enumerate() {
            if disk.path.as_os_str().is_empty() {
                return Err(format!("disk[{idx}] path must not be empty"));
            }
            if let Some(ref serial) = disk.serial
                && serial.trim().is_empty()
            {
                return Err(format!("disk[{idx}] serial must not be empty"));
            }
        }
        if let Some(ref p) = self.cdrom
            && p.as_os_str().is_empty()
        {
            return Err("--cdrom path must not be empty".to_string());
        }
        if let Some(ref p) = self.answer_disc
            && p.as_os_str().is_empty()
        {
            return Err("--answer-disc path must not be empty".to_string());
        }
        if let Some(ref p) = self.usb_stick {
            if p.as_os_str().is_empty() {
                return Err("--usb-stick path must not be empty".to_string());
            }
            if self.xhci == Some(false) {
                return Err("--usb-stick requires xHCI (incompatible with --xhci 0)".to_string());
            }
        }
        if let Some(ref p) = self.kernel
            && p.as_os_str().is_empty()
        {
            return Err("--kernel path must not be empty".to_string());
        }
        if let Some(ref p) = self.initrd {
            if p.as_os_str().is_empty() {
                return Err("--initrd path must not be empty".to_string());
            }
            if self.kernel.is_none() {
                return Err("--initrd requires --kernel <path>".to_string());
            }
        }
        if self.append.is_some() && self.kernel.is_none() {
            return Err("--append requires --kernel <path>".to_string());
        }
        if let Some(ref p) = self.serial_sock
            && p.as_os_str().is_empty()
        {
            return Err("--serial-sock path must not be empty".to_string());
        }
        if let Some(ref p) = self.fs_supervisor_sock
            && p.as_os_str().is_empty()
        {
            return Err("--fs-supervisor-sock path must not be empty".to_string());
        }
        if let Some(ref p) = self.audio_helper_sock
            && p.as_os_str().is_empty()
        {
            return Err("--audio-helper-sock path must not be empty".to_string());
        }
        if let Some(ref p) = self.net_helper_sock
            && p.as_os_str().is_empty()
        {
            return Err("--net-helper-sock path must not be empty".to_string());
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
            if (mask & KOSM_BUS_HOST_SVC_FS) != 0
                && self.fs_path.is_none()
                && self.fs_supervisor_sock.is_none()
            {
                return Err(
                    "--kosm-bus includes 'fs' which requires --fs-path <path> or --fs-supervisor-sock <path>"
                        .to_string(),
                );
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

    /// Resolved serial console log path (`--console-log` or `<run_dir>/console.log`,
    /// omitted automatically when `--serial-sock` is used without an explicit `--console-log`).
    pub fn resolved_console_log(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.console_log {
            Some(p.clone())
        } else if self.serial_sock.is_some() {
            None
        } else if !self.run_dir.as_os_str().is_empty() {
            Some(self.run_dir.join("console.log"))
        } else {
            None
        }
    }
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
    pub ahci_bdf: Option<PciBdf>,
    pub xhci_bdf: Option<PciBdf>,
    pub pvg_slot: u8,
}

impl PciSlotPlan {
    /// Compute deterministic non-overlapping bus 0 slots for `cfg`, reserving slot `0` for the
    /// host bridge and `cfg.pvg_slot` exclusively for Profil B (`pvg-fwd` + `kosm-bus`).
    pub(crate) fn from_config(cfg: &MachineConfig) -> Result<Self, String> {
        if !(1..=31).contains(&cfg.pvg_slot) {
            return Err(format!("--pvg-slot {} (0x{:02x}) must be in 1..=31", cfg.pvg_slot, cfg.pvg_slot));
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
        let ram_swap_bdf = if cfg.ram_swap_mb > 0 { Some(alloc_preferred(&mut used_mask, 3)?) } else { None };
        let rng_bdf = alloc_preferred(&mut used_mask, 4)?;
        let balloon_bdf = if cfg.balloon { Some(alloc_preferred(&mut used_mask, 5)?) } else { None };

        let extra_count = cfg.disks.len().saturating_sub(1);
        let mut extra_disk_bdfs = Vec::with_capacity(extra_count);
        for _ in 0..extra_count {
            extra_disk_bdfs.push(alloc_from(&mut used_mask, 6, "too many --disk devices for PCI bus 0")?);
        }

        // Attach temporary/removable CD-ROM/USB controller strictly AFTER permanent devices
        // and extra disks so GPU and disk PCI device instances never shift.
        let use_xhci = cfg.xhci_active();
        let xhci_bdf = if use_xhci {
            Some(alloc_from(&mut used_mask, 6, "no free PCI bus 0 slot for xHCI controller")?)
        } else {
            None
        };
        let ahci_bdf = if !use_xhci && (cfg.cdrom.is_some() || cfg.answer_disc.is_some()) {
            Some(alloc_from(&mut used_mask, 6, "no free PCI bus 0 slot for AHCI CD-ROM controller")?)
        } else {
            None
        };

        Ok(Self {
            net_bdf,
            primary_disk_bdf,
            ram_swap_bdf,
            rng_bdf,
            balloon_bdf,
            extra_disk_bdfs,
            ahci_bdf,
            xhci_bdf,
            pvg_slot: cfg.pvg_slot,
        })
    }
}

/// Validate an existing `run_dir` (refusing symlinks, foreign owners, or group/other access)
/// or create it with owner-only `0700` permissions.
pub fn validate_or_create_run_dir(run_dir: &Path) -> Result<(), String> {
    if run_dir.as_os_str().is_empty() {
        return Ok(());
    }
    let meta = match fs::symlink_metadata(run_dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(run_dir)
                .map_err(|e| format!("create run_dir {}: {e}", run_dir.display()))?;
            fs::set_permissions(run_dir, Permissions::from_mode(0o700))
                .map_err(|e| format!("chmod 0700 run_dir {}: {e}", run_dir.display()))?;
            fs::symlink_metadata(run_dir).map_err(|e| format!("stat run_dir {}: {e}", run_dir.display()))?
        }
        Err(err) => return Err(format!("stat run_dir {}: {err}", run_dir.display())),
    };

    if meta.file_type().is_symlink() {
        return Err(format!("run_dir {} must not be a symlink", run_dir.display()));
    }
    if !meta.is_dir() {
        return Err(format!("run_dir {} is not a directory", run_dir.display()));
    }

    // SAFETY: `geteuid` has no preconditions and never fails.
    let expected_uid = unsafe { libc::geteuid() };
    if meta.uid() != expected_uid {
        return Err(format!(
            "run_dir {} is owned by uid {}, expected {expected_uid}",
            run_dir.display(),
            meta.uid()
        ));
    }

    let perms = meta.mode() & 0o777;
    if (perms & 0o077) != 0 {
        return Err(format!(
            "run_dir {} has insecure permissions {:04o} (group/other access forbidden; expected 0700)",
            run_dir.display(),
            perms
        ));
    }
    if (perms & 0o700) != 0o700 {
        return Err(format!(
            "run_dir {} has insufficient owner permissions {:04o} (expected 0700)",
            run_dir.display(),
            perms
        ));
    }
    Ok(())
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
