// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Host memory budgeting, BAR 2 hostmem/host-swap overrides, and Kosmodrom startup/input options.

use super::{LINUX, Launch};
use std::path::Path;

/// Environment variable overriding `Launch::host_swap_mb` in development/lane tests.
pub const HOST_SWAP_MB_ENV: &str = "GUESTHOUSE_HOST_SWAP_MB";

/// Development-only override for `Launch::host_swap_mb`.
pub fn host_swap_mb_override() -> Option<u64> {
    crate::environment::text(HOST_SWAP_MB_ENV)?.trim().parse::<u64>().ok()
}

/// The option ROM of Kosmodrom's device, built by `mac/kosmfb`: in the machine's folder, or
/// else beside QEMU's firmware, where the app has it. With neither the machine starts with no
/// firmware picture, and the screen is dark until the guest's driver is up.
pub const KOSM_ROM_FILE: &str = "kosmfb.rom";

/// Kosmodrom's half on the Mac, beside `guesthouse-pvg-host` (`mac/build-kosm-host.sh`).
pub const KOSM_DYLIB: &str = "libkosm_host.dylib";

/// Default BAR 2 shared hostmem size in MiB for Linux machines when QEMU supports `hostmem-size=`.
pub const DEFAULT_HOSTMEM_MB: u64 = 2048;
/// Environment variable overriding the Linux BAR 2 hostmem size in MiB (`0` disables it).
pub const HOSTMEM_ENV: &str = "GUESTHOUSE_HOSTMEM_MB";
/// Total Mac RAM threshold (16 GiB) at or below which automatic BAR 2 hostmem is capped conservatively.
pub const COMPACT_HOST_RAM_MB: u64 = 16 * 1024;
/// Maximum automatic BAR 2 hostmem size in MiB on Macs with `<= COMPACT_HOST_RAM_MB` unified RAM.
pub const COMPACT_MAX_HOSTMEM_MB: u64 = 1024;
/// Minimum automatic BAR 2 hostmem size in MiB so sparse GPU hostmem stays active even when
/// guest RAM and lazy host swap are tight; explicit `GUESTHOUSE_HOSTMEM_MB=0` still disables it.
pub const MIN_AUTO_HOSTMEM_MB: u64 = 512;
/// Host OS memory headroom reserved when budgeting VM commitment against `hw.memsize`.
pub const HOST_MEMORY_RESERVE_MB: u64 = 4096;

fn dev_env(name: &str) -> Option<String> {
    crate::environment::development(name)?.into_string().ok()
}

/// Resolves the BAR 2 hostmem size in MiB for a machine of `kind` given whether QEMU supports
/// `hostmem-size=`. Always `0` for non-Linux machines (including Windows).
pub fn hostmem_mb_for(kind: &str, qemu_supports_hostmem: bool) -> u64 {
    hostmem_mb_with_override(kind, qemu_supports_hostmem, dev_env(HOSTMEM_ENV).as_deref())
}

fn parse_hostmem_override(env_override: Option<&str>) -> Option<u64> {
    match env_override?.trim().parse::<u64>().ok()? {
        0 => Some(0),
        mb if mb.is_power_of_two() && (256..=16384).contains(&mb) => Some(mb),
        _ => None,
    }
}

pub(super) fn hostmem_mb_with_override(
    kind: &str,
    qemu_supports_hostmem: bool,
    env_override: Option<&str>,
) -> u64 {
    if kind != LINUX || !qemu_supports_hostmem {
        return 0;
    }
    parse_hostmem_override(env_override).unwrap_or(DEFAULT_HOSTMEM_MB)
}

fn largest_bar2_power_of_two(limit_mb: u64) -> u64 {
    for candidate in [2048, 1024, 512, 256] {
        if limit_mb >= candidate {
            return candidate;
        }
    }
    0
}

