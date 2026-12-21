// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Strict Seatbelt (`Plan::nothing()` + exact unlink paths) confinement for `guesthouse-vmm`.
//!
//! Apple Silicon `Hypervisor.framework` operates cleanly inside `(deny default)` once initial
//! setup (image opens, socket binds, `FsdSupervisor` connection, and weak HVF symbol resolution)
//! has finished. VMs without in-process NAT, CoreAudio, or an in-process `fsd` spawner/FSEvents
//! watcher can enter strict confinement directly via [`enter_strict`].

use std::path::{Path, PathBuf};

use kosm_bus_host::{KOSM_BUS_HOST_SVC_AUDIO, KOSM_BUS_HOST_SVC_FS};

use crate::machine::MachineConfig;

/// Outcome of attempting to enter strict Seatbelt confinement for `guesthouse-vmm`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SandboxStatus {
    /// Strict Seatbelt profile (`(deny default)` + `unlink_rules` exact `file-write-unlink`
    /// literals) is active for the lifetime of this process.
    Applied { unlink_rules: usize },
    /// Sandbox was skipped via `GUESTHOUSE_JAIL=off` in a debug build.
    DisabledByEnv,
    /// Strict Seatbelt could not be entered yet because one or more in-process subsystems
    /// still require host privileges outside `Plan::nothing()`.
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
/// `Plan::nothing()` Seatbelt confinement.
///
/// Returns `Ok(())` when no in-process privileged subsystem is active, or `Err(reasons)` listing
/// every active blocker.
pub fn check_strict_eligibility_with_helpers(
    cfg: &MachineConfig,
    helpers: HelperIsolation,
) -> Result<(), Vec<&'static str>> {
    let mut reasons = Vec::new();
    let svc_mask = cfg.kosm_bus_service_mask();

    let in_process_virtio_net = !cfg.no_net && !cfg.kosm_net_active() && !helpers.has_net_helper;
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
/// `has_fs_supervisor`) can enter strict `Plan::nothing()` Seatbelt confinement.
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

/// Returns whether Seatbelt confinement should be applied for this build.
///
/// Honors `GUESTHOUSE_JAIL=off` exclusively in debug (`#[cfg(debug_assertions)]`) builds,
/// matching `mac/helper/src/jail.rs`.
#[inline]
fn jail_wanted() -> bool {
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
    let _ = guesthouse_hvf_sys::VmConfig::max_ipa_size();
    let _ = guesthouse_hvf_sys::sys::has_ipa_granule_symbols();
    let _ = guesthouse_hvf_sys::sys::has_wfi_time_symbol();
    let _ = guesthouse_hvf_sys::sys::has_invalidate_tlb_symbol();
    let _ = guesthouse_hvf_sys::sys::has_serror_symbols();
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn preresolve_hvf_symbols() {}

/// Enters the strict `guesthouse-vmm` Seatbelt profile (`Plan::nothing()` plus exact
/// `file-write-unlink` rules for `unlink_paths`).
///
/// Fails closed: any path resolution or `sandbox_init_with_parameters` error returns `Err(...)`.
/// Only debug builds may opt out via `GUESTHOUSE_JAIL=off`.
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
        SandboxStatus::Deferred { reasons } => Err(format!(
            "--require-sandbox 1 refused startup: strict Seatbelt deferred ({})",
            reasons.join(", ")
        )),
    }
}

/// Evaluates [`check_strict_eligibility_with_helpers`] and enters strict Seatbelt if eligible,
/// or returns [`SandboxStatus::Deferred`] with the active blocker reasons without entering
/// Seatbelt.
///
/// When `cfg.require_sandbox` is `true`, refuses deferred confinement (and disabled confinement
/// in release builds) by returning `Err(...)` listing the exact blocker reasons.
pub fn enter_strict_if_eligible_with_helpers(
    cfg: &MachineConfig,
    helpers: HelperIsolation,
    unlink_paths: &[&Path],
) -> Result<SandboxStatus, String> {
    let status = match check_strict_eligibility_with_helpers(cfg, helpers) {
        Ok(()) => enter_strict(unlink_paths)?,
        Err(reasons) => SandboxStatus::Deferred { reasons },
    };
    enforce_require_sandbox(cfg.require_sandbox, status)
}

/// Evaluates [`check_strict_eligibility`] and enters strict Seatbelt if eligible, or returns
/// [`SandboxStatus::Deferred`] with the active blocker reasons without entering Seatbelt.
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
mod tests {
    use super::*;
    use std::ffi::c_char;
    use std::fs::{self, File};
    use std::io::ErrorKind;
    use std::net::{TcpListener, TcpStream};
    use std::process::Command;

