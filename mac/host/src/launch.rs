// SPDX-License-Identifier: GPL-2.0-or-later
//! What starting a machine runs: the command lines of QEMU and of `guesthouse-pvg-host`, the
//! graphics process. Paths here are absolute, so nothing depends on where the agent was started.
//! Lines of the lab's run.sh that are only for debugging (the `-trace` options) are left out.
//!
//! Every machine has one graphics device, Kosmodrom's. It runs in `guesthouse-pvg-host`, a process
//! of its own, and QEMU forwards to it through `pvg-fwd` over shared guest memory
//! (`forwarding_device`). `host_args` is the process's command line and `qemu_args` is QEMU's.
//!
//! A Linux machine (`kind` `linux`) gets more: QEMU's user-mode network with a virtio card, which
//! its packages come over; its clock in UTC, as Linux keeps it; the scale its desktop should draw
//! at, as a firmware file the guest reads (`SCALE_FILE`); and its way to the GPU, always Kosmodrom
//! (`GRAPHICS_FILE`). A Windows machine's line is run.sh's, plus the relative mouse that both kinds
//! have beside the tablet, for games (`RELATIVE_MOUSE`). Both get a sound card (`SOUND_CARD`) and
//! the clipboard's port last. A Linux machine whose `machine.json` asks for it runs its processors
//! in x86's memory ordering (`Launch::tso`), and is told so (`TSO_FILE`). One whose `machine.json`
//! says `"memory_give_back": true` gets a balloon that reports the guest's free memory
//! (`BALLOON_DEVICE`), after every other device.
//!
//! Keys older versions wrote to `machine.json` for a choice of graphics device (`graphics`,
//! `graphics_device`, `default_graphics_device`, `guest_graphics`, `option_rom`) are ignored.

use crate::extra_disks::DiskController;
use guesthouse_basics::text::qemu_value;
use std::path::{Path, PathBuf};

/// The modes the device offers when a machine names none, as in run.sh.
pub const DEFAULT_MODES: [&str; 4] = ["640x480@60", "1024x768@60", "1280x800@60", "1920x1080@60"];

/// The `kind` in `machine.json` that gets a network and a scale.
pub const LINUX: &str = "linux";
/// The `kind` of a machine the app made for Windows.
pub const WINDOWS: &str = "windows";

/// A Linux machine's network card, on QEMU's user-mode network. With no option ROM: the
/// firmware has no use for booting from the network, and QEMU then needs no `efi-virtio.rom`
/// from its data folder, which a QEMU copied out of its build folder does not find.
pub const NETWORK_DEVICE: &str = "virtio-net-pci,netdev=net,romfile=";
/// QEMU's own NAT, with the Mac's loopback out of the guest's reach: 10.0.2.2 leads to no service on
/// it. `host-loopback=off` is in qemu/mac/patches/0007-host-loopback.patch.
pub const NETWORK: &str = "user,id=net,host-loopback=off";

/// The firmware file (QEMU's `-fw_cfg`) a Linux guest reads its scale from: `1` or `2`.
pub const SCALE_FILE: &str = "opt/com.ruxn.guesthouse/scale";

/// The firmware file a Linux guest reads its keyboard's layout from, as XKB names it: the layout,
/// and the variant after a space (`de`, `ch fr`). Only when the Mac's is known.
pub const KEYBOARD_FILE: &str = "opt/com.ruxn.guesthouse/keyboard";
/// QEMU's own pid file in the run folder (`-pidfile`). QEMU removes it on its way out, so one left
/// behind by a QEMU that is gone tells it never got there: it crashed or was killed. That is how
/// an agent that found the machine running tells such an end from a guest powering off.
pub const QEMU_PID_FILE: &str = "qemu.pid";

/// The clipboard's port: a serial port of virtio's with this name, which the Mac has as a socket
/// in the run folder (`clipboard`). A Linux guest has it as `/dev/virtio-ports/NAME`, a Windows
/// guest with virtio-win's serial driver (`vioser`) as `\\.\Global\NAME`.
pub const PORTS_DEVICE: &str = "virtio-serial-pci,id=ports";
pub const CLIPBOARD_PORT: &str = crate::clipboard::PORT_NAME;
pub const GUEST_AGENT_PORT: &str = crate::guest_channel::PORT_NAME;
pub const VDEC_PORT: &str = "com.ruxn.guesthouse.vdec";

/// The firmware file a Linux guest reads its shared folder type and access mode from.
pub const SHARE_FILE: &str = "opt/com.ruxn.guesthouse/share";
/// Mount tag used for `virtio-9p-pci` in Linux guests.
pub const SHARE_MOUNT_TAG: &str = "guesthouse-share";
/// Relative to the machine's private run folder, the working directory of QEMU and the server.
pub const WEBDAV_SOCKET: &str = "share.sock";
/// The VirtIO-FS mount tag stays the same for both access modes.
pub const VIRTIOFS_TAG: &str = "guesthouse-fs";