/// Host memory commitment (`guest_ram_mb + hostmem_bar2_mb + host_swap_mb`) evaluated against
/// macOS unified memory (`hw.memsize`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryBudget {
    pub host_ram_mb: u64,
    pub safe_budget_mb: u64,
    pub guest_ram_mb: u64,
    pub hostmem_bar2_mb: u64,
    pub host_swap_mb: u64,
    pub total_committed_mb: u64,
    /// True when automatic BAR 2 `hostmem-size` was scaled below `DEFAULT_HOSTMEM_MB`.
    pub hostmem_scaled: bool,
    /// True when `total_committed_mb` exceeds `safe_budget_mb` on a host with known `hw.memsize`.
    pub overcommitted: bool,
}

impl MemoryBudget {
    /// Structured log line emitted when automatic BAR 2 was scaled down or commitment exceeds
    /// the host's safe budget.
    pub fn log_line(&self, id: &str) -> Option<String> {
        if self.overcommitted {
            Some(format!(
                "guesthouse-agent: {id}: memory_budget warning=overcommitted host_ram_mb={} safe_budget_mb={} guest_ram_mb={} hostmem_bar2_mb={} host_swap_mb={} total_committed_mb={}",
                self.host_ram_mb,
                self.safe_budget_mb,
                self.guest_ram_mb,
                self.hostmem_bar2_mb,
                self.host_swap_mb,
                self.total_committed_mb,
            ))
        } else if self.hostmem_scaled {
            Some(format!(
                "guesthouse-agent: {id}: memory_budget scaled_hostmem_mb={} default_hostmem_mb={} host_ram_mb={} safe_budget_mb={} guest_ram_mb={} host_swap_mb={} total_committed_mb={}",
                self.hostmem_bar2_mb,
                DEFAULT_HOSTMEM_MB,
                self.host_ram_mb,
                self.safe_budget_mb,
                self.guest_ram_mb,
                self.host_swap_mb,
                self.total_committed_mb,
            ))
        } else {
            None
        }
    }
}

/// Evaluates total host commitment (`guest_ram_mb + hostmem_bar2_mb + host_swap_mb`) against
/// `host_ram_mb` and scales automatic Linux BAR 2 `hostmem-size` conservatively on tight hosts
/// (including `<= 16 GiB` unified-RAM Macs). Explicit `GUESTHOUSE_HOSTMEM_MB` overrides or
/// non-zero `explicit_hostmem_mb` values are preserved and still checked for overcommitment.
pub fn budget_for_launch_with_override(
    kind: &str,
    qemu_supports_hostmem: bool,
    guest_ram_mb: u64,
    host_swap_mb: u64,
    explicit_hostmem_mb: Option<u64>,
    host_ram_mb: u64,
    env_override: Option<&str>,
) -> MemoryBudget {
    let reserve_mb = HOST_MEMORY_RESERVE_MB.min(host_ram_mb / 2);
    let safe_budget_mb = host_ram_mb.saturating_sub(reserve_mb);
    let (hostmem_bar2_mb, hostmem_scaled) = if kind != LINUX || !qemu_supports_hostmem {
        (0, false)
    } else if let Some(explicit) = explicit_hostmem_mb.filter(|&mb| mb > 0) {
        (explicit, false)
    } else if let Some(overridden) = parse_hostmem_override(env_override) {
        (overridden, false)
    } else if host_ram_mb == 0 {
        (DEFAULT_HOSTMEM_MB, false)
    } else {
        let ceiling =
            if host_ram_mb <= COMPACT_HOST_RAM_MB { COMPACT_MAX_HOSTMEM_MB } else { DEFAULT_HOSTMEM_MB };
        // Lazy sparse host_swap_mb stays in total_committed_mb for overcommit warnings, but does
        // not zero out BAR 2 hostmem (which keeps HOST_VISIBLE GPU buffers off guest RAM).
        let headroom = safe_budget_mb.saturating_sub(guest_ram_mb);
        let chosen = largest_bar2_power_of_two(ceiling.min(headroom)).max(MIN_AUTO_HOSTMEM_MB);
        (chosen, chosen < DEFAULT_HOSTMEM_MB)
    };
    let total_committed_mb = guest_ram_mb.saturating_add(hostmem_bar2_mb).saturating_add(host_swap_mb);
    let overcommitted = host_ram_mb > 0 && total_committed_mb > safe_budget_mb;
    MemoryBudget {
        host_ram_mb,
        safe_budget_mb,
        guest_ram_mb,
        hostmem_bar2_mb,
        host_swap_mb,
        total_committed_mb,
        hostmem_scaled,
        overcommitted,
    }
}

