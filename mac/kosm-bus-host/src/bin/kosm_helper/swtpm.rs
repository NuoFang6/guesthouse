// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `swtpm-jail` subcommand for `guesthouse-kosm-helper`: applies `plans::swtpm`
//! Seatbelt confinement and `execv`s `swtpm` in place with zero wrapper process.

use super::macos::{canonicalize_parent, jail_wanted, next_val};
use std::ffi::{CString, c_char, c_int, c_uint, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const CS_OPS_TEAMID: c_uint = 14;

unsafe extern "C" {
    fn csops(pid: libc::pid_t, ops: c_uint, useraddr: *mut c_void, usersize: libc::size_t) -> c_int;
}

fn process_has_team_id() -> bool {
    let mut buf = [0u8; 64];
    // SAFETY: `getpid` is always safe; `buf` is writable for `buf.len()` bytes.
    let rc = unsafe { csops(libc::getpid(), CS_OPS_TEAMID, buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return false;
    }
    let len = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    len > 8 && len <= buf.len() && buf[8] != 0
}

#[derive(Debug, PartialEq, Eq)]
struct SwtpmJailArgs {
    bin: PathBuf,
    state_dir: PathBuf,
    sock: PathBuf,
    log: PathBuf,
    lib_dirs: Vec<PathBuf>,
    swtpm_args: Vec<String>,
}

fn parse_swtpm_jail_args(args: &[String]) -> Result<SwtpmJailArgs, String> {
    let mut bin = PathBuf::new();
    let mut state_dir = PathBuf::new();
    let mut sock = PathBuf::new();
    let mut log = PathBuf::new();
    let mut lib_dirs = Vec::new();
    let mut swtpm_args = Vec::new();

    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--" => {
                swtpm_args.extend(it.cloned());
                break;
            }
            "--bin" => bin = PathBuf::from(next_val("--bin", &mut it)?),
            "--state-dir" => state_dir = PathBuf::from(next_val("--state-dir", &mut it)?),
            "--sock" => sock = PathBuf::from(next_val("--sock", &mut it)?),
            "--log" => log = PathBuf::from(next_val("--log", &mut it)?),
            "--lib-dir" => lib_dirs.push(PathBuf::from(next_val("--lib-dir", &mut it)?)),
            other => return Err(format!("swtpm-jail: unknown flag '{other}'")),
        }
    }
    if bin.as_os_str().is_empty()
        || state_dir.as_os_str().is_empty()
        || sock.as_os_str().is_empty()
        || log.as_os_str().is_empty()
    {
        return Err("swtpm-jail requires --bin, --state-dir, --sock, and --log".to_owned());
    }
    Ok(SwtpmJailArgs { bin, state_dir, sock, log, lib_dirs, swtpm_args })
}

fn push_existing_dir(dirs: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !candidate.is_dir() {
        return;
    }
    let resolved = std::fs::canonicalize(&candidate).unwrap_or(candidate);
    if !dirs.contains(&resolved) {
        dirs.push(resolved);
    }
}

fn collect_swtpm_lib_dirs(
    raw_bin: &Path,
    real_bin: &Path,
    explicit: &[PathBuf],
    signed_team: bool,
) -> Result<Vec<PathBuf>, String> {
    let mut dirs = Vec::new();
    for dir in explicit {
        let canon = std::fs::canonicalize(dir)
            .map_err(|e| format!("swtpm-jail: canonicalize --lib-dir '{}': {e}", dir.display()))?;
        if !dirs.contains(&canon) {
            dirs.push(canon);
        }
    }
    if let Some(bin_dir) = real_bin.parent() {
        push_existing_dir(&mut dirs, bin_dir.join("Frameworks"));
        push_existing_dir(&mut dirs, bin_dir.join("lib"));
        if let Some(parent) = bin_dir.parent() {
            push_existing_dir(&mut dirs, parent.join("Frameworks"));
            push_existing_dir(&mut dirs, parent.join("lib"));
        }
    }
    if !signed_team {
        let under_homebrew = raw_bin.starts_with("/opt/homebrew") || real_bin.starts_with("/opt/homebrew");
        if under_homebrew {
            for p in ["/opt/homebrew/lib", "/opt/homebrew/opt", "/opt/homebrew/Cellar"] {
                push_existing_dir(&mut dirs, PathBuf::from(p));
            }
        }
        let under_usr_local = raw_bin.starts_with("/usr/local") || real_bin.starts_with("/usr/local");
        if under_usr_local {
            for p in ["/usr/local/lib", "/usr/local/opt", "/usr/local/Cellar"] {
                push_existing_dir(&mut dirs, PathBuf::from(p));
            }
        }
    }
    Ok(dirs)
}

