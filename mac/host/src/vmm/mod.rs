// SPDX-License-Identifier: GPL-2.0-or-later
//! Dual-backend VMM abstraction (`QEMU` and native `guesthouse-vmm`).
//!
//! Encodes backend preference and routing policy (`VmmPreference`, `VmmRoutingContext`,
//! `resolve_vmm`, `resolve_vmm_decision`), backend lifecycle metadata and exit diagnosis
//! (`VmmKind`, `VmmBackend`, `QemuBackend`, `NativeBackend`), and runtime control
//! (`VmmControl`, `QemuControl`, `NativeControl`).

pub mod control;
pub mod native;
pub mod qemu;

pub use control::VmmControl;
pub use native::{NativeBackend, NativeControl, NativeLaunch};
pub use qemu::{QemuBackend, QemuControl};

use crate::state::Ending;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

/// Environment variable overriding the per-machine `vmm` preference (`qemu`, `native`,
/// `guesthouse-vmm`, or `auto`).
pub const VMM_ENV: &str = "GUESTHOUSE_VMM";
/// Environment variable specifying an explicit `guesthouse-vmm` binary path.
pub const VMM_BIN_ENV: &str = "GUESTHOUSE_VMM_BIN";
/// Executable filename of the native Apple Silicon VMM.
pub const NATIVE_VMM_BINARY: &str = "guesthouse-vmm";
/// Standard macOS app-bundle helper path for `guesthouse-vmm`.
const BUNDLED_NATIVE_VMM: &str = "/Applications/Guesthouse.app/Contents/Helpers/guesthouse-vmm";
/// Companion VirtIO-FS / Kosm-FS helper executable name.
const FSD_BINARY: &str = "guesthouse-fsd";
/// QEMU's QMP control socket inside a machine's run folder.
pub const QEMU_CONTROL_SOCKET: &str = "qmp.sock";
/// Native `guesthouse-vmm` JSON RPC control socket inside a machine's run folder.
pub const NATIVE_CONTROL_SOCKET: &str = "vmm.sock";
/// Native `guesthouse-vmm` self-managed pidfile inside a machine's run folder.
pub const NATIVE_PID_FILE: &str = "vmm.pid";
/// QEMU's output log inside a machine's run folder.
pub const QEMU_LOG_FILE: &str = "qemu.log";
/// Native `guesthouse-vmm` output log inside a machine's run folder.
pub const NATIVE_LOG_FILE: &str = "vmm.log";
/// Optional run-folder marker recording which backend owns the current run (`"qemu"` or
/// `"guesthouse-vmm"`).
pub const BACKEND_MARKER_FILE: &str = "vmm.backend";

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

/// Concrete VMM backend selected for a VM run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmmKind {
    Qemu,
    GuesthouseVmm,
}

