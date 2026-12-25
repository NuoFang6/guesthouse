// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Complete ARM64 Hypervisor.framework virtual machine assembler (`MachineConfig` + `Machine`),
//! wiring firmware, DTB, platform peripherals, PCIe/VirtIO/Kosm-Bus devices, `<run_dir>/vmm.sock`
//! control server, `SIGTERM`/`SIGINT` handling, and clean shutdown teardown.

mod cli;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod control_target;
mod disks;
#[cfg_attr(
    not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64")
    )),
    allow(dead_code)
)]
mod input;
#[cfg(target_os = "linux")]
pub mod linux_aarch64;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux_control_target;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux_x86_64;
#[cfg(target_os = "linux")]
mod net_cards;
#[cfg(all(any(target_os = "linux", windows), target_arch = "x86_64"))]
mod q35;
mod run_dir;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod runtime;
mod slots;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod topology_tests;
mod validate;
#[cfg(all(windows, target_arch = "x86_64"))]
mod windows_x86_64;

use crate::devices::vmbus::VmbusGuid;
use crate::layout::host_page_size;
use crate::pci::PciBdf;
use crate::virtio::blk::BlockFlushMode;
use crate::virtio::net::DEFAULT_GUEST_MAC;
use crate::virtio::serial::VirtioSerialConfig;
pub use cli::{CLI_USAGE, CliParseOutcome};
pub use disks::{DiskController, DiskCowMode, DiskSpec, HandedDrive, HandedDriveKind};
use kosm_bus_host::{KOSM_BUS_HOST_SVC_FS, KOSM_BUS_HOST_SVC_NET, NetGuestFwd, NetHostFwd};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use linux_aarch64::Machine;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use linux_x86_64::Machine;
pub use run_dir::validate_or_create_run_dir;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use runtime::Machine;
pub(crate) use slots::PciSlotPlan;
#[cfg(test)]
pub(crate) use slots::extra_disk_bdf;
use std::path::PathBuf;
#[cfg(all(windows, target_arch = "x86_64"))]
pub use windows_x86_64::Machine;

#[cfg(target_os = "linux")]
pub const DEFAULT_VMBUS_MMIO_BASE: u64 = crate::devices::gpupv::GPUPV_VMBUS_WINDOW_BASE;

#[cfg(not(target_os = "linux"))]
pub const DEFAULT_VMBUS_MMIO_BASE: u64 = 0x100_0000_0000;

#[cfg(target_os = "linux")]
pub const DEFAULT_VMBUS_MMIO_SIZE: u64 = crate::devices::gpupv::GPUPV_VMBUS_WINDOW_SIZE;

#[cfg(not(target_os = "linux"))]
pub const DEFAULT_VMBUS_MMIO_SIZE: u64 = 0x10_0000_0000;

#[cfg(target_os = "linux")]
pub const DEFAULT_NVFWD_WIN_GB: u32 =
    (guesthouse_gpu_worker_proto::nvfwd::NVFWD_DEFAULT_WIN_SIZE >> 30) as u32;

#[cfg(not(target_os = "linux"))]
pub const DEFAULT_NVFWD_WIN_GB: u32 = 64;

#[cfg(target_os = "linux")]
pub const DEFAULT_VIRGL_HOSTMEM_MB: u64 =
    guesthouse_gpu_worker_proto::virgl::VIRTIO_GPU_DEFAULT_HOSTMEM_SIZE >> 20;

#[cfg(not(target_os = "linux"))]
pub const DEFAULT_VIRGL_HOSTMEM_MB: u64 = 8192;

pub const DEFAULT_VIRGL_WIDTH: u32 = 1920;
pub const DEFAULT_VIRGL_HEIGHT: u32 = 1080;
const MIN_NVFWD_WIN_GB: u32 = 1;
const MAX_NVFWD_WIN_GB: u32 = 256;
const MIN_VIRGL_HOSTMEM_MB: u64 = 64;
const MAX_VIRGL_HOSTMEM_MB: u64 = 65_536;

#[cfg(target_os = "linux")]
const MIN_VIRGL_DIM: u32 = guesthouse_gpu_worker_proto::virgl::VIRGL_MIN_DIM;

#[cfg(not(target_os = "linux"))]
const MIN_VIRGL_DIM: u32 = 64;