/// The firmware file a Linux guest learns from that its processors run in x86's memory ordering:
/// `1`, there only when they do. Only then may the guest turn off the ordering FEX makes for x86
/// programs.
pub const TSO_FILE: &str = "opt/com.ruxn.guesthouse/tso";

/// A Linux machine's source of random numbers (QEMU's built-in backend reads the Mac's). Windows
/// has no driver for it on the Mac's install path.
pub const RNG_DEVICE: &str = "virtio-rng-pci,id=rng";

/// A Linux machine's balloon, when its `machine.json` asks for memory to be given back
/// (`Launch::memory_give_back`). The guest reports blocks of memory it has free (free page
/// reporting, 2 MiB blocks in Linux), and QEMU gives them back to the Mac
/// (qemu/mac/patches/0014-physmem-darwin-discard.patch). With deflate-on-oom the guest takes
/// back from the balloon what it needs before it runs out, so an inflated balloon never starves it.
pub const BALLOON_DEVICE: &str = "virtio-balloon-pci,id=balloon,free-page-reporting=on,deflate-on-oom=on";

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

/// Resolves the BAR 2 hostmem size in MiB for a machine of `kind` given whether QEMU supports
/// `hostmem-size=`. Always `0` for non-Linux machines (including Windows).
pub fn hostmem_mb_for(kind: &str, qemu_supports_hostmem: bool) -> u64 {
    hostmem_mb_with_override(kind, qemu_supports_hostmem, std::env::var(HOSTMEM_ENV).ok().as_deref())
}

fn parse_hostmem_override(env_override: Option<&str>) -> Option<u64> {
    match env_override?.trim().parse::<u64>().ok()? {
        0 => Some(0),
        mb if mb.is_power_of_two() && (256..=16384).contains(&mb) => Some(mb),
        _ => None,
    }
}

fn hostmem_mb_with_override(kind: &str, qemu_supports_hostmem: bool, env_override: Option<&str>) -> u64 {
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
    let env_override = std::env::var(HOSTMEM_ENV).ok();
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

/// QEMU's accelerator, and the same with every processor in the Mac's TSO mode, x86's ordering of
/// loads and stores (qemu/mac/patches/0013-hvf-tso.patch).
pub const ACCEL: &str = "hvf";
pub const ACCEL_TSO: &str = "hvf,tso=on";

/// A machine's second pointer, for games (Linux and Windows both have a stock driver for it): a game that holds the pointer reads how far it
/// moved, which the tablet cannot say. The window sends it motion while it has taken the pointer
/// (`input`), and the tablet has the pointer the rest of the time.
pub const RELATIVE_MOUSE: &str = "usb-mouse";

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
    kosm_input_with_override(kind, qemu_supports, std::env::var(KOSM_INPUT_ENV).ok().as_deref())
}

fn kosm_input_with_override(kind: &str, qemu_supports: bool, env_override: Option<&str>) -> bool {
    if kind != LINUX || !qemu_supports {
        return false;
    }
    !matches!(
        env_override.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// Whether a machine of this `kind` gets the clipboard's port: the guests there is a helper for.
/// A label of the person's own is a machine the app knows nothing of, and gets nothing.
pub fn has_clipboard_port(kind: &str) -> bool {
    kind == LINUX || kind == WINDOWS
}

/// A machine's sound card and what is plugged into it, as the Linux host gives a machine:
/// Intel's HD Audio with a line out and no input, so nothing ever asks for the Mac's microphone.
pub const SOUND_CARD: &str = "ich9-intel-hda";
pub const SOUND_OUTPUT: &str = "hda-output";

/// QEMU's sound through the Mac's own, for a QEMU built with it (`qemu/mac/build.sh`).
pub const SOUND_BACKEND: &str = "coreaudio";

/// The system's serial number in the firmware's tables while a Linux machine has its answers: what
/// cloud-init reads as "the seed is NoCloud's".
pub const NOCLOUD_SMBIOS: &str = "type=1,serial=ds=nocloud";

/// The scales a guest is started with: 2 for Sharp, 1 for Standard.
pub const SCALES: [u32; 2] = [1, 2];

/// The scale when the app says nothing: Sharp, as the app's own default is.
pub const DEFAULT_SCALE: u32 = 2;

/// The longest socket path macOS takes, less its ending nul.
pub const MAX_SOCKET_PATH: usize = 103;

/// An installer started by the firmware from a kernel QEMU hands it (`-kernel`), with the kernel
/// line the installer needs to run on its own. Ubuntu's installer asks before it writes the disk
/// unless its kernel line says `autoinstall`, and its own boot menu does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallerBoot {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    pub command_line: String,
}

/// How a host folder is exposed to the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareWay {
    /// With a capable QEMU and helper, forward every stream to one server in the run folder.
    WebDav { program: PathBuf, key: String, socket: bool, folders: Vec<crate::share::folders::Grant> },
    /// Linux guest: QEMU `virtio-9p-pci` + `-fsdev local`.
    Virtio9p { mount_tag: String },
    /// Linux guest, with a separate file helper next to QEMU.
    VirtioFs { project_files: bool, cache_ms: u32, iothread: bool },
}