    const SUBPROC_ENV: &str = "GH_VMM_SANDBOX_SUBPROC";
    const SUBPROC_DIR_ENV: &str = "GH_VMM_SANDBOX_DIR";

    fn offline_cfg() -> MachineConfig {
        MachineConfig { no_net: true, ..MachineConfig::default() }
    }

    #[test]
    fn eligibility_matrix_blocks_only_in_process_privileged_subsystems() {
        // Default config has virtio-net active.
        assert_eq!(
            check_strict_eligibility(&MachineConfig::default(), false),
            Err(vec!["in-process network NAT"])
        );

        // Offline VM without Kosm-Bus is immediately eligible.
        assert_eq!(check_strict_eligibility(&offline_cfg(), false), Ok(()));

        // Offline VM with input + stream Kosm-Bus services is eligible.
        let mut cfg = offline_cfg();
        cfg.kosm_bus = Some("input+stream".to_string());
        assert_eq!(check_strict_eligibility(&cfg, false), Ok(()));

        // Offline VM with in-process FS is blocked unless backed by FsdSupervisor.
        cfg.kosm_bus = Some("input+fs".to_string());
        assert_eq!(check_strict_eligibility(&cfg, false), Err(vec!["in-process fsd spawner/FSEvents"]));
        assert_eq!(check_strict_eligibility(&cfg, true), Ok(()));

        // Offline VM with in-process CoreAudio is blocked.
        cfg.kosm_bus = Some("input+audio".to_string());
        assert_eq!(check_strict_eligibility(&cfg, true), Err(vec!["in-process CoreAudio"]));

        // All three blockers active simultaneously.
        let full =
            MachineConfig { kosm_bus: Some("input+fs+net+audio".to_string()), ..MachineConfig::default() };
        assert_eq!(
            check_strict_eligibility(&full, false),
            Err(vec!["in-process network NAT", "in-process CoreAudio", "in-process fsd spawner/FSEvents"])
        );
        assert_eq!(
            check_strict_eligibility(&full, true),
            Err(vec!["in-process network NAT", "in-process CoreAudio"])
        );

        // Even an unvalidated config with no_net=true + kosm-net fails closed.
        let mut mis = offline_cfg();
        mis.kosm_bus = Some("net".to_string());
        assert_eq!(check_strict_eligibility(&mis, true), Err(vec!["in-process network NAT"]));
    }

    #[test]
    fn enter_strict_if_eligible_defers_when_blockers_present() {
        let cfg = MachineConfig::default();
        let status = enter_strict_if_eligible(&cfg, false, &[]).expect("deferred must not fail");
        assert_eq!(status, SandboxStatus::Deferred { reasons: vec!["in-process network NAT"] });
    }

    #[test]
    fn full_split_helper_isolation_enables_online_fedora_desktop_strict_eligibility() {
        let full_online = MachineConfig {
            no_net: false,
            kosm_bus: Some("input+stream+fs+net+audio".to_string()),
            ..MachineConfig::default()
        };
        let all_helpers =
            HelperIsolation { has_fs_supervisor: true, has_audio_helper: true, has_net_helper: true };

        // Full online Fedora desktop config is eligible once all three helpers are isolated.
        assert_eq!(check_strict_eligibility_with_helpers(&full_online, all_helpers), Ok(()));

        // Missing any single helper reports that exact blocker.
        assert_eq!(
            check_strict_eligibility_with_helpers(
                &full_online,
                HelperIsolation { has_net_helper: false, ..all_helpers },
            ),
            Err(vec!["in-process network NAT"])
        );
        assert_eq!(
            check_strict_eligibility_with_helpers(
                &full_online,
                HelperIsolation { has_audio_helper: false, ..all_helpers },
            ),
            Err(vec!["in-process CoreAudio"])
        );
        assert_eq!(
            check_strict_eligibility_with_helpers(
                &full_online,
                HelperIsolation { has_fs_supervisor: false, ..all_helpers },
            ),
            Err(vec!["in-process fsd spawner/FSEvents"])
        );
        assert_eq!(
            check_strict_eligibility_with_helpers(&full_online, HelperIsolation::default()),
            Err(vec!["in-process network NAT", "in-process CoreAudio", "in-process fsd spawner/FSEvents"])
        );

        // `virtio-net-pci` (no_net=false, no `net` in kosm_bus) is eligible once backed by
        // `NetHelper` (`has_net_helper = true`), and blocked when `has_net_helper = false`.
        let virtio_net = MachineConfig {
            no_net: false,
            kosm_bus: Some("input+stream+fs+audio".to_string()),
            ..MachineConfig::default()
        };
        assert_eq!(check_strict_eligibility_with_helpers(&virtio_net, all_helpers), Ok(()));
        assert_eq!(
            check_strict_eligibility_with_helpers(
                &virtio_net,
                HelperIsolation { has_net_helper: false, ..all_helpers },
            ),
            Err(vec!["in-process network NAT"])
        );
        let virtio_status = enter_strict_if_eligible_with_helpers(
            &virtio_net,
            HelperIsolation { has_net_helper: false, ..all_helpers },
            &[],
        )
        .expect("deferred virtio-net without require_sandbox must not fail");
        assert_eq!(virtio_status, SandboxStatus::Deferred { reasons: vec!["in-process network NAT"] });
    }

