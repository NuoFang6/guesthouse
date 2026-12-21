// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Dual-backend VMM abstraction (`QEMU` and native `guesthouse-vmm`).
//!
//! Encodes backend preference and routing policy (`VmmPreference`, `VmmRoutingContext`,
//! `resolve_vmm`, `resolve_vmm_decision`), backend lifecycle metadata and exit diagnosis
//! (`VmmKind`, `VmmBackend`, `QemuBackend`, `NativeBackend`), and runtime control
//! (`VmmControl`, `QemuControl`, `NativeControl`).

pub mod control;
mod discovery;
pub mod native;
pub mod qemu;
mod routing;

pub use control::VmmControl;
pub(crate) use discovery::is_executable_file;
pub use discovery::{
    NATIVE_VMM_BINARY, VMM_BIN_ENV, find_fsd_binary, find_native_vmm_binary, find_native_vmm_binary_for,
    find_native_vmm_binary_in,
};
pub use native::{NativeBackend, NativeControl, NativeLaunch};
pub use qemu::{QemuBackend, QemuControl};
pub use routing::{
    VMM_ENV, VmmEligibility, VmmPreference, VmmRoutingContext, resolve_vmm, resolve_vmm_decision,
    resolve_vmm_decision_with_env, resolve_vmm_with_env,
};

use crate::state::Ending;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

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
mod tests;