/// Shared folder configuration attached to a VM launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolder {
    pub path: PathBuf,
    pub read_only: bool,
    pub quarantine: bool,
    pub way: ShareWay,
}

/// An extra raw disk image attached to a VM launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraDiskLaunch {
    pub path: PathBuf,
    pub read_only: bool,
    pub controller: DiskController,
}

/// What a guest flush asks of the Mac for each writable disk image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DiskFlush {
    /// Ask the drive to empty its write cache too (QEMU patch 0022).
    Full,
    /// QEMU's usual host sync. Keep existing machines on the same path.
    #[default]
    Fsync,
    /// Ignore guest flushes. A crash can corrupt the image.
    None,
}

impl DiskFlush {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Fsync => "fsync",
            Self::None => "none",
        }
    }

    fn drive_option(self) -> &'static str {
        match self {
            Self::Full => ",file.full-fsync=on",
            Self::Fsync => "",
            Self::None => ",cache.no-flush=on",
        }
    }
}

/// Everything the command line is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// `machine.json`'s `kind`: `windows`, `linux`, or a label of the person's own.
    pub kind: String,
    /// The scale a Linux guest draws its desktop at, from the app's Sharp or Standard when it
    /// starts the machine (`SCALES`). Not passed to other guests.
    pub scale: u32,
    /// The Mac's keyboard layout for a Linux guest, as XKB names it (`KEYBOARD_FILE`), when it is
    /// known: set when the machine starts. Not passed to other guests.
    pub keyboard: Option<String>,
    /// Whether the QEMU that runs a machine can play on the Mac (`SOUND_BACKEND`), which
    /// the agent asks it when the machine starts. The guest has its sound card either way; with
    /// a QEMU that cannot play, what it plays goes nowhere.
    pub sound: bool,
    /// The person's switch for the machine's sound (`sound` in `machine.json`, on unless turned
    /// off, as on the Linux host). Off, the card is still there and plays into nothing, as with a
    /// QEMU that cannot play.
    pub sound_on: bool,
    /// Whether a Linux machine's processors run in x86's memory ordering (`ACCEL_TSO`), from
    /// `machine.json`'s `tso`; the agent turns it off again when its QEMU does not know the option.
    /// Not passed to other guests.
    pub tso: bool,
    /// The agent checks that QEMU knows the user network MTU before enabling it.
    pub large_mtu: bool,
    /// Whether a Linux machine gets the balloon (`BALLOON_DEVICE`) that gives the memory its guest
    /// has free back to the Mac, from `machine.json`'s `memory_give_back`. Not passed to other
    /// guests.
    pub memory_give_back: bool,
    /// Paravirtual host-swap size in MiB for a Linux machine (`ram-swap` block device), from
    /// `machine.json`'s `host_swap_mb` or `GUESTHOUSE_HOST_SWAP_MB`. Always `0` for non-Linux.
    pub host_swap_mb: u64,
    /// Whether a Linux machine uses Kosm-Input (`virtio-keyboard-pci`, `virtio-mouse-pci`,
    /// `virtio-tablet-pci`, and `-object guesthouse-input-ring`). Always `false` for non-Linux.
    pub kosm_input: bool,
    /// Kosmodrom's option ROM (`KOSM_ROM_FILE`), where there is one.
    pub kosm_rom: Option<PathBuf>,
    /// Size in MiB of Kosmodrom's BAR 2 shared hostmem aperture for Linux machines (`0` disables
    /// it; never emitted for Windows).
    pub hostmem_mb: u64,
    pub cores: u32,
    pub memory_mb: u64,
    pub disk: PathBuf,
    pub disk_flush: DiskFlush,
    /// Use `virtio-blk-pci` + dedicated IOThread (`sys-io`) for a Linux machine's main boot disk.
    pub system_disk_virtio: bool,
    pub firmware_code: PathBuf,
    pub firmware_vars: PathBuf,
    pub stick: Option<PathBuf>,
    /// Linux installed from a custom ISO, with an interactive serial console.
    pub manual_linux: bool,
    /// An installer disc to boot from, while a machine is being installed.
    pub installer: Option<PathBuf>,
    /// The user's removable CD. Never a setup disc and never first in the boot order.
    pub disc: Option<PathBuf>,
    /// The answers the installer reads, on a disc of their own.
    pub answer_disc: Option<PathBuf>,
    /// The installer's kernel, when the installer disc is not to be booted by its own menu.
    pub installer_boot: Option<InstallerBoot>,
    pub modes: Vec<String>,
    /// The bootstrap name the device publishes its frames under.
    pub frame_name: String,
    /// The machine's run folder: sockets, the log and the pid file.
    pub run_dir: PathBuf,
    /// The QMP socket the agent controls the machine through.
    pub control_socket: PathBuf,
    /// The QMP socket the app's input goes to.
    pub input_socket: PathBuf,
    /// A QMP socket for the screen sharing process. A QMP socket takes one client at a time, so
    /// it cannot be the app's input socket: viewing from another device would lock the app's
    /// own window out of the keyboard, or the other way round.
    pub remote_socket: PathBuf,
    /// The clipboard's port of a Linux or Windows machine, as a socket the app's window connects to.
    pub clipboard_socket: PathBuf,
    /// The guest agent's virtio-serial port of a Linux or Windows machine (`run_dir/agent.sock`).
    pub guest_agent_socket: PathBuf,
    /// Dedicated, private connection to the interactive Windows session, when enabled.
    pub app_windows_socket: Option<PathBuf>,
    /// Where QEMU's `pvg-fwd` finds the graphics process, and the socket that
    /// process is controlled and asked its `status` through.
    pub host_socket: PathBuf,
    pub host_control: PathBuf,
    /// Shared folder exposed to the guest for this run, if configured.
    pub shared_folder: Option<SharedFolder>,
    /// Extra virtual disks attached after the main system disk.
    pub extra_disks: Vec<ExtraDiskLaunch>,
    /// Networking mode, port forwards, and optional custom MAC.
    pub network: crate::network::NetworkSettings,
    /// Persistent `swtpm` state directory inside the machine folder, when vTPM 2.0 is enabled.
    pub tpm_state: Option<PathBuf>,
    /// Unix socket for QEMU <-> `swtpm`, inside `run_dir`.
    pub tpm_socket: Option<PathBuf>,
    /// Whether to boot using Secure Boot firmware (`edk2-aarch64-secure-code.fd`).
    pub secure_boot: bool,
}

