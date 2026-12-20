// SPDX-License-Identifier: GPL-2.0-or-later
//! VMM backend preference and dual-backend (`QEMU` vs native `guesthouse-vmm`) routing policy.

use super::VmmKind;
use serde::{Deserialize, Serialize};

/// Environment variable overriding the per-machine `vmm` preference (`qemu`, `native`,
/// `guesthouse-vmm`, or `auto`).
pub const VMM_ENV: &str = "GUESTHOUSE_VMM";

/// User or per-machine preference stored in `machine.json` (`"vmm"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VmmPreference {
    #[default]
    Auto,
    Qemu,
    GuesthouseVmm,
}

impl VmmPreference {
    /// Parses a VMM preference token (case-insensitive, trimmed).
    /// Accepts `"auto"`, `"qemu"`, `"guesthouse-vmm"`, and `"native"` (alias for `GuesthouseVmm`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "qemu" => Some(Self::Qemu),
            "native" | "guesthouse-vmm" => Some(Self::GuesthouseVmm),
            _ => None,
        }
    }

    /// Reads `GUESTHOUSE_VMM` from the environment, returning `None` when unset or unrecognized.
    pub fn from_env() -> Option<Self> {
        std::env::var(VMM_ENV).ok().as_deref().and_then(Self::parse)
    }

    /// Canonical `machine.json` string representation.
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Qemu => "qemu",
            Self::GuesthouseVmm => "guesthouse-vmm",
        }
    }
}

/// Inputs that govern Dual-Backend VMM routing for a machine launch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VmmRoutingContext {
    /// True when the native `guesthouse-vmm` backend is installed/available on this host.
    pub native_available: bool,
    /// True when the host CPU architecture cannot run Apple Silicon HVF (`!aarch64`).
    pub is_unsupported_arch: bool,
    /// True for Linux guests (`kind == "linux"`).
    pub is_linux: bool,
    /// True for Windows guests (`kind == "windows"`).
    pub is_windows: bool,
    /// True when host USB passthrough (`usb-host`), USB audio mic, or USB camera is required.
    pub has_usb_host: bool,
    /// True when vmnet bridged networking is configured.
    pub is_bridged_net: bool,
    /// True when networking is disabled (`NetworkMode::None`) rather than NAT.
    pub is_offline_net: bool,
    /// True when an installer ISO, answer disc, manual serial installer, or direct `-kernel` boot is attached.
    pub is_installer: bool,
    /// True when a removable CD-ROM ISO (`disc`) or USB stick (`stick`) is attached.
    pub has_cdrom_disc: bool,
    /// True when a legacy 9p shared folder (`ShareWay::Virtio9p`) is configured.
    pub has_legacy_9p_share: bool,
    /// True when legacy PVG graphics (non-Kosmodrom) is required.
    pub has_legacy_pvg: bool,
    /// True when vTPM 2.0 (`swtpm`) is enabled (auto-routes to QEMU; supported natively via `--tpm-socket`).
    pub has_tpm: bool,
    /// True when any extra disk is configured `read_only = true` (`guesthouse-vmm` opens extra disks read-write).
    pub has_readonly_extra_disk: bool,
    /// True when any extra disk requests the NVMe controller (`guesthouse-vmm` attaches extra disks as virtio-blk).
    pub has_nvme_extra_disk: bool,
    /// True when Remote View (`rmhost`) is enabled (requires QEMU's `remote.sock` QMP input).
    pub has_remote_view: bool,
    /// True when MCP screen control (`allow_mcp`) is enabled (uses QMP `input-send-event`).
    pub has_mcp_control: bool,
    /// True when Kosm-Bus is explicitly disabled (`GUESTHOUSE_KOSM_BUS=0`), leaving `guesthouse-vmm` without input/streams.
    pub kosm_bus_disabled: bool,
}

/// Alias describing native `guesthouse-vmm` auto-routing eligibility inputs.
pub type VmmEligibility = VmmRoutingContext;

