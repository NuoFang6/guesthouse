// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Strict OS confinement for `guesthouse-vmm` (macOS Seatbelt `Plan::nothing()` + exact unlink
//! paths; Linux `PR_SET_NO_NEW_PRIVS` + zero-grant Landlock + strict `vmm_strict` seccomp-BPF
//! allow-list + optional unprivileged namespaces).
//!
//! Apple Silicon `Hypervisor.framework` operates cleanly inside `(deny default)` once initial
//! setup (image opens, socket binds, `FsdSupervisor` connection, and weak HVF symbol resolution)
//! has finished. VMs without in-process NAT, CoreAudio, or an in-process `fsd` spawner/FSEvents
//! watcher can enter strict confinement directly via [`enter_strict`].

use crate::machine::MachineConfig;
use kosm_bus_host::{KOSM_BUS_HOST_SVC_AUDIO, KOSM_BUS_HOST_SVC_FS};
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

/// Outcome of attempting to enter strict OS confinement for `guesthouse-vmm`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SandboxStatus {
    /// Strict confinement profile (`(deny default)` + `unlink_rules` exact `file-write-unlink`
    /// literals on macOS; `PR_SET_NO_NEW_PRIVS` + zero-grant Landlock + `vmm_strict` seccomp-BPF
    /// allow-list on Linux) is active for the lifetime of this process.
    Applied { unlink_rules: usize },
    /// Sandbox was skipped via `GUESTHOUSE_JAIL=off` in a debug build.
    DisabledByEnv,
    /// Strict confinement could not be entered yet because one or more in-process subsystems
    /// still require host privileges outside strict confinement.
    Deferred { reasons: Vec<&'static str> },
}

/// Concise sandbox telemetry report derived from [`SandboxStatus`] for startup logging and
/// the `{"op": "status"}` control RPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxReport {
    pub state: &'static str,
    pub reasons: Vec<&'static str>,
}

impl SandboxReport {
    /// Derive a [`SandboxReport`] from a [`SandboxStatus`].
    pub fn from_status(status: &SandboxStatus) -> Self {
        match status {
            SandboxStatus::Applied { .. } => Self { state: "applied", reasons: Vec::new() },
            SandboxStatus::DisabledByEnv => Self { state: "disabled_dev", reasons: Vec::new() },
            SandboxStatus::Deferred { reasons } => Self { state: "deferred", reasons: reasons.clone() },
        }
    }

    /// Format a single concise stderr status line emitted once during VMM startup.
    pub fn startup_log_line(&self, unlink_rules: Option<usize>) -> String {
        match (self.state, unlink_rules) {
            ("applied", Some(rules)) => {
                format!("guesthouse-vmm: sandbox=applied unlink_rules={rules}")
            }
            ("deferred", _) => {
                format!("guesthouse-vmm: sandbox=deferred reasons=[{}]", self.reasons.join(", "))
            }
            (state, _) => format!("guesthouse-vmm: sandbox={state}"),
        }
    }
}

/// Out-of-process helper isolation flags indicating which privileged host subsystems have been
/// moved out of `guesthouse-vmm` into dedicated sandboxed helpers.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct HelperIsolation {
    pub has_fs_supervisor: bool,
    pub has_audio_helper: bool,
    pub has_net_helper: bool,
}

/// Checks whether a VM configured with `cfg` and out-of-process `helpers` can enter strict
/// OS confinement.
///
/// Linux guests with out-of-process GPU workers (`--nvfwd-sock` or `--virgl-sock`) keep all
/// `/dev/nvidia*` and `/dev/dri/*` descriptors outside `guesthouse-vmm`, so they add zero
/// confinement blockers and remain 100% `enter_strict` eligible.
///
/// Returns `Ok(())` when no in-process privileged subsystem is active, or `Err(reasons)` listing
/// every active blocker.
pub fn check_strict_eligibility_with_helpers(
    cfg: &MachineConfig,
    helpers: HelperIsolation,
) -> Result<(), Vec<&'static str>> {
    let mut reasons = Vec::new();
    let svc_mask = cfg.kosm_bus_service_mask();

    // On Linux, `guesthouse-vmm` never instantiates an in-process `virtio-net` NAT device
    // (networking is exclusively via Kosm-Net or `--net-helper-sock`), so default `no_net: false`
    // without `--kosm-bus net` must NOT defer strict Landlock + seccomp confinement.
    #[cfg(not(target_os = "linux"))]
    let in_process_virtio_net = !cfg.no_net && !cfg.kosm_net_active() && !helpers.has_net_helper;
    #[cfg(target_os = "linux")]
    let in_process_virtio_net = false;

    let in_process_kosm_net = cfg.kosm_net_active() && !helpers.has_net_helper;
    if in_process_virtio_net || in_process_kosm_net {
        reasons.push("in-process network NAT");
    }
    if (svc_mask & KOSM_BUS_HOST_SVC_AUDIO) != 0 && !helpers.has_audio_helper {
        reasons.push("in-process CoreAudio");
    }
    if (svc_mask & KOSM_BUS_HOST_SVC_FS) != 0 && !helpers.has_fs_supervisor {
        reasons.push("in-process fsd spawner/FSEvents");
    }

    if reasons.is_empty() { Ok(()) } else { Err(reasons) }
}