/// Why a socket cannot live at one of `sockets`, if one is too long for a socket address.
pub fn socket_problem(sockets: &[&Path]) -> Option<String> {
    sockets.iter().find(|socket| socket.as_os_str().len() > MAX_SOCKET_PATH).map(|socket| {
        format!("{} is too long for a socket; give the machine's folder a shorter name", socket.display())
    })
}

impl Launch {
    /// Every file of the Mac this start hands to QEMU for the guest to read, write or run:
    /// disks, discs, firmware and an installer's kernel. A new field that names one belongs here,
    /// since importing a machine checks this list (`carry::import`).
    pub fn host_files(&self) -> Vec<&Path> {
        let mut files = vec![self.disk.as_path(), &self.firmware_code, &self.firmware_vars];
        files.extend(
            [&self.stick, &self.installer, &self.disc, &self.answer_disc, &self.kosm_rom]
                .into_iter()
                .flatten()
                .map(PathBuf::as_path),
        );
        if let Some(boot) = &self.installer_boot {
            files.extend([boot.kernel.as_path(), &boot.initrd]);
        }
        files.extend(self.extra_disks.iter().map(|disk| disk.path.as_path()));
        files
    }

    /// Why this cannot be started as it stands, if it cannot.
    pub fn problem(&self) -> Option<String> {
        let mut sockets = vec![&self.control_socket, &self.input_socket, &self.remote_socket];
        let serial = self.run_dir.join("serial.sock");
        if self.manual_linux {
            sockets.push(&serial);
            if let Some(iso) = &self.installer
                && !iso.is_file()
            {
                return Some(format!(
                    "The installer ISO {} is missing. Restore it or eject it in Storage.",
                    iso.display()
                ));
            }
        }
        if has_clipboard_port(&self.kind) {
            sockets.push(&self.clipboard_socket);
            sockets.push(&self.guest_agent_socket);
            if self.kind == WINDOWS {
                sockets.extend(self.app_windows_socket.iter());
            }
        }
        sockets.extend([&self.host_socket, &self.host_control]);
        if let Some(tpm_socket) = &self.tpm_socket {
            sockets.push(tpm_socket);
        }
        let sockets: Vec<&Path> = sockets.into_iter().map(PathBuf::as_path).collect();
        if let Some(problem) = socket_problem(&sockets) {
            return Some(problem);
        }
        if let Some(share) = &self.shared_folder {
            if !share.path.is_dir() {
                return Some(format!("the shared folder {} is not there", share.path.display()));
            }
            if matches!(share.way, ShareWay::VirtioFs { .. }) && self.kind != LINUX {
                return Some("VirtIO-FS requires a Linux guest.".into());
            }
            if let ShareWay::WebDav { program, key, .. } = &share.way {
                if self.network.mode != crate::network::NetworkMode::Nat {
                    return Some("Windows shared folders require NAT networking.".into());
                }
                if !program.is_file() {
                    return Some(format!("the share helper {} is not there", program.display()));
                }
                if !crate::share::is_valid_key(key) {
                    return Some("the shared folder key is not valid".into());
                }
            }
        }
        if let Some(mac) = self.network.mac.as_deref().filter(|s| !s.is_empty())
            && let Some(problem) = crate::network::mac_problem(mac)
        {
            return Some(problem);
        }
        if self.network.mode == crate::network::NetworkMode::Bridged {
            match self.network.bridge_interface.as_deref().filter(|s| !s.is_empty()) {
                None => return Some("bridged networking needs a host interface".into()),
                Some(iface) => {
                    if let Some(problem) = crate::network::interface_name_problem(iface) {
                        return Some(problem);
                    }
                }
            }
        }
        for (what, file) in [
            ("disk image", &self.disk),
            ("firmware code", &self.firmware_code),
            ("firmware variables", &self.firmware_vars),
        ] {
            if !file.exists() {
                return Some(format!("the {what} {} is not there", file.display()));
            }
        }
        if let Some(path) = &self.disc
            && !path.is_file()
        {
            return Some(format!(
                "ISO not found: {}. Eject it in Storage or choose another.",
                path.display()
            ));
        }
        for (idx, disk) in self.extra_disks.iter().enumerate() {
            if self.kind != LINUX && disk.controller != DiskController::Nvme {
                return Some(format!("Extra disk {} requires a Linux guest for VirtIO block.", idx + 1));
            }
            if !disk.path.is_file() {
                return Some(format!("extra disk {} is not there: {}", idx + 1, disk.path.display()));
            }
        }
        None
    }
}