/// Resolves `MemoryBudget` for `launch` against this Mac's `hw.memsize` and `GUESTHOUSE_HOSTMEM_MB`.
pub fn resolve_memory_budget(
    launch: &Launch,
    qemu_supports_hostmem: bool,
    host_swap_mb: u64,
) -> MemoryBudget {
    let host_ram_mb = crate::telemetry::host_total_memory_bytes() / (1024 * 1024);
    let env_override = dev_env(HOSTMEM_ENV);
    let explicit = (launch.hostmem_mb > 0).then_some(launch.hostmem_mb);
    budget_for_launch_with_override(
        &launch.kind,
        qemu_supports_hostmem,
        launch.memory_mb,
        host_swap_mb,
        explicit,
        host_ram_mb,
        env_override.as_deref(),
    )
}

/// The firmware file (QEMU's `-fw_cfg`) a Linux guest reads its way to the GPU from. The Linux
/// driver package's `graphics-from-mac` writes it into `/etc/guesthouse/graphics.conf` before the
/// desktop starts. It is always `GRAPHICS_KOSM`, so a guest with an older package, which offered
/// a choice, takes Kosmodrom too.
pub const GRAPHICS_FILE: &str = "opt/com.ruxn.guesthouse/graphics";
/// What a Linux guest is told in `GRAPHICS_FILE`.
pub const GRAPHICS_KOSM: &str = "kosm";

/// Why this start cannot make Kosmodrom's device, if it cannot: QEMU's `pvg-fwd` has to know
/// `kosm-only`, and the graphics process needs its Kosmodrom, which is a dylib beside it.
pub fn kosm_cannot_start(qemu_knows: bool, host: &Path) -> Option<String> {
    if !qemu_knows {
        return Some("this QEMU's pvg-fwd does not know kosm-only".into());
    }
    let dylib = host.parent().map(|folder| folder.join(KOSM_DYLIB));
    if !dylib.is_some_and(|dylib| dylib.is_file()) {
        return Some(format!("there is no {KOSM_DYLIB} beside {}", host.display()));
    }
    None
}

/// Run-folder filename of the QMP input socket (`<run_dir>/input.sock`).
pub const INPUT_SOCKET_FILE: &str = "input.sock";
/// Run-folder filename of the Kosm-Input shared-memory binary ring (`<run_dir>/input.ring`).
pub const INPUT_RING_FILE: &str = "input.ring";
/// Run-folder filename of the Kosm-Input wake FIFO (`<run_dir>/input.wake`).
pub const INPUT_WAKE_FILE: &str = "input.wake";
/// Opt-out environment variable for Linux VirtIO + binary shared-memory input (`0` disables).
pub const KOSM_INPUT_ENV: &str = "GUESTHOUSE_KOSM_INPUT";
/// VirtIO input devices attached to Linux guests when Kosm-Input is enabled (no 8 ms USB polling cap).
pub const VIRTIO_KEYBOARD: &str = "virtio-keyboard-pci,id=kosm-kbd";
pub const VIRTIO_MOUSE: &str = "virtio-mouse-pci,id=kosm-mouse";
pub const VIRTIO_TABLET: &str = "virtio-tablet-pci,id=kosm-tablet";

/// Resolves whether a machine of `kind` should use Kosm-Input (`virtio-input-pci` + binary shm
/// ring) given QEMU support. Enabled by default for Linux when QEMU supports it; opt-out via
/// `GUESTHOUSE_KOSM_INPUT=0`. Always `false` for non-Linux machines (including Windows).
pub fn kosm_input_for(kind: &str, qemu_supports: bool) -> bool {
    kosm_input_with_override(kind, qemu_supports, dev_env(KOSM_INPUT_ENV).as_deref())
}