    #[test]
    fn require_sandbox_refuses_deferred_and_release_disabled_and_formats_reports() {
        let mut cfg = MachineConfig {
            no_net: false,
            kosm_bus: Some("input+audio".to_string()),
            require_sandbox: true,
            ..MachineConfig::default()
        };
        let err = enter_strict_if_eligible_with_helpers(&cfg, HelperIsolation::default(), &[])
            .expect_err("--require-sandbox 1 must refuse deferred config");
        assert!(err.contains("in-process network NAT"), "missing net reason: {err}");
        assert!(err.contains("in-process CoreAudio"), "missing audio reason: {err}");

        // With net_helper present, only CoreAudio remains and must still fail startup.
        let err_audio = enter_strict_if_eligible_with_helpers(
            &cfg,
            HelperIsolation { has_net_helper: true, has_audio_helper: false, has_fs_supervisor: false },
            &[],
        )
        .expect_err("remaining audio blocker must fail startup");
        assert!(!err_audio.contains("network"), "net helper should clear net blocker: {err_audio}");
        assert!(err_audio.contains("in-process CoreAudio"), "missing audio reason: {err_audio}");

        // Release builds must refuse DisabledByEnv when require_sandbox is true; debug allows it.
        assert!(enforce_require_sandbox_inner(true, false, SandboxStatus::DisabledByEnv).is_err());
        assert_eq!(
            enforce_require_sandbox_inner(true, true, SandboxStatus::DisabledByEnv),
            Ok(SandboxStatus::DisabledByEnv)
        );
        assert_eq!(
            enforce_require_sandbox_inner(true, false, SandboxStatus::Applied { unlink_rules: 3 }),
            Ok(SandboxStatus::Applied { unlink_rules: 3 })
        );

        // Verify SandboxReport mapping and startup stderr log lines.
        let rep_applied = SandboxReport::from_status(&SandboxStatus::Applied { unlink_rules: 2 });
        assert_eq!(rep_applied, SandboxReport { state: "applied", reasons: vec![] });
        assert_eq!(rep_applied.startup_log_line(Some(2)), "guesthouse-vmm: sandbox=applied unlink_rules=2");

        let rep_dev = SandboxReport::from_status(&SandboxStatus::DisabledByEnv);
        assert_eq!(rep_dev, SandboxReport { state: "disabled_dev", reasons: vec![] });
        assert_eq!(rep_dev.startup_log_line(None), "guesthouse-vmm: sandbox=disabled_dev");

        cfg.require_sandbox = false;
        let deferred = enter_strict_if_eligible_with_helpers(&cfg, HelperIsolation::default(), &[]).unwrap();
        let rep_def = SandboxReport::from_status(&deferred);
        assert_eq!(rep_def.state, "deferred");
        assert_eq!(rep_def.reasons, vec!["in-process network NAT", "in-process CoreAudio"]);
        assert_eq!(
            rep_def.startup_log_line(None),
            "guesthouse-vmm: sandbox=deferred reasons=[in-process network NAT, in-process CoreAudio]"
        );
    }

    #[test]
    fn enter_strict_fails_closed_on_missing_parent_without_entering_sandbox() {
        let missing = Path::new("/nonexistent-guesthouse-vmm-sandbox-dir/vmm.sock");
        // Clear env override check only if debug env wasn't explicitly set to off.
        if jail_wanted() {
            let err = enter_strict(&[missing]).expect_err("missing parent must fail closed");
            assert!(err.contains("Seatbelt"), "unexpected error: {err}");
            // Process remains unconfined because plan construction failed before apply.
            assert!(File::open("/etc/passwd").is_ok());
        }
    }