/// The arguments for QEMU, in run.sh's order.
pub fn qemu_args(launch: &Launch) -> Vec<String> {
    let mut args = Vec::new();
    let mut add = |items: &[&str]| args.extend(items.iter().map(|item| item.to_string()));
    let path = |path: &Path| path.display().to_string();
    // A path inside one of QEMU's `key=value,...` options, where a comma would end it.
    let value = |path: &Path| qemu_value(&path.display().to_string());

    // Shared guest memory, which the graphics process maps too. run.sh puts these first, before
    // its own plain `-M virt`, which QEMU merges with this one.
    add(&["-M", "virt,memory-backend=ram"]);
    add(&["-object", &format!("memory-backend-shm,id=ram,size={}M", launch.memory_mb)]);
    // Only a Linux machine has its scale as a file for the guest to read, and its processors in
    // x86's ordering when it asks.
    let linux = launch.kind == LINUX;
    let tso = linux && launch.tso;
    add(&["-M", "virt", "-accel", if tso { ACCEL_TSO } else { ACCEL }, "-cpu", "host"]);
    add(&["-m", &launch.memory_mb.to_string()]);
    add(&["-smp", &launch.cores.to_string()]);
    add(&["-drive", &format!("if=pflash,format=raw,readonly=on,file={}", value(&launch.firmware_code))]);
    add(&["-drive", &format!("if=pflash,format=raw,file={}", value(&launch.firmware_vars))]);
    add(&["-display", "none"]);
    add(&["-qmp", &format!("unix:{},server,nowait", value(&launch.control_socket))]);
    if launch.manual_linux {
        // Some installers start only a serial console. Do not record interactive sessions.
        let serial = value(&launch.run_dir.join("serial.sock"));
        add(&[
            "-chardev",
            &format!("socket,id=console,path={serial},server=on,wait=off"),
            "-serial",
            "chardev:console",
        ]);
    } else {
        // QEMU takes all after `file:` as the path, commas too.
        add(&["-serial", &format!("file:{}", path(&launch.run_dir.join("serial.log")))]);
    }
    add(&["-pidfile", &path(&launch.run_dir.join(QEMU_PID_FILE))]);
    // Networking: user-mode NAT with host loopback disabled by default, vmnet bridged, or disabled.
    let linux = launch.kind == LINUX;
    let mut nic_device = NETWORK_DEVICE.to_string();
    if let Some(mac) = launch.network.mac.as_deref().filter(|s| !s.is_empty()) {
        nic_device += &format!(",mac={}", qemu_value(mac));
    }
    match launch.network.mode {
        crate::network::NetworkMode::None => add(&["-nic", "none"]),
        crate::network::NetworkMode::Nat => {
            let mut net = NETWORK.to_string();
            if linux && launch.large_mtu {
                // Slirp terminates TCP on the Mac. Only the guest link uses this MTU.
                const MTU: u16 = 32768;
                net += &format!(",mtu={MTU}");
                nic_device += &format!(",host_mtu={MTU}");
            }
            for fwd in &launch.network.forwards {
                net += &format!(",hostfwd={}:127.0.0.1:{}-:{}", fwd.protocol.name(), fwd.host, fwd.guest);
            }
            if let Some(SharedFolder { way: ShareWay::WebDav { program, socket, .. }, .. }) =
                &launch.shared_folder
            {
                let target = if *socket {
                    format!("unix-connect:{WEBDAV_SOCKET}")
                } else {
                    let quoted = guesthouse_basics::text::shell_quote(&program.to_string_lossy());
                    format!("cmd:{}", qemu_value(&quoted))
                };
                net += &format!(",guestfwd=tcp:{}:80-{target}", guesthouse_share_core::SHARE_ADDRESS);
            }
            add(&["-netdev", &net, "-device", &nic_device]);
        }
        crate::network::NetworkMode::Bridged => {
            let iface = launch.network.bridge_interface.as_deref().unwrap_or("");
            let net = format!("vmnet-bridged,id=net,ifname={}", qemu_value(iface));
            add(&["-netdev", &net, "-device", &nic_device]);
        }
    }
    // Windows keeps the clock in local time, Linux in UTC.
    add(&["-rtc", if linux { "base=utc" } else { "base=localtime" }]);
    if linux {
        add(&["-fw_cfg", &format!("name={SCALE_FILE},string={}", launch.scale)]);
        if let Some(keyboard) = &launch.keyboard {
            add(&["-fw_cfg", &format!("name={KEYBOARD_FILE},string={}", qemu_value(keyboard))]);
        }
        if tso {
            add(&["-fw_cfg", &format!("name={TSO_FILE},string=1")]);
        }
        add(&["-fw_cfg", &format!("name={GRAPHICS_FILE},string={GRAPHICS_KOSM}")]);
        if let Some(SharedFolder { way: ShareWay::Virtio9p { mount_tag }, .. }) = &launch.shared_folder {
            add(&["-fw_cfg", &format!("name={SHARE_FILE},string={}", qemu_value(mount_tag))]);
        } else if let Some(SharedFolder {
            way: ShareWay::VirtioFs { project_files, cache_ms, iothread },
            path,
            read_only,
            quarantine,
        }) = &launch.shared_folder
        {
            let (mode, writable) = if *read_only { ("", "") } else { ("-rw", ",writable=on") };
            let mark = if *quarantine && !*read_only { ",quarantine=on" } else { "" };
            let project = if *project_files { ",project=on" } else { "" };
            let cache = if *cache_ms == 0 { String::new() } else { format!(",cache-ms={cache_ms}") };
            let thread = if *iothread {
                add(&["-object", "iothread,id=fs-io,poll-max-ns=0"]);
                ",iothread=fs-io"
            } else {
                ""
            };
            add(&["-fw_cfg", &format!("name={SHARE_FILE},string={VIRTIOFS_TAG}{mode}")]);
            add(&[
                "-device",
                &format!(
                    "guesthouse-fs-pci,id=share,path={}{writable}{project}{mark}{cache}{thread}",
                    value(path)
                ),
            ]);
        }
    }
    if linux && launch.kosm_input {
        // Keep usb-kbd on xhci for UEFI boot menu; Linux pointers run over VirtIO-input + shm ring.
        add(&["-device", "qemu-xhci,id=xhci", "-device", "usb-kbd"]);
    } else {
        add(&["-device", "qemu-xhci,id=xhci", "-device", "usb-kbd", "-device", "usb-tablet"]);
        add(&["-device", RELATIVE_MOUSE]);
    }
    // The card is there whether or not this QEMU can play, so a machine's devices do not
    // change with the QEMU it is started by.
    let (backend, id) = if launch.sound { (SOUND_BACKEND, "sound") } else { ("none", "silent") };
    add(&["-audiodev", &format!("{backend},id={id}")]);
    add(&["-device", SOUND_CARD, "-device", &format!("{SOUND_OUTPUT},audiodev={id}")]);
    let flush = launch.disk_flush.drive_option();
    add(&["-drive", &format!("if=none,id=hd,format=raw,file={},discard=unmap{flush}", value(&launch.disk))]);
    if linux && launch.system_disk_virtio {
        let queues = launch.cores.clamp(1, 4);
        add(&["-object", "iothread,id=sys-io,poll-max-ns=0"]);
        add(&[
            "-device",
            &format!(
                "virtio-blk-pci,id=sys-blk,drive=hd,serial=win0,bootindex=1,num-queues={queues},iothread=sys-io"
            ),
        ]);
    } else {
        add(&["-device", "nvme,drive=hd,serial=win0,bootindex=1"]);
    }
    // No ramfb: the firmware and the guest draw into Kosmodrom's device's own framebuffer.
    // The installer boots first, as run.sh's WIN_ISO does; the answers are a second disc.
    if let Some(installer) = &launch.installer {
        add(&[
            "-drive",
            &format!("if=none,id=cd,format=raw,media=cdrom,readonly=on,file={}", value(installer)),
        ]);
        add(&["-device", "usb-storage,drive=cd,bootindex=0"]);
    }
    if let Some(disc) = &launch.disc {
        add(&[
            "-drive",
            &format!("if=none,id=iso,format=raw,media=cdrom,readonly=on,file={}", value(disc)),
            "-device",
            "usb-bot,id=disc-usb,bus=xhci.0",
            "-device",
            "scsi-cd,id=disc,bus=disc-usb.0,lun=0,drive=iso",
        ]);
    }
    // The firmware starts a kernel it is handed before it looks at any disk.
    if let Some(boot) = &launch.installer_boot {
        add(&["-kernel", &path(&boot.kernel), "-initrd", &path(&boot.initrd)]);
        add(&["-append", &boot.command_line]);
    }
    if let Some(answers) = &launch.answer_disc {
        add(&[
            "-drive",
            &format!("if=none,id=answers,format=raw,media=cdrom,readonly=on,file={}", value(answers)),
        ]);
        add(&["-device", "usb-storage,drive=answers"]);
        // A Linux guest's cloud-init decides early in the start whether it has a seed, before a
        // USB disc is there, and turns itself off when it finds none (Debian's cloud image does).
        // The firmware's serial number says it is NoCloud's; cloud-init then finds the disc.
        if linux && !launch.manual_linux {
            add(&["-smbios", NOCLOUD_SMBIOS]);
        }
    }
    if let Some(stick) = &launch.stick {
        add(&["-drive", &format!("if=none,id=stick,format=raw,file={}{flush}", value(stick))]);
        add(&["-device", "usb-storage,drive=stick,removable=on"]);
    }
    add(&["-qmp", &format!("unix:{},server,nowait", value(&launch.input_socket))]);
    // Always there, so the screen can be shared with a machine that is already running. With
    // nobody connected it costs nothing.
    add(&["-qmp", &format!("unix:{},server,nowait", value(&launch.remote_socket))]);
    add(&["-device", &forwarding_device(launch)]);
    // Last, so that every device a machine had before this keeps its place on the bus: Windows
    // ties a device's drivers and settings to the slot it found it in.
    if has_clipboard_port(&launch.kind) {
        add(&["-device", PORTS_DEVICE]);
        let socket = value(&launch.clipboard_socket);
        add(&["-chardev", &format!("socket,id=clipboard,path={socket},server=on,wait=off")]);
        add(&["-device", &format!("virtserialport,chardev=clipboard,name={CLIPBOARD_PORT}")]);
        let agent_socket = value(&launch.guest_agent_socket);
        add(&["-chardev", &format!("socket,id=guestagent,path={agent_socket},server=on,wait=off")]);
        add(&["-device", &format!("virtserialport,chardev=guestagent,name={GUEST_AGENT_PORT}")]);
        let vdec_socket = value(&launch.run_dir.join("vdec.sock"));
        add(&["-chardev", &format!("socket,id=vdec,path={vdec_socket},server=on,wait=off")]);
        add(&["-device", &format!("virtserialport,chardev=vdec,name={VDEC_PORT}")]);
        if launch.kind == WINDOWS
            && let Some(path) = &launch.app_windows_socket
        {
            add(&["-chardev", &format!("socket,id=apps,path={},server=on,wait=off", value(path))]);
            add(&["-device", "virtserialport,chardev=apps,name=com.ruxn.guesthouse.apps"]);
        }
    }
    if let Some(SharedFolder {
        path: share_path,
        read_only,
        quarantine,
        way: ShareWay::Virtio9p { mount_tag },
    }) = &launch.shared_folder
    {
        // Keep the existing 9p tag and mount. Guest ownership, modes and symlink types belong
        // in user.virtfs.* attributes, never in the Mac file's mode or owner.
        let model = if *quarantine && !*read_only { "mapped-xattr-quarantine" } else { "mapped-xattr" };
        let mut fsdev =
            format!("local,id=share,path={},security_model={model},fmode=0600,dmode=0700", value(share_path));
        if *read_only {
            fsdev += ",readonly=on";
        }
        add(&["-fsdev", &fsdev]);
        add(&["-device", &format!("virtio-9p-pci,fsdev=share,mount_tag={}", qemu_value(mount_tag))]);
    }
    // Share a single non-polling IOThread among the disks that explicitly request it.
    if linux && launch.extra_disks.iter().any(|d| d.controller == DiskController::VirtioBlkIoThread) {
        add(&["-object", "iothread,id=extra-io,poll-max-ns=0"]);
    }
    for (idx, disk) in launch.extra_disks.iter().enumerate() {
        let drive_id = format!("extra{}", idx + 1);
        let mut drive = format!("if=none,id={drive_id},format=raw,file={},discard=unmap", value(&disk.path));
        if disk.read_only {
            drive += ",readonly=on";
        } else {
            drive += flush;
        }
        add(&["-drive", &drive]);
        let device = if linux && disk.controller != DiskController::Nvme {
            let queues = launch.cores.clamp(1, 4);
            let thread =
                if disk.controller == DiskController::VirtioBlkIoThread { ",iothread=extra-io" } else { "" };
            format!(
                "virtio-blk-pci,id={drive_id}-blk,drive={drive_id},serial={drive_id},num-queues={queues}{thread}"
            )
        } else {
            format!("nvme,drive={drive_id},serial={drive_id}")
        };
        add(&["-device", &device]);
    }
    if let Some(tpm_socket) = &launch.tpm_socket {
        let sock = value(tpm_socket);
        add(&[
            "-chardev",
            &format!("socket,id=tpm,path={sock}"),
            "-tpmdev",
            "emulator,id=tpm0,chardev=tpm",
            "-device",
            "tpm-tis-device,tpmdev=tpm0",
        ]);
    }
    // The Mac's random numbers for a Linux guest's pool: the firmware passes no seed and
    // Hypervisor.framework shows the guest no RNDR, so without it the kernel seeds itself from
    // timing alone. After the devices a guest names by slot, before the balloon.
    if linux {
        add(&["-device", RNG_DEVICE]);
    }
    // After every other device, so that turning it on moves none of them on the bus: a Linux
    // guest names its network card by its slot.
    if linux && launch.memory_give_back {
        add(&["-device", BALLOON_DEVICE]);
    }
    // The firmware needs the USB disc to boot. Windows Setup copies from the much faster SATA
    // disc. Its temporary PCI controller must follow the permanent devices: Windows remembers
    // the display topology by device instance, which changes if the GPU moves to another slot.
    if !linux && let Some(installer) = &launch.installer {
        add(&[
            "-drive",
            &format!("if=none,id=cd-sata,format=raw,media=cdrom,readonly=on,file={}", value(installer)),
        ]);
        add(&["-device", "ich9-ahci,id=sata", "-device", "ide-cd,drive=cd-sata,bus=sata.0"]);
    }
    // Paravirtual host-swap for Linux: appended last, after BALLOON_DEVICE, so every existing PCI
    // slot stays unchanged.
    if linux && launch.host_swap_mb > 0 {
        let bytes = launch.host_swap_mb.saturating_mul(1024 * 1024);
        let queues = launch.cores.clamp(1, 4);
        add(&[
            "-object",
            "iothread,id=hswap-io,poll-max-ns=0",
            "-blockdev",
            &format!("driver=ram-swap,node-name=hswap,size={bytes},discard=unmap"),
            "-device",
            &format!(
                "virtio-blk-pci,id=hswap-blk,drive=hswap,serial=guesthouse-swap,num-queues={queues},iothread=hswap-io,logical_block_size=4096,physical_block_size=16384,discard_granularity=4096,write-cache=off"
            ),
        ]);
    }
    // Kosm-Input for Linux: appended at the very end so no existing PCI slot shifts.
    if linux && launch.kosm_input {
        let ring = value(&launch.run_dir.join(INPUT_RING_FILE));
        add(&[
            "-device",
            VIRTIO_KEYBOARD,
            "-device",
            VIRTIO_MOUSE,
            "-device",
            VIRTIO_TABLET,
            "-object",
            &format!("guesthouse-input-ring,id=kosm-input,path={ring}"),
        ]);
    }
    args
}

