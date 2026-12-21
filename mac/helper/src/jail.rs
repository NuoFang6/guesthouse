// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! What a helper may still do once it has opened what it needs.

use guesthouse_jail::macos::{self, Access, OFF, Place, Plan, Rule, Services, VARIABLE, plans};
use std::path::{Path, PathBuf};

/// Enters the keeper's Seatbelt sandbox fail-closed once its socket is bound, returning the
/// resolved socket path the keeper may remove at exit or `Err(why)` if the sandbox could not be
/// entered.
///
/// Honors `GUESTHOUSE_JAIL=off` in development builds only ([`macos::wanted`]).
pub fn try_keeper(socket: &Path) -> Result<PathBuf, String> {
    enter("pvg-host: keeper", socket, plans::keeper)
}

/// The keeper's plan, entered once its socket is bound. Returns the spelling of the socket the
/// keeper may remove at its end, which is the system's own where the plan was entered (a link
/// such as `/tmp` on the way would be refused).
///
/// Nothing is said when it worked: the agent reads this log's last line as the graphics process's
/// last words. Fails closed when the sandbox cannot be entered (removing the bound socket and
/// exiting non-zero instead of continuing unconfined, matching [`decode_with_service`] and
/// [`pvg_host`]); only development builds honor `GUESTHOUSE_JAIL=off`.
pub fn keeper(socket: &Path) -> PathBuf {
    match try_keeper(socket) {
        Ok(resolved) => resolved,
        Err(why) => {
            let _ = std::fs::remove_file(socket);
            eprintln!("pvg-host: keeper: no sandbox, refusing to run unconfined: {why}");
            std::process::exit(1);
        }
    }
}

/// The decoder connects again at the same path whenever QEMU drops the connection.
///
/// Unlike the keeper it does not stay when its sandbox cannot be entered: it reads what a program
/// in the guest sends, a machine runs without it (Windows then decodes by itself), and the agent
/// says in its log why it ended. Only the explicit opt-out runs it unconfined.
pub fn decode(socket: &Path) {
    decode_with_service(socket, None);
}

/// Like [`decode`], additionally allowing Mach bootstrap lookup to one VM-scoped `pvg-host`
/// video-import service (e.g. `guesthouse.<id>.vdec`) for zero-copy IOSurface handoff.
pub fn decode_with_service(socket: &Path, vdec_service: Option<&str>) {
    let entered =
        enter_with("guesthouse-vdec", socket, |resolved| decode_plan_with_service(resolved, vdec_service));
    if let Err(why) = entered {
        eprintln!("guesthouse-vdec: no sandbox, no video decode: {why}");
        std::process::exit(1);
    }
}

// VideoToolbox delegates compressed samples to a named XPC service and
// receives IOSurfaces. No access to preferences, user data or other sockets.
#[cfg(test)]
fn decode_plan(socket: &Path) -> Plan {
    decode_plan_with_service(socket, None)
}

fn decode_plan_with_service(socket: &Path, vdec_service: Option<&str>) -> Plan {
    let mut services = vec!["com.apple.coremedia.videodecoder".to_owned()];
    if let Some(name) = vdec_service.filter(|s| !s.is_empty()) {
        services.push(name.to_owned());
    }
    Plan {
        rules: vec![
            Rule::allow(Access::Connect, Place::Exactly(socket.to_owned())),
            Rule::allow(Access::AnyRead, Place::Under("/System/Library".into())),
            Rule::allow(Access::AnyRead, Place::Under("/usr/lib".into())),
            Rule::allow(Access::AnyRead, Place::Under("/usr/share/icu".into())),
        ],
        video_decode: true,
        services: Services::Only(services),
        ..Plan::nothing()
    }
}

/// The Mach XPC service `guesthouse-pvg-host` registers its frame-sync `MTLSharedEvent` with
/// (`mac/pvg-host/shim/export.m`).
pub const FRAME_SYNC_SERVICE: &str = "com.ruxn.guesthouse.framesync";

/// Required by `Security.framework`'s `SecCodeCheckValidity` inside `rmframes` and `vdec_import`
/// to verify Developer-ID signed peers (`guesthouse-screen`, `guesthouse-vdec`) after entering
/// the Seatbelt sandbox.
pub const TRUSTD_AGENT_SERVICE: &str = "com.apple.trustd.agent";

