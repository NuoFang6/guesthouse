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
pub use native::{NativeBackend, NativeControl};
pub use qemu::{QemuBackend, QemuControl};

use crate::state::Ending;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

/// Environment variable overriding the per-machine `vmm` preference (`qemu`, `native`,
/// `guesthouse-vmm`, or `auto`).
pub const VMM_ENV: &str = "GUESTHOUSE_VMM";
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
    /// Whether the native `guesthouse-vmm` backend is installed/available on this host.
    pub native_available: bool,
    /// True for Linux guests (`kind == "linux"`).
    pub is_linux: bool,
    /// True when host USB passthrough (`usb-host`) is required.
    pub has_usb_host: bool,
    /// True when vmnet bridged networking is configured.
    pub is_bridged_net: bool,
    /// True when an installer ISO, answer disc, or direct installer kernel is attached.
    pub is_installer: bool,
}

impl VmmRoutingContext {
    /// Constructs a routing context from a `Launch` configuration and runtime capability flags.
    pub fn from_launch(launch: &crate::launch::Launch, native_available: bool, has_usb_host: bool) -> Self {
        Self {
            native_available,
            is_linux: launch.kind == crate::launch::LINUX,
            has_usb_host,
            is_bridged_net: launch.network.mode == crate::network::NetworkMode::Bridged,
            is_installer: launch.installer.is_some()
                || launch.installer_boot.is_some()
                || launch.answer_disc.is_some(),
        }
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
        VmmPreference::GuesthouseVmm => {
            if ctx.native_available {
                Ok(VmmKind::GuesthouseVmm)
            } else {
                Err("guesthouse-vmm was requested, but the native VMM backend is not available")
            }
        }
        VmmPreference::Auto => {
            if ctx.native_available
                && ctx.is_linux
                && !ctx.has_usb_host
                && !ctx.is_bridged_net
                && !ctx.is_installer
            {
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
        let linux_native = VmmRoutingContext {
            native_available: true,
            is_linux: true,
            has_usb_host: false,
            is_bridged_net: false,
            is_installer: false,
        };

        // Auto routes eligible Linux VMs to native when available.
        assert_eq!(
            resolve_vmm_decision_with_env(VmmPreference::Auto, None, &linux_native),
            Ok(VmmKind::GuesthouseVmm)
        );
        if VmmPreference::from_env().is_none() {
            assert_eq!(resolve_vmm(VmmPreference::Auto, &linux_native), VmmKind::GuesthouseVmm);
        }

        // Any disqualifier sends Auto to QEMU.
        for disqualified in [
            VmmRoutingContext { native_available: false, ..linux_native },
            VmmRoutingContext { is_linux: false, ..linux_native },
            VmmRoutingContext { has_usb_host: true, ..linux_native },
            VmmRoutingContext { is_bridged_net: true, ..linux_native },
            VmmRoutingContext { is_installer: true, ..linux_native },
        ] {
            assert_eq!(
                resolve_vmm_decision_with_env(VmmPreference::Auto, None, &disqualified),
                Ok(VmmKind::Qemu)
            );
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