/// Only legacy command forwarding requires handing the folder and key to QEMU.
pub fn qemu_env(launch: &Launch) -> Vec<(&'static str, String)> {
    match &launch.shared_folder {
        Some(share @ SharedFolder { way: ShareWay::WebDav { socket: false, key, .. }, .. }) => {
            share_env(share, key, &launch.run_dir)
        }
        _ => Vec::new(),
    }
}

pub(crate) fn share_env(share: &SharedFolder, key: &str, run_dir: &Path) -> Vec<(&'static str, String)> {
    let access = if share.read_only {
        guesthouse_share_core::Access::ReadOnly
    } else {
        guesthouse_share_core::Access::ReadWrite
    };
    let mut policy = access.word().to_owned();
    if share.quarantine {
        policy.push_str("-quarantine");
    }
    let mut env = crate::environment::share(&share.path, key, &policy);
    env.push((
        "SHARE_DRIVE_STATUS",
        run_dir.join(guesthouse_share_core::drive::STATUS).display().to_string(),
    ));
    env
}

/// Rewrites each `WxH@R` entry in `modes` to advertise `refresh_hz` (clamped to `1..=240`),
/// preserving any string that does not contain `@`.
pub fn modes_at_refresh(modes: &[String], refresh_hz: u16) -> Vec<String> {
    let hz = crate::screen_size::clamp_refresh_hz(u32::from(refresh_hz));
    modes
        .iter()
        .map(|mode| match mode.split_once('@') {
            Some((size, _)) => format!("{size}@{hz}"),
            None => mode.clone(),
        })
        .collect()
}