/// Builds the Seatbelt [`Plan`] for `guesthouse-pvg-host`: deny by default, Apple Silicon Metal
/// and IOSurface access, read-only system libraries and optional `readonly_dirs`, read/write only
/// inside explicitly configured `writable_dirs`, and lookup only for [`FRAME_SYNC_SERVICE`] and
/// [`TRUSTD_AGENT_SERVICE`].
pub fn pvg_host_plan(writable_dirs: &[PathBuf], readonly_dirs: &[PathBuf]) -> Plan {
    pvg_host_plan_with_extension_roots(writable_dirs, readonly_dirs, &[])
}

/// Like [`pvg_host_plan`], additionally allowing `file-read-metadata` and literal-only
/// `file-issue-extension` on `extension_only_dirs` (with zero `file-read-data`, zero `file-write*`,
/// and zero `subpath` extension access).
pub fn pvg_host_plan_with_extension_roots(
    writable_dirs: &[PathBuf],
    readonly_dirs: &[PathBuf],
    extension_only_dirs: &[PathBuf],
) -> Plan {
    plans::pvg_host_with_extension_roots(
        writable_dirs,
        readonly_dirs,
        extension_only_dirs,
        &[FRAME_SYNC_SERVICE.to_owned(), TRUSTD_AGENT_SERVICE.to_owned()],
    )
}

/// Enters `guesthouse-pvg-host`'s Seatbelt sandbox after startup (greeting, `dlopen`, socket bind,
/// and Metal warm-up) and before consuming untrusted guest command streams.
///
/// Honors `GUESTHOUSE_JAIL=off` in development builds only ([`macos::wanted`]). Fails closed
/// whenever the sandbox is enabled and cannot be entered.
pub fn pvg_host(
    writable_dirs: &[PathBuf],
    readonly_dirs: &[PathBuf],
) -> Result<Option<macos::Applied>, String> {
    pvg_host_with_extension_roots(writable_dirs, readonly_dirs, &[])
}

/// Like [`pvg_host`], also granting literal-only `file-issue-extension` (no read-data, no write)
/// on `extension_only_dirs`.
pub fn pvg_host_with_extension_roots(
    writable_dirs: &[PathBuf],
    readonly_dirs: &[PathBuf],
    extension_only_dirs: &[PathBuf],
) -> Result<Option<macos::Applied>, String> {
    if !macos::wanted() {
        eprintln!("pvg-host: running without a sandbox ({VARIABLE}={OFF})");
        return Ok(None);
    }
    let writable = absolute_paths(writable_dirs)?;
    let readonly = absolute_paths(readonly_dirs)?;
    let ext_only = absolute_paths(extension_only_dirs)?;
    let plan = pvg_host_plan_with_extension_roots(&writable, &readonly, &ext_only);
    macos::apply(&plan).map(Some).map_err(|why| why.to_string())
}

fn absolute_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let abs = std::path::absolute(path).map_err(|why| format!("{}: {why}", path.display()))?;
        if !out.contains(&abs) {
            out.push(abs);
        }
    }
    Ok(out)
}

/// The socket as the sandbox spells it, or why there is no sandbox. The opt-out is said here.
fn enter(name: &str, socket: &Path, plan: fn(&Path) -> Plan) -> Result<PathBuf, String> {
    enter_with(name, socket, plan)
}

