// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! CLI argument parser and usage help text for `guesthouse-vmm`.

use std::net::Ipv4Addr;
use std::path::PathBuf;

use kosm_bus_host::{NetGuestFwd, NetHostFwd};

use super::{
    BootOrder, DEFAULT_LINUX_PVG_SLOT, DEFAULT_VIRTIO_NET_MTU, DiskController, DiskSpec, GuestOs,
    MachineConfig,
};
use crate::virtio::blk::BlockFlushMode;
use crate::virtio::net::parse_mac;

const DEFAULT_KOSM_NET_MTU: u16 = 32_768;
const DEFAULT_PVG_HOSTMEM_MB: u64 = 512;
const DEFAULT_WINDOWS_PVG_SLOT: u8 = 0x06;

/// Result of parsing `guesthouse-vmm` CLI flags.
#[derive(Debug)]
pub enum CliParseOutcome {
    Version,
    Help,
    Run(Box<MachineConfig>),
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
                "--ipa-bits" => {
                    let v = next_val("--ipa-bits", &mut iter)?;
                    cfg.ipa_bits = Some(v.parse::<u32>().map_err(|_| format!("invalid --ipa-bits '{v}'"))?);
                }
                "--code" => cfg.code_path = PathBuf::from(next_val("--code", &mut iter)?),
                "--vars" => cfg.vars_path = PathBuf::from(next_val("--vars", &mut iter)?),
                "--disk" => {
                    cfg.disks.push(DiskSpec::from_path(PathBuf::from(next_val("--disk", &mut iter)?)))
                }
                "--disk-spec" => {
                    let v = next_val("--disk-spec", &mut iter)?;
                    cfg.disks.push(parse_disk_spec(&v)?);
                }
                "--cdrom" => cfg.cdrom = Some(PathBuf::from(next_val("--cdrom", &mut iter)?)),
                "--answer-disc" => {
                    cfg.answer_disc = Some(PathBuf::from(next_val("--answer-disc", &mut iter)?))
                }
                "--usb-stick" => cfg.usb_stick = Some(PathBuf::from(next_val("--usb-stick", &mut iter)?)),
                "--xhci" => {
                    let v = next_val("--xhci", &mut iter)?;
                    cfg.xhci = Some(parse_bool_flag("--xhci", &v)?);
                }
                "--camera-sock" => {
                    cfg.camera_sock = Some(PathBuf::from(next_val("--camera-sock", &mut iter)?));
                }
                "--usb-helper-sock" => {
                    cfg.usb_helper_sock = Some(PathBuf::from(next_val("--usb-helper-sock", &mut iter)?));
                }
                "--boot-order" => {
                    let v = next_val("--boot-order", &mut iter)?;
                    cfg.boot_order = Some(BootOrder::parse(&v)?);
                }
                "--kernel" => cfg.kernel = Some(PathBuf::from(next_val("--kernel", &mut iter)?)),
                "--initrd" => cfg.initrd = Some(PathBuf::from(next_val("--initrd", &mut iter)?)),
                "--append" => cfg.append = Some(next_val("--append", &mut iter)?),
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
                "--console-log" => {
                    cfg.console_log = Some(PathBuf::from(next_val("--console-log", &mut iter)?));
                }
                "--serial-sock" => {
                    cfg.serial_sock = Some(PathBuf::from(next_val("--serial-sock", &mut iter)?));
                }
                "--vmm-sock" => {
                    cfg.vmm_sock = Some(PathBuf::from(next_val("--vmm-sock", &mut iter)?));
                }
                "--pid-file" => {
                    cfg.pid_file = Some(PathBuf::from(next_val("--pid-file", &mut iter)?));
                }
                "--tpm-socket" => {
                    cfg.tpm_socket = Some(PathBuf::from(next_val("--tpm-socket", &mut iter)?));
                }
                "--tpm-builtin" => {
                    let v = next_val("--tpm-builtin", &mut iter)?;
                    tpm_builtin_opt = Some(parse_bool_flag("--tpm-builtin", &v)?);
                }
                "--pvg-slot" => {
                    let v = next_val("--pvg-slot", &mut iter)?;
                    pvg_slot_opt = Some(parse_pci_slot("--pvg-slot", &v)?);
                }
                "--pvg-socket" => {
                    cfg.pvg_socket = Some(PathBuf::from(next_val("--pvg-socket", &mut iter)?));
                }
                "--pvg-rom" => {
                    cfg.pvg_rom = Some(PathBuf::from(next_val("--pvg-rom", &mut iter)?));
                }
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
                "--fs-supervisor-sock" => {
                    cfg.fs_supervisor_sock =
                        Some(PathBuf::from(next_val("--fs-supervisor-sock", &mut iter)?));
                }
                "--audio-helper-sock" => {
                    cfg.audio_helper_sock = Some(PathBuf::from(next_val("--audio-helper-sock", &mut iter)?));
                }
                "--net-helper-sock" => {
                    cfg.net_helper_sock = Some(PathBuf::from(next_val("--net-helper-sock", &mut iter)?));
                }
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
                    cfg.net_queues =
                        v.parse::<u16>().map_err(|_| format!("invalid --net-queues '{v}'"))?.clamp(1, 4);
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
                "--require-sandbox" => {
                    let v = next_val("--require-sandbox", &mut iter)?;
                    cfg.require_sandbox = parse_bool_flag("--require-sandbox", &v)?;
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
            cfg.pvg_hostmem_mb =
                if cfg.pvg_socket.is_some() && cfg.pvg_kosm_only && matches!(cfg.guest, GuestOs::Linux) {
                    DEFAULT_PVG_HOSTMEM_MB
                } else {
                    0
                };
        }