pub(super) fn kosm_input_with_override(kind: &str, qemu_supports: bool, env_override: Option<&str>) -> bool {
    if kind != LINUX || !qemu_supports {
        return false;
    }
    !matches!(
        env_override.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// Opt-out environment variable for Kosm-Bus Profil B (`00:10.0` + `00:10.1`, `0` disables).
pub const KOSM_BUS_ENV: &str = "GUESTHOUSE_KOSM_BUS";
/// Profil B multi-function PCI addresses: `pvg-fwd` on function 0, `kosm-bus-pci` on function 1.
pub const KOSM_BUS_GPU_ADDR: &str = "0x10.0";
pub const KOSM_BUS_HUB_ADDR: &str = "0x10.1";
/// Default Kosm-Bus services enabled for Linux guests (`+`-delimited to avoid QemuOpts comma splits).
pub const KOSM_BUS_DEFAULT_SERVICES: &str = "input+stream";

/// Resolves whether a machine of `kind` should attach the Kosm-Bus Profil B PCIe hub
/// (`00:10.0` `pvg-fwd` + `00:10.1` `kosm-bus-pci`). Enabled by default for Linux when QEMU
/// supports `kosm-bus-pci`; opt-out via `GUESTHOUSE_KOSM_BUS=0`. Always `false` for non-Linux.
pub fn kosm_bus_for(kind: &str, available: bool) -> bool {
    kosm_bus_with_override(kind, available, dev_env(KOSM_BUS_ENV).as_deref())
}

pub(super) fn kosm_bus_with_override(kind: &str, available: bool, env_override: Option<&str>) -> bool {
    if kind != LINUX || !available {
        return false;
    }
    !matches!(
        env_override.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// Environment variable selecting active Kosm-Bus services (default: `input+stream`).
pub const KOSM_BUS_SERVICES_ENV: &str = "GUESTHOUSE_KOSM_BUS_SERVICES";
/// Default Kosm-Bus Net/Audio parameters passed to `kosm-bus-pci`.
pub const KOSM_BUS_DEFAULT_NET_MTU: u32 = 32_768;
pub const KOSM_BUS_DEFAULT_NET_QUEUES: u16 = 2;
pub const KOSM_BUS_DEFAULT_AUDIO_RATE: u32 = 48_000;
pub const KOSM_BUS_DEFAULT_AUDIO_CHANNELS: u16 = 2;
pub const KOSM_BUS_DEFAULT_AUDIO_VOLUME: u8 = 204;

/// Active Kosm-Bus services for Profil B (`kosm-bus-pci`). Defaults to `input+stream` so
/// existing Linux images without `kosm_{fs,net,audio}.ko` remain unaffected unless
/// `GUESTHOUSE_KOSM_BUS_SERVICES` opts into additional services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KosmBusServices {
    pub input: bool,
    pub stream: bool,
    pub fs: bool,
    pub net: bool,
    pub audio: bool,
}

impl Default for KosmBusServices {
    fn default() -> Self {
        Self { input: true, stream: true, fs: false, net: false, audio: false }
    }
}

/// Resolves the requested Kosm-Bus services from `GUESTHOUSE_KOSM_BUS_SERVICES`,
/// defaulting to `input+stream`.
pub fn kosm_bus_services() -> KosmBusServices {
    kosm_bus_services_with_override(dev_env(KOSM_BUS_SERVICES_ENV).as_deref())
}

pub(crate) fn kosm_bus_services_with_override(env_override: Option<&str>) -> KosmBusServices {
    let Some(raw) = env_override.map(str::trim).filter(|s| !s.is_empty()) else {
        return KosmBusServices::default();
    };
    let mut svc = KosmBusServices { input: false, stream: false, fs: false, net: false, audio: false };
    let mut any = false;
    for tok in raw.split(['+', ':', '|', ',', ' ', '\t']) {
        match tok.trim().to_ascii_lowercase().as_str() {
            "" => {}
            "input" => {
                svc.input = true;
                any = true;
            }
            "stream" => {
                svc.stream = true;
                any = true;
            }
            "fs" => {
                svc.fs = true;
                any = true;
            }
            "net" => {
                svc.net = true;
                any = true;
            }
            "audio" => {
                svc.audio = true;
                any = true;
            }
            _ => {}
        }
    }
    if any { svc } else { KosmBusServices::default() }
}