impl VmmRoutingContext {
    /// Explains why `"vmm": "auto"` routes this launch to QEMU, or returns `None` when
    /// eligible for native `guesthouse-vmm`.
    pub fn auto_fallback_reason(&self) -> Option<&'static str> {
        if self.is_unsupported_arch {
            Some("guesthouse-vmm requires an Apple Silicon (arm64) host")
        } else if !self.native_available {
            Some("guesthouse-vmm is not available on this host")
        } else if self.is_windows {
            Some(
                "windows defaults to qemu in auto mode; set vmm=guesthouse-vmm or GUESTHOUSE_VMM=native to run natively",
            )
        } else if !self.is_linux {
            Some(
                "non-linux guests default to qemu in auto mode; set vmm=guesthouse-vmm or GUESTHOUSE_VMM=native to run natively",
            )
        } else if self.has_usb_host {
            Some("host USB passthrough requires qemu")
        } else if self.is_bridged_net {
            Some("vmnet-bridged networking requires qemu")
        } else if self.is_offline_net {
            Some("offline networking defaults to qemu in auto mode")
        } else if self.is_installer {
            Some("installer media requires qemu")
        } else if self.has_cdrom_disc {
            Some("removable disc or USB stick defaults to qemu in auto mode")
        } else if self.has_legacy_9p_share {
            Some("virtio-9p shared folder requires qemu")
        } else if self.has_legacy_pvg {
            Some("legacy PVG graphics requires qemu")
        } else if self.has_tpm {
            Some(
                "vTPM 2.0 defaults to qemu in auto mode; set vmm=guesthouse-vmm or GUESTHOUSE_VMM=native to run natively",
            )
        } else if self.has_readonly_extra_disk {
            Some("read-only extra disks require qemu")
        } else if self.has_nvme_extra_disk {
            Some("NVMe extra disks default to qemu in auto mode")
        } else if self.has_remote_view {
            Some("remote view (rmhost) requires qemu")
        } else if self.has_mcp_control {
            Some("MCP screen control requires qemu")
        } else if self.kosm_bus_disabled {
            Some(
                "Kosm-Bus is disabled (GUESTHOUSE_KOSM_BUS=0); guesthouse-vmm requires Kosm-Bus for input and streams",
            )
        } else {
            None
        }
    }

    /// Returns true when `"vmm": "auto"` may route this launch to native `guesthouse-vmm`.
    pub fn is_auto_eligible(&self) -> bool {
        self.auto_fallback_reason().is_none()
    }

    /// Returns why explicit native `guesthouse-vmm` cannot satisfy this launch, or `None` when
    /// native execution is supported (including Windows 11 ARM64 with NVMe, ACPI, SMBIOS,
    /// Kosm-Bus, PVG-Host, and `swtpm` vTPM 2.0).
    pub fn native_blocker(&self) -> Option<&'static str> {
        if self.is_unsupported_arch {
            Some("guesthouse-vmm requires an Apple Silicon (arm64) host.")
        } else if !self.native_available {
            Some("guesthouse-vmm was requested, but the native VMM backend is not available")
        } else if self.has_usb_host {
            Some("Host USB passthrough requires QEMU; guesthouse-vmm does not support usb-host.")
        } else if self.is_bridged_net {
            Some("Bridged networking requires QEMU; guesthouse-vmm supports NAT networking only.")
        } else if self.is_installer {
            Some(
                "Installer ISO and direct kernel boot require QEMU; guesthouse-vmm boots installed disks only.",
            )
        } else if self.has_legacy_9p_share {
            Some(
                "VirtIO-9p shared folders require QEMU. Enable VirtIO-FS to share a folder with guesthouse-vmm.",
            )
        } else if self.has_legacy_pvg {
            Some("Legacy PVG graphics requires QEMU; guesthouse-vmm supports Kosmodrom graphics only.")
        } else if self.has_readonly_extra_disk {
            Some("Read-only extra disks require QEMU; guesthouse-vmm opens extra disks read-write.")
        } else {
            None
        }
    }

    /// Constructs a routing context from a `Launch` configuration and runtime capability flags.
    pub fn from_launch(launch: &crate::launch::Launch, native_available: bool, has_usb_host: bool) -> Self {
        let has_legacy_9p_share = matches!(
            &launch.shared_folder,
            Some(crate::launch::SharedFolder { way: crate::launch::ShareWay::Virtio9p { .. }, .. })
        );
        let has_readonly_extra_disk = launch.extra_disks.iter().any(|d| d.read_only);
        let has_nvme_extra_disk =
            launch.extra_disks.iter().any(|d| d.controller == crate::extra_disks::DiskController::Nvme);
        Self {
            native_available,
            is_unsupported_arch: !cfg!(target_arch = "aarch64"),
            is_linux: launch.kind == crate::launch::LINUX,
            is_windows: launch.kind == crate::launch::WINDOWS,
            has_usb_host,
            is_bridged_net: launch.network.mode == crate::network::NetworkMode::Bridged,
            is_offline_net: launch.network.mode == crate::network::NetworkMode::None,
            is_installer: launch.installer.is_some()
                || launch.installer_boot.is_some()
                || launch.answer_disc.is_some()
                || launch.manual_linux,
            has_cdrom_disc: launch.disc.is_some() || launch.stick.is_some(),
            has_legacy_9p_share,
            has_legacy_pvg: false,
            has_tpm: launch.tpm_socket.is_some() || launch.tpm_state.is_some(),
            has_readonly_extra_disk,
            has_nvme_extra_disk,
            has_remote_view: false,
            has_mcp_control: false,
            kosm_bus_disabled: false,
        }
    }

    /// Constructs a routing context from both `Machine` settings (before shared-folder resolution)
    /// and `Launch` configuration.
    pub fn from_machine_launch(
        machine: &crate::store::Machine,
        launch: &crate::launch::Launch,
        native_available: bool,
        has_usb_host: bool,
    ) -> Self {
        let mut ctx = Self::from_launch(launch, native_available, has_usb_host);
        if launch.kind == crate::launch::LINUX
            && machine.shared_folder.as_deref().is_some_and(|p| !p.is_empty())
            && !machine.shared_folder_virtiofs
        {
            ctx.has_legacy_9p_share = true;
        }
        ctx.has_remote_view = machine.remote_view;
        ctx.has_mcp_control = machine.allow_mcp;
        ctx
    }
}