impl VmmKind {
    /// Control socket filename inside `<run_dir>`.
    pub fn control_socket_name(self) -> &'static str {
        match self {
            Self::Qemu => QEMU_CONTROL_SOCKET,
            Self::GuesthouseVmm => NATIVE_CONTROL_SOCKET,
        }
    }

    /// Backend-owned pidfile filename inside `<run_dir>`.
    pub fn pid_file_name(self) -> &'static str {
        match self {
            Self::Qemu => crate::launch::QEMU_PID_FILE,
            Self::GuesthouseVmm => NATIVE_PID_FILE,
        }
    }

    /// Log filename inside `<run_dir>`.
    pub fn log_file_name(self) -> &'static str {
        match self {
            Self::Qemu => QEMU_LOG_FILE,
            Self::GuesthouseVmm => NATIVE_LOG_FILE,
        }
    }

    /// Human-readable backend name used in diagnostics and error messages.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Qemu => "QEMU",
            Self::GuesthouseVmm => "guesthouse-vmm",
        }
    }

    /// Marker string written to `<run_dir>/vmm.backend`.
    pub fn marker_name(self) -> &'static str {
        match self {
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
            Some("Kosm-Bus is disabled (GUESTHOUSE_KOSM_BUS=0); guesthouse-vmm requires Kosm-Bus for input and streams")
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

/// Pure testable native `guesthouse-vmm` binary lookup.
///
/// Search order:
/// 1. Explicit `env_bin` (`GUESTHOUSE_VMM_BIN`).
/// 2. Sibling `guesthouse-vmm` next to `qemu` (and its canonical path).
/// 3. App-bundle `Contents/Helpers/guesthouse-vmm` relative to `current_exe` (or sibling inside
///    `Helpers/`).
/// 4. `/Applications/Guesthouse.app/Contents/Helpers/guesthouse-vmm` when `allow_app_bundle` is set.
pub fn find_native_vmm_binary_in(
    env_bin: Option<&Path>,
    qemu: Option<&Path>,
    current_exe: Option<&Path>,
    allow_app_bundle: bool,
) -> Option<PathBuf> {
    if let Some(path) = env_bin.filter(|p| !p.as_os_str().is_empty() && is_executable_file(p)) {
        return Some(path.to_path_buf());
    }
    if let Some(q) = qemu {
        let direct = q.with_file_name(NATIVE_VMM_BINARY);
        if is_executable_file(&direct) {
            return Some(direct);
        }
        if let Ok(canon) = q.canonicalize() {
            let sibling = canon.with_file_name(NATIVE_VMM_BINARY);
            if is_executable_file(&sibling) {
                return Some(sibling);
            }
        }
    }
    if let Some(exe) = current_exe {
        if let Some(helpers) = crate::tools::helpers_beside(exe) {
            let candidate = helpers.join(NATIVE_VMM_BINARY);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        if exe.parent().and_then(Path::file_name) == Some(OsStr::new("Helpers")) {
            let candidate = exe.with_file_name(NATIVE_VMM_BINARY);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    if allow_app_bundle {
        let bundled = PathBuf::from(BUNDLED_NATIVE_VMM);
        if is_executable_file(&bundled) {
            return Some(bundled);
        }
    }
    None
}

/// Locates the native `guesthouse-vmm` binary on this Mac:
/// checks `GUESTHOUSE_VMM_BIN` first, then sibling `guesthouse-vmm` next to `GUESTHOUSE_QEMU`
/// (`qemu-system-aarch64`), then the app bundle's `Contents/Helpers/guesthouse-vmm`.
pub fn find_native_vmm_binary() -> Option<PathBuf> {
    let qemu = crate::environment::development("GUESTHOUSE_QEMU")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    find_native_vmm_binary_for(qemu.as_deref(), false)
}

/// Locates `guesthouse-vmm` for a launch given an optional `qemu` path and code-signing status.
///
/// Signed builds ignore `GUESTHOUSE_VMM_BIN` and only accept a sibling inside their own bundle.
/// When a non-standard QEMU stand-in (such as test `fake_qemu`) is passed without an explicit
/// `GUESTHOUSE_VMM_BIN`, discovery stays scoped to `GUESTHOUSE_VMM_BIN` so stand-in tests are not
/// hijacked by a host-installed `guesthouse-vmm`.
pub fn find_native_vmm_binary_for(qemu: Option<&Path>, signed: bool) -> Option<PathBuf> {
    let exe = std::env::current_exe().and_then(fs::canonicalize).ok();
    if signed {
        return find_native_vmm_binary_in(None, qemu, exe.as_deref(), false);
    }
    let env_bin = std::env::var_os(VMM_BIN_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    let is_custom_qemu_standin =
        qemu.is_some_and(|q| q.file_name() != Some(OsStr::new(crate::tools::Tool::Qemu.file_name())));
    if is_custom_qemu_standin {
        return env_bin.filter(|p| is_executable_file(p));
    }
    // Only fall back to /Applications/Guesthouse.app when no explicit qemu bundle path was given.
    let allow_app_bundle = qemu.is_none() && !crate::environment::isolated();
    find_native_vmm_binary_in(env_bin.as_deref(), qemu, exe.as_deref(), allow_app_bundle)
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    path.metadata().is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
}

/// Finds a sibling executable `guesthouse-fsd` beside `vmm_bin` (or fallback `qemu`).
pub fn find_fsd_binary(vmm_bin: &Path, qemu: Option<&Path>) -> Option<PathBuf> {
    for base in std::iter::once(vmm_bin).chain(qemu) {
        let direct = base.with_file_name(FSD_BINARY);
        if is_executable_file(&direct) {
            return Some(direct);
        }
        if let Ok(canon) = base.canonicalize() {
            let sibling = canon.with_file_name(FSD_BINARY);
            if is_executable_file(&sibling) {
                return Some(sibling);
            }
        }
    }
    None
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

/// Snapshot of a run folder captured when adopting an already-running VMM process.
#[derive(Debug, Clone)]
pub struct FoundProcess {
    kind: VmmKind,
    pub(crate) log_len: u64,
    pub(crate) own_pid_file: bool,
}

impl FoundProcess {
    pub fn new(kind: VmmKind, log_len: u64, own_pid_file: bool) -> Self {
        Self { kind, log_len, own_pid_file }
    }

    pub fn kind(&self) -> VmmKind {
        self.kind
    }
}

impl Default for FoundProcess {
    fn default() -> Self {
        Self { kind: VmmKind::Qemu, log_len: 0, own_pid_file: false }
    }
}

/// Hypervisor backend contract covering socket/pidfile/log layout, control creation, and exit
/// diagnosis.
pub trait VmmBackend: Send + Sync {
    /// Concrete kind of this backend.
    fn kind(&self) -> VmmKind;

    /// Human-readable name for logs and errors (`"QEMU"` or `"guesthouse-vmm"`).
    fn display_name(&self) -> &'static str {
        self.kind().display_name()
    }

    /// Control socket filename inside `run_dir`.
    fn control_socket_name(&self) -> &'static str {
        self.kind().control_socket_name()
    }

    /// Full path to the control socket inside `run_dir`.
    fn control_socket_path(&self, run_dir: &Path) -> PathBuf {
        run_dir.join(self.control_socket_name())
    }

    /// Backend-owned pidfile filename inside `run_dir`.
    fn pid_file_name(&self) -> &'static str {
        self.kind().pid_file_name()
    }

    /// Full path to the backend-owned pidfile inside `run_dir`.
    fn pid_file_path(&self, run_dir: &Path) -> PathBuf {
        run_dir.join(self.pid_file_name())
    }

    /// Log filename inside `run_dir`.
    fn log_file_name(&self) -> &'static str {
        self.kind().log_file_name()
    }

    /// Full path to the backend's log file inside `run_dir`.
    fn log_file_path(&self, run_dir: &Path) -> PathBuf {
        run_dir.join(self.log_file_name())
    }

    /// Opens a runtime control handle for a VM in `run_dir`.
    fn control(&self, run_dir: &Path) -> Box<dyn VmmControl>;

    /// Opens a runtime control handle for an explicit control socket path.
    fn control_for_socket(&self, socket: PathBuf) -> Box<dyn VmmControl>;

    /// Diagnoses how our own child VMM process exited from its wait status and `run_dir`.
    fn diagnose_child_exit(&self, run_dir: &Path, status: io::Result<ExitStatus>) -> Ending;

    /// Captures run-folder state when adopting an already-running VMM process.
    fn snapshot_found(&self, run_dir: &Path) -> FoundProcess;

    /// Diagnoses how an adopted VMM process ended based on `found` and `run_dir`.
    fn diagnose_found_exit(&self, found: &FoundProcess, run_dir: &Path) -> Ending;
}

/// Detects which VMM backend owns `run_dir` by checking `vmm.backend` marker first, then active
/// control sockets (`qmp.sock` vs `vmm.sock`), pidfiles, and logs, defaulting to `VmmKind::Qemu`.
pub fn detect_kind(run_dir: &Path) -> VmmKind {
    if let Ok(marker) = fs::read_to_string(run_dir.join(BACKEND_MARKER_FILE)) {
        match marker.trim().to_ascii_lowercase().as_str() {
            "guesthouse-vmm" | "native" => return VmmKind::GuesthouseVmm,
            "qemu" => return VmmKind::Qemu,
            _ => {}
        }
    }
    if run_dir.join(QEMU_CONTROL_SOCKET).exists() {
        return VmmKind::Qemu;
    }
    if run_dir.join(NATIVE_CONTROL_SOCKET).exists() {
        return VmmKind::GuesthouseVmm;
    }
    if run_dir.join(crate::launch::QEMU_PID_FILE).exists() {
        return VmmKind::Qemu;
    }
    if run_dir.join(NATIVE_PID_FILE).exists() {
        return VmmKind::GuesthouseVmm;
    }
    if run_dir.join(QEMU_LOG_FILE).exists() {
        return VmmKind::Qemu;
    }
    if run_dir.join(NATIVE_LOG_FILE).exists() {
        return VmmKind::GuesthouseVmm;
    }
    VmmKind::Qemu
}

/// Infers the VMM backend kind from a control socket path (`vmm.sock` -> `GuesthouseVmm`,
/// everything else -> `Qemu`).
pub fn kind_for_socket(socket: &Path) -> VmmKind {
    if socket.file_name() == Some(OsStr::new(NATIVE_CONTROL_SOCKET)) {
        VmmKind::GuesthouseVmm
    } else {
        VmmKind::Qemu
    }
}

/// Returns the `VmmBackend` implementation for `kind`.
pub fn backend_for_kind(kind: VmmKind) -> Box<dyn VmmBackend> {
    match kind {
        VmmKind::Qemu => Box::new(QemuBackend),
        VmmKind::GuesthouseVmm => Box::new(NativeBackend),
    }
}

/// Returns the `VmmBackend` implementation detected for `run_dir`.
pub fn backend_for_run_dir(run_dir: &Path) -> Box<dyn VmmBackend> {
    backend_for_kind(detect_kind(run_dir))
}

/// Returns the detected control socket path inside `run_dir` (`qmp.sock` or `vmm.sock`).
pub fn control_socket_for_run_dir(run_dir: &Path) -> PathBuf {
    let kind = detect_kind(run_dir);
    run_dir.join(kind.control_socket_name())
}

/// Creates a `VmmControl` client for `run_dir` by detecting `vmm.sock` (or marker) vs `qmp.sock`.
pub fn control_for_run_dir(run_dir: &Path) -> Box<dyn VmmControl> {
    backend_for_run_dir(run_dir).control(run_dir)
}

/// Creates a `VmmControl` client for an explicit control socket path.
pub fn control_for_socket(socket: &Path) -> Box<dyn VmmControl> {
    backend_for_kind(kind_for_socket(socket)).control_for_socket(socket.to_path_buf())
}

/// Checks whether a standalone `guesthouse-vmm` instance is alive in `run_dir` via `vmm.pid` + a
/// responsive `vmm.sock` control server. Requiring `vmm.sock` to answer avoids recycled-PID false
/// positives on crashed runs that left `vmm.pid` behind.
pub fn live_native_pid(run_dir: &Path) -> Option<crate::process::Pid> {
    let pid_text = fs::read_to_string(run_dir.join(NATIVE_PID_FILE)).ok()?;
    let raw_pid: i32 = pid_text.trim().parse().ok()?;
    if raw_pid <= 0 {
        return None;
    }
    let pid = crate::process::identify(raw_pid)?;
    let sock = run_dir.join(NATIVE_CONTROL_SOCKET);
    if !sock.exists() {
        return None;
    }
    NativeControl::new(sock).ping().ok()?;
    Some(pid)
}

/// Returns the live VMM process [`Pid`](crate::process::Pid) for `run_dir`, checking the agent's
/// `machine.pid` first (covers both QEMU and `guesthouse-vmm` started by the agent) and falling
/// back to a live standalone `vmm.pid` + `vmm.sock`.
pub fn live_pid(run_dir: &Path) -> Option<crate::process::Pid> {
    if let Some(pid) =
        crate::process::read_file(&run_dir.join(crate::agent::PID_FILE)).filter(crate::process::is_running)
    {
        return Some(pid);
    }
    live_native_pid(run_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn preference_serializes_deserializes_and_parses_env_aliases() {
        assert_eq!(VmmPreference::default(), VmmPreference::Auto);
        assert_eq!(serde_json::to_string(&VmmPreference::Auto).unwrap(), "\"auto\"");
        assert_eq!(serde_json::to_string(&VmmPreference::Qemu).unwrap(), "\"qemu\"");
        assert_eq!(serde_json::to_string(&VmmPreference::GuesthouseVmm).unwrap(), "\"guesthouse-vmm\"");

        assert_eq!(serde_json::from_str::<VmmPreference>("\"auto\"").unwrap(), VmmPreference::Auto);
        assert_eq!(serde_json::from_str::<VmmPreference>("\"qemu\"").unwrap(), VmmPreference::Qemu);
        assert_eq!(
            serde_json::from_str::<VmmPreference>("\"guesthouse-vmm\"").unwrap(),
            VmmPreference::GuesthouseVmm
        );
        assert!(serde_json::from_str::<VmmPreference>("\"unknown\"").is_err());

        assert_eq!(VmmPreference::parse("qemu"), Some(VmmPreference::Qemu));
        assert_eq!(VmmPreference::parse(" QEMU "), Some(VmmPreference::Qemu));
        assert_eq!(VmmPreference::parse("native"), Some(VmmPreference::GuesthouseVmm));
        assert_eq!(VmmPreference::parse("guesthouse-vmm"), Some(VmmPreference::GuesthouseVmm));
        assert_eq!(VmmPreference::parse("auto"), Some(VmmPreference::Auto));
        assert_eq!(VmmPreference::parse(""), None);
        assert_eq!(VmmPreference::parse("virtualbox"), None);
    }

    #[test]
    fn kind_metadata_names_match_expected_conventions() {
        assert_eq!(VmmKind::Qemu.control_socket_name(), "qmp.sock");
        assert_eq!(VmmKind::Qemu.pid_file_name(), "qemu.pid");
        assert_eq!(VmmKind::Qemu.log_file_name(), "qemu.log");
        assert_eq!(VmmKind::Qemu.display_name(), "QEMU");

        assert_eq!(VmmKind::GuesthouseVmm.control_socket_name(), "vmm.sock");
        assert_eq!(VmmKind::GuesthouseVmm.pid_file_name(), "vmm.pid");
        assert_eq!(VmmKind::GuesthouseVmm.log_file_name(), "vmm.log");
        assert_eq!(VmmKind::GuesthouseVmm.display_name(), "guesthouse-vmm");
    }

    #[test]
    fn routing_policy_enforces_auto_explicit_and_env_override_rules() {
        let linux_native = VmmEligibility {
            native_available: true,
            is_linux: true,
            ..Default::default()
        };

        // Auto routes eligible Linux VMs to native when available.
        assert!(linux_native.is_auto_eligible());
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::Auto, None, &linux_native),
            Ok(VmmKind::GuesthouseVmm)
        );
        if VmmPreference::from_env().is_none() {
            assert_eq!(resolve_vmm(VmmPreference::Auto, &linux_native), VmmKind::GuesthouseVmm);
        }

        // Any disqualifier sends Auto to QEMU.
        for disqualified in [
            VmmRoutingContext { is_unsupported_arch: true, ..linux_native },
            VmmRoutingContext { native_available: false, ..linux_native },
            VmmRoutingContext { is_linux: false, ..linux_native },
            VmmRoutingContext { has_usb_host: true, ..linux_native },
            VmmRoutingContext { is_bridged_net: true, ..linux_native },
            VmmRoutingContext { is_offline_net: true, ..linux_native },
            VmmRoutingContext { is_installer: true, ..linux_native },
            VmmRoutingContext { has_cdrom_disc: true, ..linux_native },
            VmmRoutingContext { has_legacy_9p_share: true, ..linux_native },
            VmmRoutingContext { has_legacy_pvg: true, ..linux_native },
            VmmRoutingContext { has_tpm: true, ..linux_native },
            VmmRoutingContext { has_readonly_extra_disk: true, ..linux_native },
            VmmRoutingContext { has_nvme_extra_disk: true, ..linux_native },
            VmmRoutingContext { has_remote_view: true, ..linux_native },
            VmmRoutingContext { has_mcp_control: true, ..linux_native },
            VmmRoutingContext { kosm_bus_disabled: true, ..linux_native },
        ] {
            assert!(!disqualified.is_auto_eligible());
            assert_eq!(
                resolve_vmm_decision_with_env(VmmPreference::Auto, None, &disqualified),
                Ok(VmmKind::Qemu)
            );
        }

        // Unsupported host arch and read-only extra disks block explicit native too.
        for (blocked, needle) in [
            (VmmRoutingContext { is_unsupported_arch: true, ..linux_native }, "arm64"),
            (VmmRoutingContext { has_readonly_extra_disk: true, ..linux_native }, "Read-only"),
        ] {
            let err = resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &blocked)
                .expect_err("must reject unsafe or unsupported native launch");
            assert!(err.contains(needle), "expected '{needle}' in '{err}'");
        }

        // Explicit Qemu always selects Qemu.
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::Qemu, None, &linux_native),
            Ok(VmmKind::Qemu)
        );

        // Explicit GuesthouseVmm succeeds when available, errors via decision when unavailable,
        // and falls back to Qemu via resolve_vmm*.
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &linux_native),
            Ok(VmmKind::GuesthouseVmm)
        );
        let unavailable = VmmRoutingContext { native_available: false, ..linux_native };
        assert!(resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &unavailable).is_err());
        assert_eq!(resolve_vmm_with_env(VmmPreference::GuesthouseVmm, None, &unavailable), VmmKind::Qemu);
        assert_eq!(resolve_vmm(VmmPreference::GuesthouseVmm, &unavailable), VmmKind::Qemu);

        // Env override takes precedence over machine.json preference in both directions.
        assert_eq!(
            resolve_vmm_decision_with_env(
                VmmPreference::Qemu,
                Some(VmmPreference::GuesthouseVmm),
                &linux_native
            ),
            Ok(VmmKind::GuesthouseVmm)
        );
        assert_eq!(
            resolve_vmm_decision_with_env(
                VmmPreference::GuesthouseVmm,
                Some(VmmPreference::Qemu),
                &linux_native
            ),
            Ok(VmmKind::Qemu)
        );
        assert_eq!(
            resolve_vmm_decision_with_env(
                VmmPreference::GuesthouseVmm,
                Some(VmmPreference::Auto),
                &VmmRoutingContext { is_linux: false, ..linux_native }
            ),
            Ok(VmmKind::Qemu)
        );
    }

    #[test]
    fn from_launch_derives_full_eligibility_matrix_for_linux_and_windows() {
        use crate::launch::{DiskFlush, Launch, ShareWay, SharedFolder};
        use crate::network::{NetworkMode, NetworkSettings};

        let base_linux = Launch {
            kind: crate::launch::LINUX.into(),
            scale: 2,
            keyboard: None,
            sound: true,
            sound_on: true,
            tso: true,
            large_mtu: true,
            memory_give_back: true,
            host_swap_mb: 2048,
            kosm_input: false,
            kosm_bus: true,
            kosm_bus_services: Default::default(),
            kosm_fs_bin: None,
            kosm_rom: Some("/fw/kosmfb.rom".into()),
            hostmem_mb: 1024,
            cores: 4,
            memory_mb: 4096,
            disk: "/vm/disk.img".into(),
            disk_flush: DiskFlush::Fsync,
            system_disk_virtio: true,
            firmware_code: "/fw/code.fd".into(),
            firmware_vars: "/vm/vars.fd".into(),
            stick: None,
            manual_linux: false,
            installer: None,
            disc: None,
            answer_disc: None,
            installer_boot: None,
            modes: vec!["1920x1080@60".into()],
            frame_name: "guesthouse.fed".into(),
            run_dir: "/run/fed".into(),
            control_socket: "/run/fed/qmp.sock".into(),
            input_socket: "/run/fed/input.sock".into(),
            remote_socket: "/run/fed/remote.sock".into(),
            clipboard_socket: "/run/fed/clip.sock".into(),
            guest_agent_socket: "/run/fed/agent.sock".into(),
            app_windows_socket: None,
            host_socket: "/run/fed/host.sock".into(),
            host_control: "/run/fed/control.sock".into(),
            shared_folder: None,
            extra_disks: vec![],
            network: NetworkSettings::default(),
            tpm_state: None,
            tpm_socket: None,
            secure_boot: false,
            vmm: VmmPreference::Auto,
        };

        // Standard Linux NAT desktop -> eligible for GuesthouseVmm.
        let ctx = VmmRoutingContext::from_launch(&base_linux, true, false);
        assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &ctx), Ok(VmmKind::GuesthouseVmm));

        // VirtIO-FS / Kosm-FS shared folder -> still eligible for GuesthouseVmm.
        let with_virtiofs = Launch {
            shared_folder: Some(SharedFolder {
                path: "/Users/me/Work".into(),
                read_only: false,
                quarantine: true,
                way: ShareWay::VirtioFs { project_files: true, cache_ms: 1000, iothread: true },
            }),
            ..base_linux.clone()
        };
        assert_eq!(
            resolve_vmm_decision_with_env(
                VmmPreference::Auto,
                None,
                &VmmRoutingContext::from_launch(&with_virtiofs, true, false)
            ),
            Ok(VmmKind::GuesthouseVmm)
        );

        // Windows -> QEMU in Auto with a clear reason note; native when explicitly requested.
        let win = Launch {
            kind: crate::launch::WINDOWS.into(),
            system_disk_virtio: false,
            tpm_state: Some("/vm/tpm".into()),
            tpm_socket: Some("/run/win/tpm.sock".into()),
            ..base_linux.clone()
        };
        let win_ctx = VmmRoutingContext::from_launch(&win, true, false);
        assert!(win_ctx.is_windows);
        assert!(!win_ctx.is_linux);
        assert!(win_ctx.has_tpm);
        assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &win_ctx), Ok(VmmKind::Qemu));
        let win_note = win_ctx.auto_fallback_reason().expect("windows auto fallback must explain why");
        assert!(win_note.contains("windows defaults to qemu in auto mode"), "{win_note}");
        assert!(win_note.contains("GUESTHOUSE_VMM=native"), "{win_note}");
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &win_ctx),
            Ok(VmmKind::GuesthouseVmm)
        );
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::Auto, Some(VmmPreference::GuesthouseVmm), &win_ctx),
            Ok(VmmKind::GuesthouseVmm)
        );

        // Explicit native still blocks truly unsupported features (USB host, bridged net,
        // installer ISO, legacy 9p, legacy PVG, missing native binary).
        for (blocked, expected_substr) in [
            (VmmRoutingContext { native_available: false, ..win_ctx }, "not available"),
            (VmmRoutingContext { has_usb_host: true, ..win_ctx }, "USB"),
            (VmmRoutingContext { is_bridged_net: true, ..win_ctx }, "Bridged"),
            (VmmRoutingContext { is_installer: true, ..win_ctx }, "Installer"),
            (VmmRoutingContext { has_legacy_9p_share: true, ..win_ctx }, "9p"),
            (VmmRoutingContext { has_legacy_pvg: true, ..win_ctx }, "PVG"),
        ] {
            let err = resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &blocked)
                .expect_err("unsupported feature must be rejected for explicit native");
            assert!(err.contains(expected_substr), "expected '{expected_substr}' in '{err}'");
        }

        // Bridged networking -> QEMU.
        let bridged = Launch {
            network: NetworkSettings { mode: NetworkMode::Bridged, ..Default::default() },
            ..base_linux.clone()
        };
        assert_eq!(
            resolve_vmm_decision_with_env(
                VmmPreference::Auto,
                None,
                &VmmRoutingContext::from_launch(&bridged, true, false)
            ),
            Ok(VmmKind::Qemu)
        );

        // Legacy 9p share -> QEMU.
        let nine_p = Launch {
            shared_folder: Some(SharedFolder {
                path: "/Users/me/Work".into(),
                read_only: true,
                quarantine: false,
                way: ShareWay::Virtio9p { mount_tag: "guesthouse-share".into() },
            }),
            ..base_linux.clone()
        };
        assert_eq!(
            resolve_vmm_decision_with_env(
                VmmPreference::Auto,
                None,
                &VmmRoutingContext::from_launch(&nine_p, true, false)
            ),
            Ok(VmmKind::Qemu)
        );

        // Installer ISO, CD-ROM disc, USB host, manual Linux, TPM, read-only/NVMe extra disks,
        // binary missing -> QEMU in Auto.
        use crate::extra_disks::DiskController;
        use crate::launch::ExtraDiskLaunch;
        let ro_extra = Launch {
            extra_disks: vec![ExtraDiskLaunch {
                path: "/vm/ro.img".into(),
                read_only: true,
                controller: DiskController::VirtioBlk,
            }],
            ..base_linux.clone()
        };
        let nvme_extra = Launch {
            extra_disks: vec![ExtraDiskLaunch {
                path: "/vm/data.img".into(),
                read_only: false,
                controller: DiskController::Nvme,
            }],
            ..base_linux.clone()
        };
        let virtio_rw_extra = Launch {
            extra_disks: vec![ExtraDiskLaunch {
                path: "/vm/rw.img".into(),
                read_only: false,
                controller: DiskController::VirtioBlk,
            }],
            ..base_linux.clone()
        };
        // Writable virtio-blk extra disk remains eligible for Auto native.
        assert_eq!(
            resolve_vmm_decision_with_env(
                VmmPreference::Auto,
                None,
                &VmmRoutingContext::from_launch(&virtio_rw_extra, true, false)
            ),
            Ok(VmmKind::GuesthouseVmm)
        );
        // Writable NVMe extra disk falls back in Auto, but remains allowed for explicit native.
        let nvme_extra_ctx = VmmRoutingContext::from_launch(&nvme_extra, true, false);
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::Auto, None, &nvme_extra_ctx),
            Ok(VmmKind::Qemu)
        );
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &nvme_extra_ctx),
            Ok(VmmKind::GuesthouseVmm)
        );
        // Read-only extra disk falls back in Auto AND is blocked for explicit native.
        let ro_extra_ctx = VmmRoutingContext::from_launch(&ro_extra, true, false);
        assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &ro_extra_ctx), Ok(VmmKind::Qemu));
        assert!(resolve_vmm_decision_with_env(VmmPreference::GuesthouseVmm, None, &ro_extra_ctx).is_err());

        for (launch_case, has_usb, native_avail) in [
            (Launch { installer: Some("/iso/fed.iso".into()), ..base_linux.clone() }, false, true),
            (Launch { disc: Some("/iso/data.iso".into()), ..base_linux.clone() }, false, true),
            (Launch { manual_linux: true, ..base_linux.clone() }, false, true),
            (Launch { tpm_socket: Some("/run/fed/swtpm.sock".into()), ..base_linux.clone() }, false, true),
            (ro_extra, false, true),
            (nvme_extra, false, true),
            (base_linux.clone(), true, true),
            (base_linux, false, false),
        ] {
            let ctx = VmmRoutingContext::from_launch(&launch_case, native_avail, has_usb);
            assert_eq!(resolve_vmm_decision_with_env(VmmPreference::Auto, None, &ctx), Ok(VmmKind::Qemu));
        }
    }

    #[test]
    fn find_native_vmm_binary_prefers_env_then_qemu_sibling_then_bundle() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let env_dir = dir.path().join("env");
        let qemu_dir = dir.path().join("qemu");
        let bundle_macos = dir.path().join("Guesthouse.app/Contents/MacOS");
        let bundle_helpers = dir.path().join("Guesthouse.app/Contents/Helpers");
        for d in [&env_dir, &qemu_dir, &bundle_macos, &bundle_helpers] {
            fs::create_dir_all(d).unwrap();
        }
        let make_exec = |p: &Path| {
            fs::write(p, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let env_bin = env_dir.join("custom-vmm");
        let qemu_bin = qemu_dir.join("qemu-system-aarch64");
        let sibling_vmm = qemu_dir.join("guesthouse-vmm");
        let agent_exe = bundle_macos.join("guesthouse-agent");
        let bundled_vmm = bundle_helpers.join("guesthouse-vmm");
        make_exec(&qemu_bin);
        make_exec(&agent_exe);

        // Missing everywhere -> None (Auto cleanly falls back to QEMU).
        assert_eq!(find_native_vmm_binary_in(None, Some(&qemu_bin), Some(&agent_exe), false), None);

        // Non-executable placeholder is ignored so Auto falls back to QEMU instead of EACCES.
        fs::write(&bundled_vmm, b"not-executable").unwrap();
        fs::set_permissions(&bundled_vmm, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(find_native_vmm_binary_in(None, Some(&qemu_bin), Some(&agent_exe), false), None);
        assert!(!NativeBackend::is_available(Some(&bundled_vmm)));

        // App bundle helper discovered via Contents/MacOS/guesthouse-agent once executable.
        make_exec(&bundled_vmm);
        assert!(NativeBackend::is_available(Some(&bundled_vmm)));
        assert_eq!(
            find_native_vmm_binary_in(None, Some(&qemu_bin), Some(&agent_exe), false),
            Some(bundled_vmm.clone())
        );

        // Sibling next to qemu-system-aarch64 takes precedence over bundle.
        make_exec(&sibling_vmm);
        assert_eq!(
            find_native_vmm_binary_in(None, Some(&qemu_bin), Some(&agent_exe), false),
            Some(sibling_vmm.clone())
        );

        // Explicit GUESTHOUSE_VMM_BIN overrides everything.
        make_exec(&env_bin);
        assert_eq!(
            find_native_vmm_binary_in(Some(&env_bin), Some(&qemu_bin), Some(&agent_exe), false),
            Some(env_bin)
        );
    }

    #[test]
    fn live_pid_recognizes_vmm_pid_with_responsive_vmm_sock_and_rejects_stale_vmm_pid() {
        use std::io::{BufRead, BufReader, Write};
        use std::thread;

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let run = dir.path();

        // Stale vmm.pid without a live vmm.sock is NOT treated as running.
        fs::write(run.join(NATIVE_PID_FILE), format!("{}\n", std::process::id())).unwrap();
        assert_eq!(live_pid(run), None);

        // Bind a responsive vmm.sock alongside vmm.pid -> detected as alive.
        let listener = UnixListener::bind(run.join(NATIVE_CONTROL_SOCKET)).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            writeln!(stream, r#"{{"ok":true,"running":true}}"#).unwrap();
        });
        let found = live_pid(run).expect("live native VM should be detected");
        assert_eq!(found.pid, std::process::id() as i32);
        server.join().unwrap();
    }

    #[test]
    fn detect_kind_prefers_marker_then_socket_then_pid_and_defaults_to_qemu() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let run = dir.path();
        assert_eq!(detect_kind(run), VmmKind::Qemu);
        assert_eq!(control_socket_for_run_dir(run), run.join("qmp.sock"));

        // Presence of vmm.sock without qmp.sock selects native.
        let _vmm_listener = UnixListener::bind(run.join("vmm.sock")).unwrap();
        assert_eq!(detect_kind(run), VmmKind::GuesthouseVmm);
        assert_eq!(control_socket_for_run_dir(run), run.join("vmm.sock"));

        // Presence of qmp.sock takes precedence over vmm.sock when there is no marker.
        let _qmp_listener = UnixListener::bind(run.join("qmp.sock")).unwrap();
        assert_eq!(detect_kind(run), VmmKind::Qemu);

        // Explicit backend marker overrides both sockets.
        fs::write(run.join(BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();
        assert_eq!(detect_kind(run), VmmKind::GuesthouseVmm);
        fs::write(run.join(BACKEND_MARKER_FILE), "qemu\n").unwrap();
        assert_eq!(detect_kind(run), VmmKind::Qemu);
    }

    #[test]
    fn kind_for_socket_distinguishes_vmm_sock_from_qmp() {
        assert_eq!(kind_for_socket(Path::new("/tmp/run/vmm.sock")), VmmKind::GuesthouseVmm);
        assert_eq!(kind_for_socket(Path::new("/tmp/run/qmp.sock")), VmmKind::Qemu);
        assert_eq!(kind_for_socket(Path::new("/tmp/run/custom.sock")), VmmKind::Qemu);
    }
}