#[cfg(target_os = "linux")]
const MAX_VIRGL_DIM: u32 = guesthouse_gpu_worker_proto::virgl::VIRGL_MAX_DIM;

#[cfg(not(target_os = "linux"))]
const MAX_VIRGL_DIM: u32 = 4095;

const MAX_FW_CFG_OPT_NAME_LEN: usize = 55;
const DEFAULT_VIRTIO_NET_MTU: u16 = 1500;

/// Refused instead of ignored: KVM takes its own width from the host and the devices of the guest.
#[cfg(target_os = "linux")]
const IPA_BITS_ON_KVM: &str = "--ipa-bits is only supported on macOS";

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

/// x86_64 System Management Mode (SMM) policy (`--smm <auto|on|off>`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum SmmMode {
    /// Automatically enable SMM for OVMF Windows 11 x64 or persistent `--vars` boots when host
    /// KVM supports `KVM_CAP_X86_SMM` and `KVM_CAP_MULTI_ADDRESS_SPACE >= 2`.
    #[default]
    Auto,
    /// Require full x86_64 SMM support (fail if direct `--kernel` boot or host lacks SMM).
    On,
    /// Disable x86_64 SMM even when host KVM supports it.
    Off,
}

impl SmmMode {
    /// Parse a `--smm` value (`"auto"`, `"on"`, `"1"`, `"true"`, `"off"`, `"0"`, or `"false"`).
    pub fn parse(v: &str) -> Result<Self, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "on" | "1" | "true" => Ok(Self::On),
            "off" | "0" | "false" => Ok(Self::Off),
            other => Err(format!("invalid --smm '{other}' (expected auto, on, or off)")),
        }
    }
}

/// What the host decides about Secure Boot, for `--uefi-vars`. Nothing in the guest can change it, not even the
/// firmware.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SecureBoot {
    /// Whether it is on, once there is a platform key.
    pub on: bool,
    /// Whether the firmware's setup screen may change the keys without a signature, for as long as this process runs.
    /// Any other program could too that Secure Boot lets start before the system.
    pub keys_unlocked: bool,
}

impl Default for SecureBoot {
    fn default() -> Self {
        Self { on: true, keys_unlocked: false }
    }
}

/// x86_64 Hyper-V enlightenments and VMBus policy (`--hyperv [auto|on|off]`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum HypervMode {
    /// Automatically enable Hyper-V and VMBus for `--guest windows`, with `--gpu-card`, or whenever any `--gpupv-*`
    /// option is configured; disabled for `--guest linux` otherwise.
    #[default]
    Auto,
    /// Explicitly enable Hyper-V enlightenments and VMBus.
    On,
    /// Explicitly disable Hyper-V enlightenments and VMBus (incompatible with `--gpupv-*`).
    Off,
}

impl HypervMode {
    /// Parse a `--hyperv` value (`"auto"`, `"on"`, `"1"`, `"true"`, `"yes"`, `"off"`, `"0"`, `"false"`, or `"no"`).
    pub fn parse(v: &str) -> Result<Self, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "on" | "1" | "true" | "yes" => Ok(Self::On),
            "off" | "0" | "false" | "no" => Ok(Self::Off),
            other => Err(format!("invalid --hyperv '{other}' (expected auto, on, or off)")),
        }
    }
}

/// Whose graphics card the guest gets to use, on a Windows host (`--gpu-card`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GpuCardChoice {
    Amd,
    /// **Doesn't work yet.**
    Nvidia,
    /// None. The tests' stand-in for Windows' graphics kernel answers, which draws and computes nothing.
    StandIn,
}

impl GpuCardChoice {
    pub fn parse(v: &str) -> Result<Self, String> {
        match v {
            "amd" => Ok(Self::Amd),
            "nvidia" => Ok(Self::Nvidia),
            "standin" => Ok(Self::StandIn),
            other => Err(format!("invalid --gpu-card '{other}' (expected amd, nvidia, or standin)")),
        }
    }
}

/// A place on the PC's PCI bus, as `BUS:DEVICE.FUNCTION` in hex.
fn parse_pci_place(option: &str, v: &str) -> Result<PciBdf, String> {
    let number = |digits: &str, most: u8| {
        let is_hex = !digits.is_empty() && digits.bytes().all(|digit| digit.is_ascii_hexdigit());
        let number = u8::from_str_radix(digits, 16).ok().filter(|_| is_hex);
        number.filter(|number| *number <= most)
    };
    let place = v.split_once(':').and_then(|(bus, rest)| {
        let (device, function) = rest.split_once('.')?;
        Some(PciBdf::new(number(bus, 0xff)?, number(device, 31)?, number(function, 7)?))
    });
    place.ok_or_else(|| format!("invalid {option} '{v}' (expected a place on the PCI bus such as 0b:00.0)"))
}