        cfg.validate()?;
        Ok(CliParseOutcome::Run(Box::new(cfg)))
    }
}

fn parse_disk_spec(raw: &str) -> Result<DiskSpec, String> {
    #[derive(serde::Deserialize)]
    struct DiskSpecJson {
        path: String,
        #[serde(default)]
        read_only: bool,
        controller: Option<String>,
        serial: Option<String>,
    }

    let parsed: DiskSpecJson =
        serde_json::from_str(raw).map_err(|e| format!("invalid --disk-spec JSON: {e}"))?;
    if parsed.path.is_empty() {
        return Err("invalid --disk-spec: 'path' must not be empty".to_string());
    }
    let controller = match parsed.controller {
        None => DiskController::Virtio,
        Some(ref ctrl) => match ctrl.trim().to_ascii_lowercase().as_str() {
            "virtio-blk" | "virtio" => DiskController::Virtio,
            "nvme" => DiskController::Nvme,
            other => {
                return Err(format!(
                    "invalid --disk-spec controller '{other}' (expected virtio-blk or nvme)"
                ));
            }
        },
    };
    if let Some(ref serial) = parsed.serial
        && serial.trim().is_empty()
    {
        return Err("invalid --disk-spec: 'serial' must not be empty".to_string());
    }
    Ok(DiskSpec {
        path: PathBuf::from(parsed.path),
        read_only: parsed.read_only,
        controller: Some(controller),
        serial: parsed.serial,
    })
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
    let ip: Ipv4Addr =
        ip_s.parse().map_err(|_| format!("invalid --net-guestfwd IPv4 '{ip_s}' in '{spec}'"))?;
    let guest_port: u16 =
        port_s.parse().map_err(|_| format!("invalid --net-guestfwd port '{port_s}' in '{spec}'"))?;
    if guest_port == 0 {
        return Err(format!("invalid --net-guestfwd port 0 in '{spec}'"));
    }
    if path_s.is_empty() {
        return Err(format!("invalid --net-guestfwd empty unix path in '{spec}'"));
    }
    Ok(NetGuestFwd { guest_ipv4: ip.to_bits(), guest_port, unix_path: PathBuf::from(path_s) })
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
  --ipa-bits <36|40>              Guest IPA width override (default: host max up to 40)
  --code <path>                   Read-only UEFI code flash image (edk2-aarch64-code.fd)
  --vars <path>                   Persistent UEFI NVRAM flash image (vars.fd)
  --disk <path>                   Raw disk image (repeatable; first is primary boot disk)
  --disk-spec <json>              Structured disk JSON: {\"path\",\"read_only\",\"controller\",\"serial\"} (repeatable)
  --cdrom <path>                  Attach USB 3.0 CD-ROM ISO on xHCI port 5 (or AHCI with --xhci 0)
  --answer-disc <path>            Attach secondary answer ISO on xHCI port 6 (or AHCI with --xhci 0)
  --usb-stick <path>              Attach removable RW USB 3.0 stick image on xHCI port 9
  --xhci <0|1>                    Attach xHCI 1.1 controller with USB HID + CD-ROM (default: 1 with CD-ROM)
  --boot-order <cd,hd|hd,cd>      Expose UEFI fw_cfg bootorder prioritizing CD-ROM or primary disk
  --kernel <path>                 Direct-boot ARM64 Linux kernel image via fw_cfg
  --initrd <path>                 Initrd image paired with --kernel via fw_cfg
  --append <cmdline>              Kernel command line paired with --kernel via fw_cfg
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
  --pvg-hostmem-mb <MiB>          pvg-fwd BAR 2 hostmem in MiB (default: 512 Linux, 0 Windows; 0 disables)
  --pvg-kosm-only <0|1>           Expose Kosmodrom-only 1af4:10f1 identity (default: 1)
  --kosm-bus <services>           Attach kosm-bus-pci at 00:<pvg-slot>.1 (input+stream+fs+net+audio)
  --fs-path <path>                Shared folder root path for Kosm-FS
  --fs-bin <path>                 Optional path to guesthouse-fsd helper binary
  --fs-supervisor-sock <path>     Out-of-process FsdSupervisor Unix socket for zero-spawn Kosm-FS
  --audio-helper-sock <path>      Out-of-process AudioHelper Unix socket for sandboxed CoreAudio
  --net-helper-sock <path>        Out-of-process NetHelper Unix socket for sandboxed Kosm-Net NAT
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
  --console-log <path>            PL011 serial console log file path (appended to, up to 16 MiB)
  --serial-sock <path>            Interactive PL011 Unix stream socket path (0600, getpeereid)
  --vmm-sock <path>               Control Unix socket path (default: <run-dir>/vmm.sock)
  --pid-file <path>               PID file path (default: <run-dir>/vmm.pid)
  --require-sandbox <0|1>         Fail startup if strict Seatbelt sandbox cannot be entered (default: 0)
  -V, --version                   Print version
  -h, --help                      Show this help";
