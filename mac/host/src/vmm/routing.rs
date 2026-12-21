// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! VMM backend preference and dual-backend (`QEMU` vs native `guesthouse-vmm`) routing policy.

use super::VmmKind;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::Path;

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

    /// Reads `GUESTHOUSE_VMM` from the environment in debug builds, returning `None` when unset,
    /// unrecognized, or in release builds.
    pub fn from_env() -> Option<Self> {
        crate::environment::development(VMM_ENV)
            .and_then(|v| v.into_string().ok())
            .as_deref()
            .and_then(Self::parse)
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
    /// True when networking is disabled (`NetworkMode::None`) rather than NAT (supported natively via `--no-net 1`).
    pub is_offline_net: bool,
    /// True when an installer ISO, answer disc, manual serial installer, or direct `-kernel` boot
    /// is attached (supported natively via AHCI ATAPI, `--kernel`/`--initrd`, and `--serial-sock`).
    pub is_installer: bool,
    /// True when an installer ISO must be booted through UEFI CD-ROM (`installer` without
    /// `installer_boot`), which requires QEMU because standard `edk2-aarch64-code.fd` has no
    /// AHCI/SATA DXE driver.
    pub needs_uefi_cdrom_boot: bool,
    /// True when a removable CD-ROM ISO (`disc`) or USB stick (`stick`) is attached (supported
    /// natively via AHCI ATAPI `--cdrom` and `--disk-spec`).
    pub has_cdrom_disc: bool,
    /// True when a legacy 9p shared folder (`ShareWay::Virtio9p`) is configured.
    pub has_legacy_9p_share: bool,
    /// True when legacy PVG graphics (non-Kosmodrom) is required.
    pub has_legacy_pvg: bool,
    /// True when vTPM 2.0 (`swtpm`) is enabled (supported natively via `--tpm-socket`).
    pub has_tpm: bool,
    /// True when any extra disk is configured `read_only = true` (supported natively via `--disk-spec`).
    pub has_readonly_extra_disk: bool,
    /// True when any extra disk requests the NVMe controller (supported natively via `--disk-spec`).
    pub has_nvme_extra_disk: bool,
    /// True when Remote View (`rmhost`) is enabled (supported natively over `vmm.sock`).
    pub has_remote_view: bool,
    /// True when MCP screen control (`allow_mcp`) is enabled (supported natively over `vmm.sock`).
    pub has_mcp_control: bool,
    /// True when Kosm-Bus is explicitly disabled (`GUESTHOUSE_KOSM_BUS=0`), leaving `guesthouse-vmm` without input/streams.
    pub kosm_bus_disabled: bool,
    /// True when a Windows guest has Kosm-Bus input drivers ready (host marker file or qualifying
    /// `driver-version.txt`), enabling safe `vmm=auto` routing.
    pub windows_kosm_bus_ready: bool,
    /// True when this machine requires hypervisor confinement and must never fall back to
    /// unconfined QEMU.
    pub require_confinement: bool,
}

/// Alias describing native `guesthouse-vmm` auto-routing eligibility inputs.
pub type VmmEligibility = VmmRoutingContext;

impl VmmRoutingContext {
    /// Machine-folder marker file indicating that Windows Kosm-Bus input drivers
    /// (`kosmbus.sys` + `kosminput.sys`) are installed inside the guest.
    pub const WINDOWS_KOSM_BUS_MARKER: &'static str = "kosm-bus-ready";

    /// Minimum Windows guest driver package version (`driver-version.txt`) known to bundle
    /// Kosm-Bus input drivers for safe `vmm=auto` promotion.
    pub const MIN_WINDOWS_KOSM_BUS_DRIVER: &'static str = "0.4.0";

    /// Returns whether `machine_folder` indicates an installed Windows guest has Kosm-Bus input
    /// drivers ready (via [`Self::WINDOWS_KOSM_BUS_MARKER`] or `driver-version.txt` at or above
    /// [`Self::MIN_WINDOWS_KOSM_BUS_DRIVER`]).
    pub fn windows_kosm_bus_installed(machine_folder: &Path) -> bool {
        let marker = machine_folder.join(Self::WINDOWS_KOSM_BUS_MARKER);
        if fs::symlink_metadata(&marker).is_ok_and(|meta| meta.file_type().is_file()) {
            return true;
        }
        crate::driver_version::reported_version(machine_folder).is_some_and(|version| {
            !guesthouse_update_check::newer(Self::MIN_WINDOWS_KOSM_BUS_DRIVER, &version)
        })
    }