    #[test]
    fn enter_strict_enforces_seatbelt_in_subprocess() {
        let exe = std::env::current_exe().expect("current_exe");

        // Subprocess 1: real strict Seatbelt enforcement.
        let dir1 = tempfile::tempdir().expect("tempdir");
        let out = Command::new(&exe)
            .args(["--exact", "sandbox::tests::enter_strict_subprocess_helper", "--nocapture"])
            .env(SUBPROC_ENV, "enforce")
            .env(SUBPROC_DIR_ENV, dir1.path())
            .env_remove(guesthouse_jail::macos::VARIABLE)
            .output()
            .expect("spawn sandbox enforce subprocess");
        assert!(
            out.status.success(),
            "enforce subprocess failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!dir1.path().join("vmm.pid").exists(), "permitted vmm.pid should have been unlinked");
        assert!(dir1.path().join("other.pid").exists(), "sibling other.pid must not have been unlinked");

        // Subprocess 2: debug-only GUESTHOUSE_JAIL=off returns DisabledByEnv.
        if cfg!(debug_assertions) {
            let dir2 = tempfile::tempdir().expect("tempdir");
            let out_off = Command::new(&exe)
                .args(["--exact", "sandbox::tests::enter_strict_subprocess_helper", "--nocapture"])
                .env(SUBPROC_ENV, "disabled")
                .env(SUBPROC_DIR_ENV, dir2.path())
                .env(guesthouse_jail::macos::VARIABLE, guesthouse_jail::macos::OFF)
                .output()
                .expect("spawn sandbox disabled subprocess");
            assert!(
                out_off.status.success(),
                "disabled subprocess failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out_off.stdout),
                String::from_utf8_lossy(&out_off.stderr)
            );
        }
    }

    #[test]
    fn enter_strict_subprocess_helper() {
        let Ok(mode) = std::env::var(SUBPROC_ENV) else {
            return;
        };

        let raw_dir = PathBuf::from(std::env::var_os(SUBPROC_DIR_ENV).expect("SUBPROC_DIR_ENV"));
        let real_dir = fs::canonicalize(&raw_dir).expect("canonicalize dir");
        let own_file = real_dir.join("vmm.pid");
        let other_file = real_dir.join("other.pid");
        fs::write(&own_file, "42\n").expect("write own_file");
        fs::write(&other_file, "99\n").expect("write other_file");

        if mode == "disabled" {
            let status = enter_strict(&[own_file.as_path()]).expect("enter_strict disabled");
            assert_eq!(status, SandboxStatus::DisabledByEnv);
            assert!(File::open("/etc/passwd").is_ok());
            return;
        }

        assert_eq!(mode, "enforce");
        // Bind a real loopback TCP listener before entering Seatbelt so connect gets EPERM.
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");

        // Pass the raw (potentially symlinked `/tmp/...`) path to verify parent resolution.
        let raw_own = raw_dir.join("vmm.pid");
        let status = enter_strict(&[raw_own.as_path()]).expect("enter_strict applied");
        assert_eq!(status, SandboxStatus::Applied { unlink_rules: 1 });

        // Negative probes: /etc/passwd read, TCP connect, posix_spawn, sibling unlink all denied.
        let passwd = File::open("/etc/passwd");
        assert!(matches!(passwd, Err(ref e) if e.kind() == ErrorKind::PermissionDenied), "{passwd:?}");

        let tcp = TcpStream::connect(addr);
        assert!(matches!(tcp, Err(ref e) if e.kind() == ErrorKind::PermissionDenied), "{tcp:?}");

        let bin = c"/usr/bin/true";
        let argv: [*mut c_char; 2] = [bin.as_ptr().cast_mut(), std::ptr::null_mut()];
        let envp: [*mut c_char; 1] = [std::ptr::null_mut()];
        let mut pid: libc::pid_t = -1;
        // SAFETY: NUL-terminated static path and null-terminated argv/envp arrays.
        let rc = unsafe {
            libc::posix_spawn(
                &raw mut pid,
                bin.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                argv.as_ptr(),
                envp.as_ptr(),
            )
        };
        assert_eq!(rc, libc::EPERM, "posix_spawn(/usr/bin/true) must fail with EPERM, got {rc}");

        let other_rm = fs::remove_file(&other_file);
        assert!(matches!(other_rm, Err(ref e) if e.kind() == ErrorKind::PermissionDenied), "{other_rm:?}");

        // Positive probe: unlinking permitted own_file (by its resolved spelling) succeeds.
        fs::remove_file(&own_file).expect("unlinking permitted own_file must succeed");
        drop(listener);
    }
}