/// Checks whether a VM configured with `cfg` (and external `FsdSupervisor` availability
/// `has_fs_supervisor`) can enter strict OS confinement.
///
/// Delegates to [`check_strict_eligibility_with_helpers`] with `has_audio_helper: false` and
/// `has_net_helper: false`.
pub fn check_strict_eligibility(
    cfg: &MachineConfig,
    has_fs_supervisor: bool,
) -> Result<(), Vec<&'static str>> {
    check_strict_eligibility_with_helpers(
        cfg,
        HelperIsolation { has_fs_supervisor, has_audio_helper: false, has_net_helper: false },
    )
}

/// Returns whether OS confinement should be applied for this build.
///
/// Honors `GUESTHOUSE_JAIL=off` exclusively in debug (`#[cfg(debug_assertions)]`) builds,
/// matching `mac/helper/src/jail.rs` and `linux/daemon/src/jail.rs`.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn jail_wanted() -> bool {
    #[cfg(debug_assertions)]
    {
        guesthouse_jail::macos::wanted()
    }
    #[cfg(not(debug_assertions))]
    {
        true
    }
}

/// Eagerly resolves direct and weak-linked `Hypervisor.framework` symbols so no lazy `dlopen`
/// or dyld filesystem probe can occur after entering Seatbelt `(deny default)`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn preresolve_hvf_symbols() {
    crate::hypervisor::hvf::preresolve_hvf_symbols();
}

#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
fn preresolve_hvf_symbols() {}

/// Enters the strict `guesthouse-vmm` Seatbelt profile (`Plan::nothing()` plus exact
/// `file-write-unlink` rules for `unlink_paths`).
///
/// Fails closed: any path resolution or `sandbox_init_with_parameters` error returns `Err(...)`.
/// Only debug builds may opt out via `GUESTHOUSE_JAIL=off`.
#[cfg(target_os = "macos")]
pub fn enter_strict(unlink_paths: &[&Path]) -> Result<SandboxStatus, String> {
    if !jail_wanted() {
        return Ok(SandboxStatus::DisabledByEnv);
    }

    preresolve_hvf_symbols();

    let mut abs_paths = Vec::with_capacity(unlink_paths.len());
    for path in unlink_paths {
        let abs = std::path::absolute(path)
            .map_err(|err| format!("resolve unlink path {}: {err}", path.display()))?;
        abs_paths.push(abs);
    }
    let abs_refs: Vec<&Path> = abs_paths.iter().map(PathBuf::as_path).collect();
    let plan = guesthouse_jail::macos::plans::vmm_strict(&abs_refs)
        .map_err(|err| format!("build strict VMM Seatbelt plan: {err}"))?;
    let applied = guesthouse_jail::macos::apply(&plan)
        .map_err(|err| format!("apply strict VMM Seatbelt plan: {err}"))?;

    Ok(SandboxStatus::Applied { unlink_rules: applied.rules })
}

#[cfg(not(target_os = "macos"))]
pub fn enter_strict(_unlink_paths: &[&Path]) -> Result<SandboxStatus, String> {
    Err("strict VMM sandbox is not supported on this operating system".to_string())
}

/// Enforces `--require-sandbox 1` against a resolved [`SandboxStatus`].
///
/// Fails closed when `require_sandbox` is `true` and strict confinement was deferred (listing
/// exact blocker reasons) or disabled in a non-debug build.
pub fn enforce_require_sandbox(
    require_sandbox: bool,
    status: SandboxStatus,
) -> Result<SandboxStatus, String> {
    enforce_require_sandbox_inner(require_sandbox, cfg!(debug_assertions), status)
}