/// The network card of a guest without Kosm-Net (`--net-card <virtio|hyperv>`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum NetCard {
    #[default]
    Virtio,
    /// The one on Hyper-V's VMBus, which Windows brings a driver along for. On a Windows host alone.
    HyperV,
}

impl NetCard {
    /// Parse a `--net-card` value (`"virtio"` or `"hyperv"`).
    pub fn parse(v: &str) -> Result<Self, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "virtio" => Ok(Self::Virtio),
            "hyperv" => Ok(Self::HyperV),
            other => Err(format!("invalid --net-card '{other}' (expected virtio or hyperv)")),
        }
    }
}

/// The screen that a guest's own drivers find (`--video <firmware|hyperv>`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum VideoCard {
    /// None but the firmware's framebuffer, whose size stays as it is.
    #[default]
    Firmware,
    /// Hyper-V's on its VMBus, whose size the guest can change. On a Windows host alone.
    HyperV,
}

impl VideoCard {
    /// Parse a `--video` value (`"firmware"` or `"hyperv"`).
    pub fn parse(v: &str) -> Result<Self, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "firmware" => Ok(Self::Firmware),
            "hyperv" => Ok(Self::HyperV),
            other => Err(format!("invalid --video '{other}' (expected firmware or hyperv)")),
        }
    }
}

