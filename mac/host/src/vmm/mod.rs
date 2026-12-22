// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Native `guesthouse-vmm` backend abstraction.
//!
//! Encodes backend preference and routing policy (`VmmPreference`, `VmmRoutingContext`,
//! `resolve_vmm`, `resolve_vmm_decision`), backend lifecycle metadata and exit diagnosis
//! (`VmmKind`, `VmmBackend`, `NativeBackend`), and runtime control (`VmmControl`, `NativeControl`).

/// The control trait, which every host shares.
pub mod control {
    pub use guesthouse_vm_control_core::VmmControl;
}
mod discovery;
pub mod native;
mod routing;

pub use control::VmmControl;
pub(crate) use discovery::is_executable_file;
pub use discovery::{
    NATIVE_VMM_BINARY, VMM_BIN_ENV, find_fsd_binary, find_native_vmm_binary, find_native_vmm_binary_for,
    find_native_vmm_binary_in,
};
pub use native::{NativeBackend, NativeControl, NativeLaunch};
pub use routing::{
    VMM_ENV, VmmEligibility, VmmPreference, VmmRoutingContext, resolve_vmm, resolve_vmm_decision,
    resolve_vmm_decision_with_env, resolve_vmm_with_env,
};

use crate::state::Ending;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

/// Native `guesthouse-vmm` JSON RPC control socket inside a machine's run folder.
pub const NATIVE_CONTROL_SOCKET: &str = "vmm.sock";
/// Native `guesthouse-vmm` self-managed pidfile inside a machine's run folder.
pub const NATIVE_PID_FILE: &str = "vmm.pid";
/// Native `guesthouse-vmm` output log inside a machine's run folder.
pub const NATIVE_LOG_FILE: &str = "vmm.log";
/// How `guesthouse-vmm` exits when its guest restarts (`EXIT_RESTART` in its `main.rs`).
pub const NATIVE_RESTART_STATUS: i32 = 75;
/// What it says last then, for an agent that is not its parent and gets no exit status.
pub const NATIVE_RESTART_LINE: &str = "guesthouse-vmm: the guest restarts";
/// Optional run-folder marker recording which backend owns the current run (`"guesthouse-vmm"`).
pub const BACKEND_MARKER_FILE: &str = "vmm.backend";

/// Concrete VMM backend selected for a VM run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmmKind {
    GuesthouseVmm,
}

impl VmmKind {
    /// Control socket filename inside `<run_dir>`.
    pub fn control_socket_name(self) -> &'static str {
        match self {
            Self::GuesthouseVmm => NATIVE_CONTROL_SOCKET,
        }
    }

    /// Backend-owned pidfile filename inside `<run_dir>`.
    pub fn pid_file_name(self) -> &'static str {
        match self {
            Self::GuesthouseVmm => NATIVE_PID_FILE,
        }
    }

    /// Log filename inside `<run_dir>`.
    pub fn log_file_name(self) -> &'static str {
        match self {
            Self::GuesthouseVmm => NATIVE_LOG_FILE,
        }
    }

    /// Human-readable backend name used in diagnostics and error messages.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::GuesthouseVmm => "guesthouse-vmm",
        }
    }

    /// Marker string written to `<run_dir>/vmm.backend`.
    pub fn marker_name(self) -> &'static str {
        match self {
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
        Self { kind: VmmKind::GuesthouseVmm, log_len: 0, own_pid_file: false }
    }
}

/// Hypervisor backend contract covering socket/pidfile/log layout, control creation, and exit
/// diagnosis.
pub trait VmmBackend: Send + Sync {
    /// Concrete kind of this backend.
    fn kind(&self) -> VmmKind;

    /// Human-readable name for logs and errors (`"guesthouse-vmm"`).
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

/// Detects which VMM backend owns `run_dir` (native `guesthouse-vmm`).
pub fn detect_kind(_run_dir: &Path) -> VmmKind {
    VmmKind::GuesthouseVmm
}

/// Infers the VMM backend kind from a control socket path (native `guesthouse-vmm`).
pub fn kind_for_socket(_socket: &Path) -> VmmKind {
    VmmKind::GuesthouseVmm
}

/// Returns the `VmmBackend` implementation for `kind`.
pub fn backend_for_kind(_kind: VmmKind) -> Box<dyn VmmBackend> {
    Box::new(NativeBackend)
}

/// Returns the `VmmBackend` implementation detected for `run_dir`.
pub fn backend_for_run_dir(run_dir: &Path) -> Box<dyn VmmBackend> {
    backend_for_kind(detect_kind(run_dir))
}

/// Returns the control socket path inside `run_dir` (`vmm.sock`).
pub fn control_socket_for_run_dir(run_dir: &Path) -> PathBuf {
    let kind = detect_kind(run_dir);
    run_dir.join(kind.control_socket_name())
}

/// Creates a `VmmControl` client for `run_dir`.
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