fn enter_with(name: &str, socket: &Path, plan: impl FnOnce(&Path) -> Plan) -> Result<PathBuf, String> {
    if !macos::wanted() {
        eprintln!("{name}: running without a sandbox ({VARIABLE}={OFF})");
        return Ok(socket.to_owned());
    }
    let applied = std::path::absolute(socket)
        .map_err(|why| why.to_string())
        .and_then(|path| macos::apply(&plan(&path)).map_err(|why| why.to_string()))?;
    Ok(applied.paths.into_iter().next().unwrap_or_else(|| socket.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn the_decoder_may_connect_only_to_its_socket_and_cannot_read_home_or_write_anywhere() {
        let home = Path::new("/Users/a (test)");
        let socket = home.join("Run/\"decoder\".sock");
        let profile = decode_plan(&socket).profile();
        assert_eq!(
            profile.text,
            r#"(version 1)
(deny default)
(allow network-outbound (literal (param "PATH0")))
(allow file-read* (subpath (param "PATH1")))
(allow file-read* (subpath (param "PATH2")))
(allow file-read* (subpath (param "PATH3")))
(allow mach-lookup (xpc-service-name "com.apple.coremedia.videodecoder"))
(allow iokit-open-service (iokit-registry-entry-class "IOSurfaceRoot"))
(allow iokit-open-user-client (iokit-user-client-class "IOSurfaceRootUserClient" "IOSurfaceSendRight"))
(allow sysctl-read (sysctl-name "kern.hv_vmm_present"))
(allow file-read-metadata (literal "/var") (literal "/tmp"))
(allow mach-lookup (global-name (param "SERVICE0")))
"#
        );
        assert_eq!(
            profile.parameters,
            [
                ("PATH0".into(), socket.as_os_str().as_bytes().to_vec()),
                ("PATH1".into(), b"/System/Library".to_vec()),
                ("PATH2".into(), b"/usr/lib".to_vec()),
                ("PATH3".into(), b"/usr/share/icu".to_vec()),
                ("SERVICE0".into(), b"com.apple.coremedia.videodecoder".to_vec()),
            ]
        );
    }

    #[test]
    fn the_decoder_with_vdec_service_grants_only_that_vm_mach_name() {
        let socket = Path::new("/private/tmp/run/vdec.sock");
        let profile = decode_plan_with_service(socket, Some("guesthouse.fedora.vdec")).profile();
        assert!(profile.text.contains("(deny default)\n"));
        assert!(profile.text.contains(
            "(allow mach-lookup (global-name (param \"SERVICE0\")) (global-name (param \"SERVICE1\")))\n"
        ));
        assert_eq!(profile.parameters.last(), Some(&("SERVICE1".into(), b"guesthouse.fedora.vdec".to_vec())));
    }

    #[test]
    fn pvg_host_plan_grants_only_frame_sync_service_and_explicit_dirs() {
        let cache = PathBuf::from("/private/tmp/pvg-cache");
        let bundle = PathBuf::from("/Applications/Example.app/Contents");
        let profile = pvg_host_plan(std::slice::from_ref(&cache), std::slice::from_ref(&bundle)).profile();
        assert!(profile.text.starts_with("(version 1)\n(deny default)\n"));
        assert!(profile.text.contains(r#"(xpc-service-name "com.apple.MTLCompilerService")"#));
        assert!(profile.text.contains(
            "(allow mach-lookup (global-name (param \"SERVICE0\")) (global-name (param \"SERVICE1\")))\n"
        ));
        let services: Vec<&[u8]> = profile
            .parameters
            .iter()
            .filter(|(k, _)| k.starts_with("SERVICE"))
            .map(|(_, v)| v.as_slice())
            .collect();
        assert_eq!(services, [FRAME_SYNC_SERVICE.as_bytes(), TRUSTD_AGENT_SERVICE.as_bytes()]);
    }

    #[test]
    fn keeper_sandbox_fails_closed_on_unresolvable_path() {
        const SUBPROC_ENV: &str = "GH_HELPER_KEEPER_FAIL_CLOSED_SUBPROC";
        let missing = Path::new("/nonexistent-guesthouse-keeper-jail-dir/host.keep");

        if std::env::var(SUBPROC_ENV).as_deref() == Ok("try_keeper") {
            let err = try_keeper(missing).expect_err("try_keeper must fail closed on missing parent");
            assert!(!err.is_empty());
            return;
        }
        if std::env::var(SUBPROC_ENV).as_deref() == Ok("keeper_exit") {
            let _ = keeper(missing);
            return;
        }

        let exe = std::env::current_exe().expect("current_exe");

        // 1. `try_keeper` returns Err instead of silently continuing unconfined.
        let out_try = std::process::Command::new(&exe)
            .args(["--exact", "jail::tests::keeper_sandbox_fails_closed_on_unresolvable_path", "--nocapture"])
            .env(SUBPROC_ENV, "try_keeper")
            .env_remove(VARIABLE)
            .output()
            .expect("spawn try_keeper probe");
        assert!(
            out_try.status.success(),
            "try_keeper probe failed:\nstderr:\n{}",
            String::from_utf8_lossy(&out_try.stderr)
        );

        // 2. `keeper` exits non-zero (fail-closed) when sandbox entry fails.
        let out_exit = std::process::Command::new(&exe)
            .args(["--exact", "jail::tests::keeper_sandbox_fails_closed_on_unresolvable_path", "--nocapture"])
            .env(SUBPROC_ENV, "keeper_exit")
            .env_remove(VARIABLE)
            .output()
            .expect("spawn keeper exit probe");
        assert!(!out_exit.status.success(), "keeper must exit non-zero on sandbox failure");
        let stderr = String::from_utf8_lossy(&out_exit.stderr);
        assert!(
            stderr.contains("refusing to run unconfined"),
            "expected fail-closed message in stderr, got:\n{stderr}"
        );
    }
}