/// Resolve whether x86_64 Q35 SMM should be enabled for `cfg` given host KVM SMM support
/// (`KVM_CAP_X86_SMM` + `KVM_CAP_MULTI_ADDRESS_SPACE >= 2`).
///
/// Out-of-process Linux GPU workers (`--nvfwd-sock` / `--virgl-sock`) map the shared guest RAM
/// `memfd` directly without dynamic SMRAM revocation, so `SmmMode::Auto` resolves to `false` and
/// `SmmMode::On` fails closed when either is configured. Windows GPU-PV (`--gpupv-*`) accesses
/// guest RAM in-process through `GuestMemory` DMA barriers and keeps SMM enabled.
pub fn resolve_smm_enabled(cfg: &MachineConfig, host_supports_smm: bool) -> Result<bool, String> {
    let has_external_gpu_worker = cfg.nvfwd_sock.is_some() || cfg.virgl_sock.is_some();
    match cfg.smm {
        SmmMode::Off => Ok(false),
        SmmMode::On => {
            if has_external_gpu_worker {
                return Err(
                    "--smm on cannot be combined with out-of-process GPU workers (--nvfwd-sock / --virgl-sock) because they map the shared guest RAM memfd directly without dynamic SMRAM revocation"
                        .to_string(),
                );
            }
            if cfg.kernel.is_some() {
                return Err("--smm on requires OVMF firmware boot (incompatible with direct --kernel boot)"
                    .to_string());
            }
            if !host_supports_smm {
                return Err(
                    "--smm on requested, but host KVM lacks required SMM support (need KVM_CAP_X86_SMM and KVM_CAP_MULTI_ADDRESS_SPACE >= 2)"
                        .to_string(),
                );
            }
            Ok(true)
        }
        SmmMode::Auto => Ok(!has_external_gpu_worker
            && cfg.kernel.is_none()
            && host_supports_smm
            && (cfg.guest == GuestOs::Windows || !cfg.vars_path.as_os_str().is_empty())),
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
    /// Whether the guest may run virtual machines itself. A Windows host only, as the others decide it by themselves.
    pub nested: bool,
    pub memory_mb: u64,
    pub ipa_bits: Option<u32>,
    pub code_path: PathBuf,
    pub vars_path: PathBuf,
    /// Instead of `vars_path`, on Windows: this process keeps the variables, and the guest can only ask for them.
    pub uefi_vars: Option<PathBuf>,
    /// What only the host decides about them. The guest's firmware can't.
    pub secure_boot: SecureBoot,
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
    pub net_card: NetCard,
    pub mac: [u8; 6],
    pub hostfwds: Vec<NetHostFwd>,
    pub mtu: u16,
    pub fw_cfg: Vec<(String, Vec<u8>)>,
    pub tso: bool,
    pub kosm_bus: Option<String>,
    pub console_log: Option<PathBuf>,
    /// The console log has no line from where it has this text.
    pub console_log_leave_out: Option<String>,
    pub serial_sock: Option<PathBuf>,
    /// `virtio-serial-pci` and its named ports, on Linux and Windows.
    pub virtio_serial: VirtioSerialConfig,
    pub vmm_sock: Option<PathBuf>,
    pub pid_file: Option<PathBuf>,
    pub tpm_socket: Option<PathBuf>,
    pub tpm_builtin: bool,
    /// The full TPM, a program that is started for this machine (`windows/tpm`).
    pub tpm_program: Option<PathBuf>,
    /// The full TPM that whoever started this process started for it, as `TpmHandles` says it. The VMM starts none
    /// then, which it couldn't in a container, and knows nothing of its state. A Windows host only.
    pub tpm_handles: Option<String>,
    /// Where the TPM keeps its state. Without it, each start has a new one, which only the built-in one can be.
    pub tpm_state: Option<PathBuf>,
    pub pvg_slot: u8,
    pub pvg_socket: Option<PathBuf>,
    pub pvg_rom: Option<PathBuf>,
    pub pvg_hostmem_mb: u64,
    pub pvg_kosm_only: bool,
    pub fs_path: Option<PathBuf>,
    pub fs_bin: Option<PathBuf>,
    pub fs_supervisor_sock: Option<PathBuf>,
    pub audio_helper_sock: Option<PathBuf>,
    /// The socket of `sound-helper`. With it the machine has an HD Audio card.
    pub sound_sock: Option<PathBuf>,
    /// Whether that card has a microphone (`--sound-microphone 1`).
    pub sound_microphone: bool,
    pub net_helper_sock: Option<PathBuf>,
    /// NetHelper socket of a second card, the private link to the host beside a first one on a bridge.
    pub link_net_helper_sock: Option<PathBuf>,
    /// The private link's address (`--link-net-mac <mac>`).
    pub link_net_mac: Option<[u8; 6]>,
    pub fs_tag: String,
    pub fs_writable: bool,
    pub fs_project: bool,
    pub fs_noflush: bool,
    pub fs_quarantine: bool,
    pub fs_cache_ms: u32,
    pub net_queues: u16,
    pub net_host_loopback: bool,
    /// The guest reaches nothing by itself, not even its host, and only answers what the forwards bring it. A
    /// Windows host only, as elsewhere the net helper is told.
    pub net_restrict: bool,
    /// The net helper that whoever started this process started for it, as `StartedNetHelper` says it. The VMM
    /// starts none then, which it couldn't in a container. A Windows host only.
    pub net_helper_handles: Option<String>,
    /// The port that the guest finds its shared folders on, on a Hyper-V socket. A Windows host only.
    pub share_port: Option<u32>,
    /// The pipes to the program that serves them, as `name_ends` of `guesthouse-folders` says it. The VMM opens no
    /// file of a user's itself. A Windows host only.
    pub share_handles: Option<String>,
    /// The port that this PC calls the guest on, by a Hyper-V socket, and the pipes to the program that does it, as
    /// `name_ends` of `guesthouse-folders` says them. A Windows host only.
    pub call_port: Option<u32>,
    pub call_handles: Option<String>,
    pub net_guestfwds: Vec<NetGuestFwd>,
    pub audio_rate: u32,
    pub audio_channels: u16,
    pub audio_volume: u8,
    pub audio_muted: bool,
    pub audio_capture: bool,
    pub balloon: bool,
    pub require_sandbox: bool,
    /// Optional per-vCPU host CPU affinity specification (`--cpu-pin <spec>`, e.g. `"0-3"` or `"2,3,6,7"`).
    pub cpu_pin: Option<String>,
    /// Optional per-VM KVM halt-polling cap in nanoseconds (`--halt-poll-ns <ns>`).
    pub halt_poll_ns: Option<u32>,
    /// Throwaway copy-on-write disk mode for writable disks (`--disk-cow <off|auto|reflink|overlay>`).
    pub disk_cow: DiskCowMode,
    /// Optional Linux `guesthouse-frame-socket` path for `ramfb` boot display (`--frame-sock <path>`).
    pub frame_sock: Option<PathBuf>,
    /// The memory that whoever started this process made for the guest's pictures, by the number of its handle.
    /// Without it a viewer gets a graphics card's textures, which a VMM in a sandbox can't make. A Windows host
    /// only.
    pub frame_memory: Option<usize>,
    /// The screen beside the firmware's framebuffer (`--video <firmware|hyperv>`).
    pub video: VideoCard,
    /// Where the VM's window sends its keyboard and pointer, in QMP's words (`--input-sock <path>`, Linux).
    pub input_sock: Option<PathBuf>,
    /// Optional pre-opened `/dev/kvm` descriptor passed by a launcher (`--kvm-fd <fd>`).
    pub kvm_fd: Option<i32>,
    /// Skip best-effort unprivileged Linux `unshare` namespace isolation (`--no-namespaces`).
    pub no_namespaces: bool,
    /// x86_64 Q35 System Management Mode policy (`--smm <auto|on|off>`).
    pub smm: SmmMode,
    /// x86_64 Hyper-V enlightenments and VMBus policy (`--hyperv [auto|on|off]`).
    pub hyperv: HypervMode,
    /// Optional pre-opened sealed `memfd` for Guest RAM handover (`--ram-fd <fd>`).
    pub ram_fd: Option<i32>,
    /// Optional pre-opened sealed 64 GiB `memfd` for the GPU-PV VMBus IOMEM window (`--gpupv-iomem-fd <fd>`).
    pub gpupv_iomem_fd: Option<i32>,
    /// Optional Unix socket path for the GPU-PV Global VMBus channel (`--gpupv-global-sock <path>`).
    pub gpupv_global_sock: Option<PathBuf>,
    /// Optional Unix socket path for the GPU-PV vGPU VMBus channel (`--gpupv-vgpu-sock <path>`).
    pub gpupv_vgpu_sock: Option<PathBuf>,
    /// Optional PCI vendor ID override for `gpupv-render` (`--gpupv-render-vendor <hex-or-dec>`, default `0x1414`).
    pub gpupv_render_vendor: Option<u16>,
    /// Optional PCI device ID override for `gpupv-render` (`--gpupv-render-device <hex-or-dec>`, default `0x008E`).
    pub gpupv_render_device: Option<u16>,
    /// Optional adapter LUID override for `gpupv-render` (`--gpupv-render-luid <hex-or-dec>`).
    pub gpupv_render_luid: Option<u64>,
    /// Optional protocol version override for `gpupv-render` (`--gpupv-render-version <u32>`).
    pub gpupv_render_version: Option<u32>,
    /// Optional host capability mask override for `gpupv-render` (`--gpupv-render-hostcaps <u32>`).
    pub gpupv_render_hostcaps: Option<u32>,
    /// Optional vGPU instance GUID override shared by `gpupv-vgpu` and `gpupv-render` (`--gpupv-vgpu-guid <uuid>`).
    pub gpupv_vgpu_guid: Option<String>,
    /// The PC's graphics card, for the guest to use too (`--gpu-card <amd|nvidia|standin>`; Windows hosts).
    pub gpu_card: Option<GpuCardChoice>,
    /// Where that card is on the PC's PCI bus (`--gpu-card-at <bus:device.function>`). Without it, the PC may have only
    /// one of this maker's.
    pub gpu_card_at: Option<PciBdf>,
    /// The process that starts those of the guest's programs, which whoever started this one has started for it, as
    /// `VmmsStarter` says it. The VMM starts none then, which it couldn't in a container (`--gpu-starter-handles`).
    pub gpu_starter_handles: Option<String>,
    /// The guest's work for the card is recorded in this folder and not done (`--gpu-hold-submissions <path>`).
    pub gpu_hold_submissions: Option<PathBuf>,
    /// A value for sharing the card out between machines (`--gpu-memory-mb <MiB>`). Without it, it depends on the card.
    pub gpu_memory_mb: Option<u64>,
    /// Guest physical base address of the VMBus MMIO window (`--vmbus-mmio-base <hex-or-dec>`).
    pub vmbus_mmio_base: u64,
    /// Guest physical size of the VMBus MMIO window (`--vmbus-mmio-size <hex-or-dec>`).
    pub vmbus_mmio_size: u64,
    /// Whether `--vmbus-mmio-base` was explicitly provided on the CLI.
    pub vmbus_mmio_base_explicit: bool,
    /// Optional Unix socket path for out-of-process `guesthouse-nvfwd-worker` (`--nvfwd-sock <path>`).
    pub nvfwd_sock: Option<PathBuf>,
    /// Guest BAR 4 window size in GiB for `nvfwd` (`--nvfwd-win-gb <u32>`, power-of-two in `1..=256`, default 64).
    pub nvfwd_win_gb: u32,
    /// Optional Unix socket path for out-of-process `guesthouse-virgl-worker` (`--virgl-sock <path>`).
    pub virgl_sock: Option<PathBuf>,
    /// VirtIO-GPU BAR 2 hostmem size in MiB (`--virgl-hostmem-mb <u64>`, power-of-two in `64..=65536`, default 8192).
    pub virgl_hostmem_mb: u64,
    /// VirtIO-GPU initial scanout width in pixels (`--virgl-width <u32>`, `64..=4095`, default 1920).
    pub virgl_width: u32,
    /// VirtIO-GPU initial scanout height in pixels (`--virgl-height <u32>`, `64..=4095`, default 1080).
    pub virgl_height: u32,
    /// Repeatable `fw_cfg` file entries (`--fw-cfg-file <opt/...=path>`), loaded pre-jail with `O_NOFOLLOW`.
    pub fw_cfg_files: Vec<(String, PathBuf)>,
    /// Repeatable `fw_cfg` string entries (`--fw-cfg-string <opt/...=value>`).
    pub fw_cfg_strings: Vec<(String, String)>,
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
            nested: false,
            memory_mb: 2048,
            ipa_bits: None,
            code_path: PathBuf::new(),
            vars_path: PathBuf::new(),
            uefi_vars: None,
            secure_boot: SecureBoot::default(),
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
            net_card: NetCard::default(),
            mac: DEFAULT_GUEST_MAC,
            hostfwds: Vec::new(),
            mtu: DEFAULT_VIRTIO_NET_MTU,
            fw_cfg: Vec::new(),
            tso: true,
            kosm_bus: None,
            console_log: None,
            console_log_leave_out: None,
            serial_sock: None,
            virtio_serial: VirtioSerialConfig::default(),
            vmm_sock: None,
            pid_file: None,
            tpm_socket: None,
            tpm_builtin: false,
            tpm_program: None,
            tpm_handles: None,
            tpm_state: None,
            pvg_slot: DEFAULT_LINUX_PVG_SLOT,
            pvg_socket: None,
            pvg_rom: None,
            pvg_hostmem_mb: 0,
            pvg_kosm_only: true,
            fs_path: None,
            fs_bin: None,
            fs_supervisor_sock: None,
            sound_sock: None,
            sound_microphone: false,
            audio_helper_sock: None,
            net_helper_sock: None,
            link_net_helper_sock: None,
            link_net_mac: None,
            fs_tag: DEFAULT_FS_TAG.to_string(),
            fs_writable: false,
            fs_project: false,
            fs_noflush: false,
            fs_quarantine: false,
            fs_cache_ms: DEFAULT_FS_CACHE_MS,
            net_queues: DEFAULT_NET_QUEUES,
            net_host_loopback: false,
            net_restrict: false,
            net_helper_handles: None,
            share_port: None,
            share_handles: None,
            call_port: None,
            call_handles: None,
            net_guestfwds: Vec::new(),
            audio_rate: DEFAULT_AUDIO_RATE,
            audio_channels: DEFAULT_AUDIO_CHANNELS,
            audio_volume: DEFAULT_AUDIO_VOLUME,
            audio_muted: false,
            audio_capture: false,
            // On Windows it doesn't go together with a graphics card, and a Windows guest has no driver for it.
            balloon: !cfg!(windows),
            require_sandbox: false,
            cpu_pin: None,
            halt_poll_ns: None,
            disk_cow: DiskCowMode::Off,
            frame_sock: None,
            frame_memory: None,
            video: VideoCard::default(),
            input_sock: None,
            kvm_fd: None,
            no_namespaces: false,
            smm: SmmMode::Auto,
            hyperv: HypervMode::Auto,
            ram_fd: None,
            gpupv_iomem_fd: None,
            gpupv_global_sock: None,
            gpupv_vgpu_sock: None,
            gpupv_render_vendor: None,
            gpupv_render_device: None,
            gpupv_render_luid: None,
            gpupv_render_version: None,
            gpupv_render_hostcaps: None,
            gpupv_vgpu_guid: None,
            gpu_card: None,
            gpu_card_at: None,
            gpu_starter_handles: None,
            gpu_hold_submissions: None,
            gpu_memory_mb: None,
            vmbus_mmio_base: DEFAULT_VMBUS_MMIO_BASE,
            vmbus_mmio_size: DEFAULT_VMBUS_MMIO_SIZE,
            vmbus_mmio_base_explicit: false,
            nvfwd_sock: None,
            nvfwd_win_gb: DEFAULT_NVFWD_WIN_GB,
            virgl_sock: None,
            virgl_hostmem_mb: DEFAULT_VIRGL_HOSTMEM_MB,
            virgl_width: DEFAULT_VIRGL_WIDTH,
            virgl_height: DEFAULT_VIRGL_HEIGHT,
            fw_cfg_files: Vec::new(),
            fw_cfg_strings: Vec::new(),
        }
    }
}