/// Pure VMM routing decision using an explicit `env_override` without reading process env vars.
pub fn resolve_vmm_decision_with_env(
    pref: VmmPreference,
    env_override: Option<VmmPreference>,
    ctx: &VmmRoutingContext,
) -> Result<VmmKind, &'static str> {
    let effective = env_override.unwrap_or(pref);
    match effective {
        VmmPreference::Qemu => Ok(VmmKind::Qemu),
        VmmPreference::GuesthouseVmm => match ctx.native_blocker() {
            None => Ok(VmmKind::GuesthouseVmm),
            Some(reason) => Err(reason),
        },
        VmmPreference::Auto => {
            if ctx.is_auto_eligible() {
                Ok(VmmKind::GuesthouseVmm)
            } else {
                Ok(VmmKind::Qemu)
            }
        }
    }
}

/// Pure VMM routing resolution with an explicit `env_override`, falling back to `VmmKind::Qemu`
/// when an explicit native request cannot be satisfied.
pub fn resolve_vmm_with_env(
    pref: VmmPreference,
    env_override: Option<VmmPreference>,
    ctx: &VmmRoutingContext,
) -> VmmKind {
    resolve_vmm_decision_with_env(pref, env_override, ctx).unwrap_or(VmmKind::Qemu)
}

/// Resolves which VMM backend to use, returning an error when `guesthouse-vmm` is explicitly
/// requested (via `GUESTHOUSE_VMM` or `machine.json`) while unavailable.
pub fn resolve_vmm_decision(pref: VmmPreference, ctx: &VmmRoutingContext) -> Result<VmmKind, &'static str> {
    resolve_vmm_decision_with_env(pref, VmmPreference::from_env(), ctx)
}

/// Resolves which VMM backend to use, falling back to `VmmKind::Qemu` if an explicit native
/// request cannot be satisfied.
pub fn resolve_vmm(pref: VmmPreference, ctx: &VmmRoutingContext) -> VmmKind {
    resolve_vmm_decision(pref, ctx).unwrap_or(VmmKind::Qemu)
}