fn enforce_require_sandbox_inner(
    require_sandbox: bool,
    is_debug_build: bool,
    status: SandboxStatus,
) -> Result<SandboxStatus, String> {
    if !require_sandbox {
        return Ok(status);
    }
    match status {
        SandboxStatus::Applied { .. } => Ok(status),
        SandboxStatus::DisabledByEnv if is_debug_build => Ok(status),
        SandboxStatus::DisabledByEnv => {
            Err("--require-sandbox 1 refused startup: sandbox disabled in release build".to_string())
        }
        SandboxStatus::Deferred { reasons } => {
            #[cfg(target_os = "macos")]
            let kind = "Seatbelt";
            #[cfg(not(target_os = "macos"))]
            let kind = "sandbox";
            Err(format!(
                "--require-sandbox 1 refused startup: strict {kind} deferred ({})",
                reasons.join(", ")
            ))
        }
    }
}

fn optional_sandbox_skip(
    require_sandbox: bool,
    env_off: bool,
    landlock_abi: Option<u32>,
) -> Option<SandboxStatus> {
    if require_sandbox {
        return None;
    }
    if env_off {
        return Some(SandboxStatus::DisabledByEnv);
    }
    if landlock_abi.is_some_and(|abi| abi < 4) {
        return Some(SandboxStatus::Deferred { reasons: vec!["kernel Landlock ABI < 4"] });
    }
    None
}

/// Evaluates [`check_strict_eligibility_with_helpers`] and enters strict confinement if eligible,
/// or returns [`SandboxStatus::Deferred`] with the active blocker reasons without entering
/// confinement.
///
/// When `cfg.require_sandbox` is `true`, refuses deferred confinement (and disabled confinement
/// in release builds) by returning `Err(...)` listing the exact blocker reasons. When
/// `cfg.require_sandbox` is `false` on Linux and either `GUESTHOUSE_JAIL=off` is set or the kernel
/// lacks Landlock ABI `>= 4`, skips [`enter_strict`] cleanly with a warning instead of failing
/// startup (while [`enter_strict`] itself continues to enforce strictly in release builds).
pub fn enter_strict_if_eligible_with_helpers(
    cfg: &MachineConfig,
    helpers: HelperIsolation,
    unlink_paths: &[&Path],
) -> Result<SandboxStatus, String> {
    let status = match check_strict_eligibility_with_helpers(cfg, helpers) {
        Ok(()) => {
            #[cfg(target_os = "linux")]
            let env_off = std::env::var_os("GUESTHOUSE_JAIL").as_deref() == Some(std::ffi::OsStr::new("off"));
            // On a Mac only a debug build can go without, and `enter_strict` sees to that.
            #[cfg(not(target_os = "linux"))]
            let env_off = false;
            #[cfg(target_os = "linux")]
            let landlock_abi = Some(guesthouse_jail::landlock::abi());
            #[cfg(not(target_os = "linux"))]
            let landlock_abi = None;
            if let Some(skipped) = optional_sandbox_skip(cfg.require_sandbox, env_off, landlock_abi) {
                if env_off {
                    eprintln!(
                        "guesthouse-vmm: warning: skipping strict sandbox (--require-sandbox 0 and GUESTHOUSE_JAIL=off)"
                    );
                } else if let Some(abi) = landlock_abi {
                    eprintln!(
                        "guesthouse-vmm: warning: skipping strict sandbox (--require-sandbox 0 and kernel Landlock ABI {abi} < 4)"
                    );
                }
                skipped
            } else {
                enter_strict(unlink_paths)?
            }
        }
        Err(reasons) => SandboxStatus::Deferred { reasons },
    };
    enforce_require_sandbox(cfg.require_sandbox, status)
}

/// Evaluates [`check_strict_eligibility`] and enters strict confinement if eligible, or returns
/// [`SandboxStatus::Deferred`] with the active blocker reasons without entering confinement.
pub fn enter_strict_if_eligible(
    cfg: &MachineConfig,
    has_fs_supervisor: bool,
    unlink_paths: &[&Path],
) -> Result<SandboxStatus, String> {
    enter_strict_if_eligible_with_helpers(
        cfg,
        HelperIsolation { has_fs_supervisor, has_audio_helper: false, has_net_helper: false },
        unlink_paths,
    )
}

#[cfg(test)]
mod tests;