    /// Persists the monotonic host-side [`Self::WINDOWS_KOSM_BUS_MARKER`] marker inside
    /// `machine_folder` atomically with `0600` permissions if not already present.
    pub fn mark_windows_kosm_bus_ready(machine_folder: &Path) -> io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let marker = machine_folder.join(Self::WINDOWS_KOSM_BUS_MARKER);
        if fs::symlink_metadata(&marker).is_ok_and(|meta| meta.file_type().is_file()) {
            return Ok(());
        }
        let mut tmp = tempfile::Builder::new()
            .prefix(".kosm-bus-ready.")
            .permissions(fs::Permissions::from_mode(0o600))
            .tempfile_in(machine_folder)?;
        tmp.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
        tmp.write_all(b"1\n")?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(&marker) {
            Ok(_) => Ok(()),
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                if fs::symlink_metadata(&marker).is_ok_and(|meta| meta.file_type().is_file()) {
                    Ok(())
                } else {
                    err.file.persist(&marker).map(|_| ()).map_err(|e| e.error)
                }
            }
            Err(err) => Err(err.error),
        }
    }

    /// Resolves which VMM backend to launch for `pref` (overridden by `env_override`).
    ///
    /// When `self.require_confinement` is true, any outcome that would otherwise start or fall
    /// back to unconfined QEMU returns an error instead.
    pub fn resolve(
        &self,
        pref: VmmPreference,
        env_override: Option<VmmPreference>,
    ) -> Result<VmmKind, String> {
        let confinement_err = |reason: &str| {
            format!(
                "This machine requires hypervisor confinement (require_confinement=true) and cannot start on unconfined QEMU: {reason}"
            )
        };
        let effective = env_override.unwrap_or(pref);
        match effective {
            VmmPreference::Qemu => {
                if self.require_confinement {
                    let reason = if env_override == Some(VmmPreference::Qemu) {
                        "GUESTHOUSE_VMM overrides VMM preference to qemu"
                    } else {
                        "VMM preference is set to qemu"
                    };
                    Err(confinement_err(reason))
                } else {
                    Ok(VmmKind::Qemu)
                }
            }
            VmmPreference::GuesthouseVmm => match self.native_blocker() {
                None => Ok(VmmKind::GuesthouseVmm),
                Some(reason) if self.require_confinement => Err(confinement_err(reason)),
                Some(reason) => Err(reason.to_owned()),
            },
            VmmPreference::Auto => match self.auto_fallback_reason() {
                None => Ok(VmmKind::GuesthouseVmm),
                Some(reason) if self.require_confinement => Err(confinement_err(reason)),
                Some(_) => Ok(VmmKind::Qemu),
            },
        }
    }

    /// Explains why `"vmm": "auto"` routes this launch to QEMU, or returns `None` when
    /// eligible for native `guesthouse-vmm`.
    pub fn auto_fallback_reason(&self) -> Option<&'static str> {
        if self.is_unsupported_arch {
            Some("guesthouse-vmm requires an Apple Silicon (arm64) host")
        } else if !self.native_available {
            Some("guesthouse-vmm is not available on this host")
        } else if self.is_windows && !self.windows_kosm_bus_ready {
            Some(
                "windows guest requires kosm-bus input drivers for auto mode; set vmm=guesthouse-vmm or GUESTHOUSE_VMM=native to run natively",
            )
        } else if !self.is_linux && !self.is_windows {
            Some(
                "non-linux/windows guests default to qemu in auto mode; set vmm=guesthouse-vmm or GUESTHOUSE_VMM=native to run natively",
            )
        } else if self.needs_uefi_cdrom_boot {
            Some(
                "UEFI CD-ROM boot requires QEMU (standard edk2-aarch64-code.fd lacks an AHCI/SATA DXE driver)",
            )
        } else if self.has_usb_host {
            Some("host USB passthrough requires qemu")
        } else if self.is_bridged_net {
            Some("vmnet-bridged networking requires qemu")
        } else if self.has_legacy_9p_share {
            Some("virtio-9p shared folder requires qemu")
        } else if self.has_legacy_pvg {
            Some("legacy PVG graphics requires qemu")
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
    /// native execution is supported (including installers, removable media, Linux cloud/direct
    /// kernel boot, and Windows 11 ARM64 with NVMe, ACPI, SMBIOS, Kosm-Bus, PVG-Host, WebDAV, and
    /// `swtpm` vTPM 2.0).
    pub fn native_blocker(&self) -> Option<&'static str> {
        if self.is_unsupported_arch {
            Some("guesthouse-vmm requires an Apple Silicon (arm64) host.")
        } else if !self.native_available {
            Some("guesthouse-vmm was requested, but the native VMM backend is not available")
        } else if self.has_usb_host {
            Some("Host USB passthrough requires QEMU; guesthouse-vmm does not support usb-host.")
        } else if self.is_bridged_net {
            Some("Bridged networking requires QEMU; guesthouse-vmm supports NAT networking only.")
        } else if self.has_legacy_9p_share {
            Some(
                "VirtIO-9p shared folders require QEMU. Enable VirtIO-FS to share a folder with guesthouse-vmm.",
            )
        } else if self.has_legacy_pvg {
            Some("Legacy PVG graphics requires QEMU; guesthouse-vmm supports Kosmodrom graphics only.")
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
        let is_windows = launch.kind == crate::launch::WINDOWS;
        Self {
            native_available,
            is_unsupported_arch: !cfg!(target_arch = "aarch64"),
            is_linux: launch.kind == crate::launch::LINUX,
            is_windows,
            has_usb_host,
            is_bridged_net: launch.network.mode == crate::network::NetworkMode::Bridged,
            is_offline_net: launch.network.mode == crate::network::NetworkMode::None,
            is_installer: launch.installer.is_some()
                || launch.installer_boot.is_some()
                || launch.answer_disc.is_some()
                || launch.manual_linux,
            needs_uefi_cdrom_boot: launch.installer.is_some() && launch.installer_boot.is_none(),
            has_cdrom_disc: launch.disc.is_some() || launch.stick.is_some(),
            has_legacy_9p_share,
            has_legacy_pvg: false,
            has_tpm: launch.tpm_socket.is_some() || launch.tpm_state.is_some(),
            has_readonly_extra_disk,
            has_nvme_extra_disk,
            has_remote_view: false,
            has_mcp_control: false,
            kosm_bus_disabled: false,
            windows_kosm_bus_ready: false,
            require_confinement: false,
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
        if ctx.is_windows && !ctx.windows_kosm_bus_ready && !ctx.is_installer {
            ctx.windows_kosm_bus_ready = Self::windows_kosm_bus_installed(Path::new(&machine.folder));
        }
        ctx.has_remote_view = machine.remote_view;
        ctx.has_mcp_control = machine.allow_mcp;
        ctx.require_confinement = machine.require_confinement;
        ctx
    }
}

/// Pure VMM routing decision using an explicit `env_override` without reading process env vars.
pub fn resolve_vmm_decision_with_env(
    pref: VmmPreference,
    env_override: Option<VmmPreference>,
    ctx: &VmmRoutingContext,
) -> Result<VmmKind, String> {
    ctx.resolve(pref, env_override)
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
/// requested (via `GUESTHOUSE_VMM` or `machine.json`) while unavailable, or when
/// `require_confinement` forbids starting on unconfined QEMU.
pub fn resolve_vmm_decision(pref: VmmPreference, ctx: &VmmRoutingContext) -> Result<VmmKind, String> {
    resolve_vmm_decision_with_env(pref, VmmPreference::from_env(), ctx)
}

/// Resolves which VMM backend to use, falling back to `VmmKind::Qemu` if an explicit native
/// request cannot be satisfied.
pub fn resolve_vmm(pref: VmmPreference, ctx: &VmmRoutingContext) -> VmmKind {
    resolve_vmm_decision(pref, ctx).unwrap_or(VmmKind::Qemu)
}