pub(super) fn run_swtpm_jail(args: &[String]) -> Result<(), String> {
    let parsed = parse_swtpm_jail_args(args)?;
    let real_bin = std::fs::canonicalize(&parsed.bin)
        .map_err(|e| format!("swtpm-jail: canonicalize --bin '{}': {e}", parsed.bin.display()))?;
    let real_state_dir = std::fs::canonicalize(&parsed.state_dir)
        .map_err(|e| format!("swtpm-jail: canonicalize --state-dir '{}': {e}", parsed.state_dir.display()))?;
    let sock_path = canonicalize_parent(parsed.sock);
    let log_path = canonicalize_parent(parsed.log);
    let lib_dirs = collect_swtpm_lib_dirs(&parsed.bin, &real_bin, &parsed.lib_dirs, process_has_team_id())?;

    if jail_wanted() {
        let lib_refs: Vec<&Path> = lib_dirs.iter().map(PathBuf::as_path).collect();
        let plan = guesthouse_jail::macos::plans::swtpm(
            &real_bin,
            &real_state_dir,
            &sock_path,
            &log_path,
            &lib_refs,
        )
        .map_err(|e| format!("build swtpm Seatbelt plan: {e}"))?;
        guesthouse_jail::macos::apply(&plan).map_err(|e| format!("apply swtpm Seatbelt plan: {e}"))?;
    }

    let mut c_args = Vec::with_capacity(1 + parsed.swtpm_args.len());
    c_args.push(
        CString::new(real_bin.as_os_str().as_bytes())
            .map_err(|_| "swtpm-jail: --bin contains NUL byte".to_owned())?,
    );
    for a in &parsed.swtpm_args {
        c_args
            .push(CString::new(a.as_str()).map_err(|_| "swtpm-jail: argument contains NUL byte".to_owned())?);
    }
    let mut argv: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
    argv.push(std::ptr::null());

    // Replace this helper process in place so `swtpm` inherits the Seatbelt sandbox with
    // zero extra wrapper process overhead.
    // SAFETY: `c_args` live for the call, `argv` is NUL-terminated; on success never returns.
    unsafe {
        libc::execv(c_args[0].as_ptr(), argv.as_ptr());
    }
    Err(format!("swtpm-jail: execv '{}' failed: {}", real_bin.display(), std::io::Error::last_os_error()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn swtpm_jail_arg_parser_and_lib_dir_discovery() {
        let args: Vec<String> = [
            "--bin",
            "/app/Contents/Helpers/swtpm",
            "--state-dir",
            "/tmp/vm/tpm",
            "--sock",
            "/tmp/vm/tpm.sock",
            "--log",
            "/tmp/vm/swtpm.log",
            "--lib-dir",
            "/tmp/extra-lib",
            "--",
            "socket",
            "--tpm2",
            "--terminate",
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
        let parsed = parse_swtpm_jail_args(&args).expect("parse swtpm-jail args");
        assert_eq!(parsed.bin, PathBuf::from("/app/Contents/Helpers/swtpm"));
        assert_eq!(parsed.state_dir, PathBuf::from("/tmp/vm/tpm"));
        assert_eq!(parsed.sock, PathBuf::from("/tmp/vm/tpm.sock"));
        assert_eq!(parsed.log, PathBuf::from("/tmp/vm/swtpm.log"));
        assert_eq!(parsed.lib_dirs, vec![PathBuf::from("/tmp/extra-lib")]);
        assert_eq!(parsed.swtpm_args, vec!["socket", "--tpm2", "--terminate"]);

        assert!(parse_swtpm_jail_args(&[]).is_err());
        assert!(parse_swtpm_jail_args(&["--unknown".to_owned()]).is_err());

        // Bundle layout: Contents/Helpers/swtpm discovers sibling Contents/Frameworks.
        let dir = std::env::temp_dir().join(format!("gh-swtpm-jail-dirs-{}", std::process::id()));
        let helpers = dir.join("Contents/Helpers");
        let frameworks = dir.join("Contents/Frameworks");
        std::fs::create_dir_all(&helpers).unwrap();
        std::fs::create_dir_all(&frameworks).unwrap();
        let fake_bin = helpers.join("swtpm");
        std::fs::write(&fake_bin, b"stub").unwrap();
        let real_bin = std::fs::canonicalize(&fake_bin).unwrap();
        let real_fw = std::fs::canonicalize(&frameworks).unwrap();

        let discovered =
            collect_swtpm_lib_dirs(&fake_bin, &real_bin, &[], true).expect("collect bundle lib dirs");
        assert!(discovered.contains(&real_fw), "expected {real_fw:?} in {discovered:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const SWTPM_JAIL_CHILD_ENV: &str = "GH_SWTPM_JAIL_EXEC_STAGE";

    #[test]
    fn swtpm_jail_applies_seatbelt_and_execv_replaces_process() {
        let dir = std::env::temp_dir().join(format!("gh-swtpm-jail-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state_dir = dir.join("tpm");
        std::fs::create_dir_all(&state_dir).unwrap();
        let sock = dir.join("tpm.sock");
        let log = dir.join("swtpm.log");

        let exe = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let status = Command::new(&exe)
            .args(["--exact", "swtpm::tests::swtpm_jail_exec_child", "--nocapture"])
            .env(SWTPM_JAIL_CHILD_ENV, "launch")
            .env("GH_SWTPM_STATE", &state_dir)
            .env("GH_SWTPM_SOCK", &sock)
            .env("GH_SWTPM_LOG", &log)
            .status()
            .expect("spawn swtpm_jail_exec_child");
        assert!(status.success(), "swtpm-jail e2e child failed: {status}");
        assert_eq!(std::fs::read(state_dir.join("permall")).unwrap(), b"ok");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "jailed\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swtpm_jail_exec_child() {
        let Ok(stage) = std::env::var(SWTPM_JAIL_CHILD_ENV) else {
            return;
        };
        let state_dir = PathBuf::from(std::env::var_os("GH_SWTPM_STATE").unwrap());
        let sock = PathBuf::from(std::env::var_os("GH_SWTPM_SOCK").unwrap());
        let log = PathBuf::from(std::env::var_os("GH_SWTPM_LOG").unwrap());
        match stage.as_str() {
            "launch" => {
                let exe = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
                // SAFETY: single-threaded test child updating env before execv.
                unsafe {
                    std::env::set_var(SWTPM_JAIL_CHILD_ENV, "jailed");
                }
                let args = vec![
                    "--bin".to_owned(),
                    exe.to_string_lossy().into_owned(),
                    "--state-dir".to_owned(),
                    state_dir.to_string_lossy().into_owned(),
                    "--sock".to_owned(),
                    sock.to_string_lossy().into_owned(),
                    "--log".to_owned(),
                    log.to_string_lossy().into_owned(),
                    "--".to_owned(),
                    "--exact".to_owned(),
                    "swtpm::tests::swtpm_jail_exec_child".to_owned(),
                ];
                run_swtpm_jail(&args).expect("run_swtpm_jail must execv and never return");
            }
            "jailed" => {
                std::fs::write(state_dir.join("permall"), b"ok").expect("write inside state_dir");
                std::fs::write(&log, b"jailed\n").expect("write log");
                let _l = std::os::unix::net::UnixListener::bind(&sock).expect("bind permitted sock");
                let _ = std::fs::remove_file(&sock);
                assert_eq!(
                    std::fs::read("/etc/passwd").unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
                let echo = c"/bin/echo";
                let argv: [*const c_char; 2] = [echo.as_ptr(), std::ptr::null()];
                // SAFETY: expected to fail with EPERM without replacing image.
                let rc = unsafe { libc::execv(echo.as_ptr(), argv.as_ptr()) };
                assert_eq!(rc, -1);
                assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
            }
            other => panic!("unexpected stage {other}"),
        }
    }
}