impl MachineConfig {
    /// Parsed Kosm-Bus service bitmask (`0` when `--kosm-bus` is unset).
    pub fn kosm_bus_service_mask(&self) -> u32 {
        self.kosm_bus.as_deref().and_then(|spec| crate::pci::parse_kosm_bus_services(spec).ok()).unwrap_or(0)
    }

    /// Whether the xHCI 1.1 controller (`qemu-xhci`) should be attached.
    /// Defaults to `true` for `--guest windows` or whenever `--cdrom`, `--answer-disc`,
    /// `--usb-stick`, `--camera-sock`, or `--usb-helper-sock` is present (so stock EDK2 and Windows
    /// guests have USB 3.0 CD-ROM, removable USB media, USB HID, and host USB passthrough), unless
    /// explicitly disabled with `--xhci 0`.
    pub fn xhci_active(&self) -> bool {
        self.xhci.unwrap_or(
            matches!(self.guest, GuestOs::Windows)
                || self.cdrom.is_some()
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

    /// Whether a TPM 2.0 CRB device (`swtpm` socket, the built-in one or the full one) is enabled.
    pub fn tpm_enabled(&self) -> bool {
        self.tpm_socket.is_some()
            || self.tpm_builtin
            || self.tpm_program.is_some()
            || self.tpm_handles.is_some()
    }

    /// Whether any `--gpupv-*` option has been configured.
    pub fn has_any_gpupv_option(&self) -> bool {
        self.gpupv_iomem_fd.is_some()
            || self.gpupv_global_sock.is_some()
            || self.gpupv_vgpu_sock.is_some()
            || self.gpupv_render_vendor.is_some()
            || self.gpupv_render_device.is_some()
            || self.gpupv_render_luid.is_some()
            || self.gpupv_render_version.is_some()
            || self.gpupv_render_hostcaps.is_some()
            || self.gpupv_vgpu_guid.is_some()
    }

    /// Whether a whole drive of the host's is among the disks, whose discard is an ioctl confinement has
    /// to leave open. Partitions come over a socket and need nothing.
    pub fn has_whole_host_drive(&self) -> bool {
        let is_block = |disk: &DiskSpec| disk.handed.is_some_and(|h| h.kind == HandedDriveKind::Block);
        self.disks.iter().any(is_block)
    }

    /// Whether GPU-PV VMBus channels and the `gpupv-render` PCI device are configured.
    pub fn gpupv_enabled(&self) -> bool {
        self.gpupv_global_sock.is_some() && self.gpupv_vgpu_sock.is_some()
    }

    /// Whether Hyper-V enlightenments and VMBus should be enabled for this configuration.
    pub fn hyperv_enabled(&self) -> bool {
        match self.hyperv {
            HypervMode::On => true,
            HypervMode::Off => false,
            HypervMode::Auto => {
                matches!(self.guest, GuestOs::Windows)
                    || self.has_any_gpupv_option()
                    || self.gpu_card.is_some()
            }
        }
    }

    /// Configured `nvfwd` BAR 4 window size in bytes (`nvfwd_win_gb << 30`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn nvfwd_win_bytes(&self) -> u64 {
        u64::from(self.nvfwd_win_gb) << 30
    }

    /// Configured VirtIO-GPU BAR 2 host-visible memory size in bytes (`virgl_hostmem_mb << 20`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn virgl_hostmem_bytes(&self) -> u64 {
        self.virgl_hostmem_mb << 20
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