/// The arguments for `guesthouse-pvg-host`. The picture goes to the app through the frames it
/// publishes under the machine's name.
pub fn host_args(launch: &Launch) -> Vec<String> {
    vec![
        "--socket".into(),
        launch.host_socket.display().to_string(),
        "--control".into(),
        launch.host_control.display().to_string(),
        "--frames".into(),
        launch.frame_name.clone(),
        "--modes".into(),
        launch.modes.join(","),
    ]
}

/// QEMU's end of the graphics device: it forwards the device's registers and interrupts to the
/// graphics process, whose socket it names, and makes the device Kosmodrom's (`kosm-only`). The
/// firmware's picture comes from the device's own option ROM; without one the start is dark until
/// the guest's driver is up.
fn forwarding_device(launch: &Launch) -> String {
    let value = |path: &Path| qemu_value(&path.display().to_string());
    let mut device = format!("pvg-fwd,id=pvg,socket={},kosm-only=on", value(&launch.host_socket));
    if let Some(rom) = &launch.kosm_rom {
        device += &format!(",romfile={}", value(rom));
    }
    if launch.kind == LINUX && launch.hostmem_mb > 0 {
        device += &format!(",hostmem-size={}M", launch.hostmem_mb);
    }
    device
}

#[cfg(test)]
#[path = "launch/tests.rs"]
mod tests;
