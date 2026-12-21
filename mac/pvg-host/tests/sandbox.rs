// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Empirical `T-JAIL-PVG` integration tests for `guesthouse-pvg-host`'s Seatbelt sandbox (`SEC-RT-01`).
//!
//! Covers:
//! 1. Inside `pvg_host`'s Seatbelt plan:
//!    - negative probes fail (`/etc/passwd`, `$HOME/.ssh`, outside files, TCP connect, UDP bind,
//!      `posix_spawn`/exec, `fork`, foreign Mach bootstrap lookup),
//!    - positive probes succeed (`MTLCreateSystemDefaultDevice`, `MTLCommandQueue`, `IOSurface` +
//!      `MTLTexture`, shader compilation via `MTLCompilerService`, GPU render pass + pixel readback,
//!      Metal 4 `MTL4Compiler` + `MTL4PipelineDataSetSerializer` archive persistence, and file writes
//!      inside the allowed cache directory).
//! 2. The real `guesthouse-pvg-host` binary enters Seatbelt after startup/greeting/Metal-init and
//!    before serving untrusted guest commands, stays confined (`sandbox_check == 1`), refuses
//!    `frame` writes outside its allowed folder, allows `frame` inside `GUESTHOUSE_PVG_FRAME_DIR`,
//!    and serves `status` / `modes` / `RESET` cleanly.
//! 3. `GUESTHOUSE_JAIL=off` disables the sandbox only in development builds.
#![cfg(target_os = "macos")]

use guesthouse_helper_mac::jail;
use guesthouse_helper_mac::link::{MESSAGE_BYTES, send};
use std::env;
use std::ffi::{CString, c_char, c_int, c_void};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CHILD_VAR: &str = "PVG_SANDBOX_TEST_CHILD";
const ROOT_VAR: &str = "PVG_SANDBOX_TEST_ROOT";
const FOREIGN_SERVICES: [&str; 3] =
    ["com.apple.windowserver.active", "com.apple.system.notification_center", "com.apple.system.logger"];

unsafe extern "C" {
    static bootstrap_port: libc::mach_port_t;
    fn bootstrap_look_up(port: libc::mach_port_t, name: *const c_char, found: *mut libc::mach_port_t) -> i32;
    fn CFBundleGetMainBundle() -> *const c_void;
    fn sandbox_check(pid: libc::pid_t, operation: *const c_char, kind: c_int, ...) -> c_int;
    fn sandbox_extension_issue_file(
        extension_class: *const c_char,
        path: *const c_char,
        flags: u32,
    ) -> *mut c_char;
    fn sandbox_extension_consume(token: *const c_char) -> i64;
}

fn mach_look_up(name: &str) -> bool {
    let name = CString::new(name).unwrap();
    let mut found: libc::mach_port_t = 0;
    // SAFETY: `name` is NUL-terminated and `found` is a valid out-pointer.
    unsafe { bootstrap_look_up(bootstrap_port, name.as_ptr(), &raw mut found) == 0 }
}

fn is_sandboxed(pid: u32) -> bool {
    // SAFETY: null operation asks only whether `pid` has a Seatbelt sandbox active.
    unsafe { sandbox_check(pid.cast_signed(), std::ptr::null(), 0) == 1 }
}

fn refused<T>(res: std::io::Result<T>) -> bool {
    matches!(res, Err(e) if e.kind() == ErrorKind::PermissionDenied)
}

fn darwin_user_cache_dir() -> Option<PathBuf> {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: `buf` is a writable buffer of length `PATH_MAX` for `confstr`.
    let len = unsafe { libc::confstr(libc::_CS_DARWIN_USER_CACHE_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    if len == 0 || len > buf.len() {
        return None;
    }
    let s = std::ffi::CStr::from_bytes_until_nul(&buf).ok()?.to_str().ok()?;
    (!s.is_empty()).then(|| PathBuf::from(s))
}

fn wire_msg(kind: u32, arg: u32, a: u64, b: u64, c: u64) -> [u8; MESSAGE_BYTES] {
    let mut m = [0u8; MESSAGE_BYTES];
    m[0..4].copy_from_slice(&kind.to_le_bytes());
    m[4..8].copy_from_slice(&arg.to_le_bytes());
    m[8..16].copy_from_slice(&a.to_le_bytes());
    m[16..24].copy_from_slice(&b.to_le_bytes());
    m[24..32].copy_from_slice(&c.to_le_bytes());
    m
}

fn run_in_child(test_name: &str) {
    let root = env::temp_dir().join(format!("t-jail-pvg-{test_name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let out = Command::new(env::current_exe().unwrap())
        .env(CHILD_VAR, test_name)
        .env(ROOT_VAR, &root)
        .env_remove("GUESTHOUSE_JAIL")
        .args(["--exact", test_name, "--nocapture"])
        .output()
        .expect("spawn sandbox test child");
    let _ = fs::remove_dir_all(&root);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        panic!("sandbox child {test_name} failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}", out.status,);
    }
    for line in stdout.lines().filter(|l| l.starts_with("T-JAIL-PVG ")) {
        println!("{line}");
    }
}

#[test]
fn t_jail_pvg_metal_rendering_cache_writes_and_negative_probes() {
    const NAME: &str = "t_jail_pvg_metal_rendering_cache_writes_and_negative_probes";
    if env::var(CHILD_VAR).as_deref() != Ok(NAME) {
        run_in_child(NAME);
        return;
    }

    let root = PathBuf::from(env::var_os(ROOT_VAR).expect("ROOT_VAR set by parent"));
    let cache_dir = root.join("cache");
    let outside_file = root.join("outside.txt");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(&outside_file, b"outside-secret").unwrap();
    let cache_real = fs::canonicalize(&cache_dir).unwrap();
    let root_real = fs::canonicalize(&root).unwrap();

    // Pre-sandbox: bind a real loopback listener and locate a live foreign Mach service so
    // post-sandbox failures are guaranteed to come from Seatbelt, not missing targets.
    let tcp_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let tcp_addr = tcp_listener.local_addr().unwrap();
    let foreign_service = FOREIGN_SERVICES
        .into_iter()
        .find(|s| mach_look_up(s))
        .expect("at least one standard macOS Mach service is reachable pre-sandbox");

    // Pre-warm CoreFoundation main bundle before entering Seatbelt.
    // SAFETY: CoreFoundation owns the returned bundle; no reference is kept.
    unsafe { CFBundleGetMainBundle() };

    // Redirect Metal's shader, modules, and gpuarchiver caches into the per-VM `cache_real/metal-cache`
    // directory strictly BEFORE `MTLCreateSystemDefaultDevice()` so the Seatbelt profile needs ZERO
    // rules (no read, no write, no `file-issue-extension`) anywhere under `<DARWIN_USER_CACHE_DIR>`.
    let metal_per_vm_cache = cache_real.join("metal-cache");
    let redirected = guesthouse_pvg_host::sandbox::redirect_metal_shader_cache(&metal_per_vm_cache);
    let writable = vec![cache_real.clone()];
    let darwin_cache = darwin_user_cache_dir().expect("Darwin user cache dir");
    let gpuarchiver_dir = darwin_cache.join("com.apple.gpuarchiver");
    let metal_cache_dir = darwin_cache.join("com.apple.metal");
    let metalfe_cache_dir = darwin_cache.join("com.apple.metalfe");
    fs::create_dir_all(&gpuarchiver_dir).unwrap();
    let _ = fs::create_dir_all(&metal_cache_dir);
    let _ = fs::create_dir_all(&metalfe_cache_dir);
    let gpuarchiver_real = fs::canonicalize(&gpuarchiver_dir).unwrap();
    let extension_only = if redirected { Vec::new() } else { vec![gpuarchiver_real.clone()] };

    // Enter pvg-host's Seatbelt sandbox with ONLY `writable` (per-VM) writable.
    let applied = jail::pvg_host_with_extension_roots(&writable, &[], &extension_only)
        .expect("pvg_host sandbox entry must succeed")
        .expect("sandbox must be active without GUESTHOUSE_JAIL=off");
    assert!(!applied.network && !applied.programs);
    assert!(is_sandboxed(std::process::id()), "process must report sandboxed");

    // --- Negative probes inside the sandbox ---
    assert!(refused(fs::read("/etc/passwd")), "/etc/passwd read must be denied");
    if let Some(home) = env::var_os("HOME") {
        let ssh = PathBuf::from(home).join(".ssh");
        assert!(refused(fs::read_dir(&ssh)), "$HOME/.ssh listing must be denied");
    }
    assert!(refused(fs::read(&outside_file)), "read outside cache dir must be denied");
    assert!(refused(fs::write(&outside_file, b"x")), "write outside cache dir must be denied");
    assert!(
        refused(fs::write(root_real.join("escape.txt"), b"x")),
        "creating file outside cache dir must be denied"
    );
    // Shared Metal shader caches under `<DARWIN_USER_CACHE_DIR>` must NOT be readable or writable.
    assert!(
        refused(fs::write(metal_cache_dir.join("poison.bin"), b"x")),
        "write to com.apple.metal must be denied"
    );
    assert!(refused(fs::read_dir(&metal_cache_dir)), "listing com.apple.metal must be denied");
    assert!(
        refused(fs::write(metalfe_cache_dir.join("poison.bin"), b"x")),
        "write to com.apple.metalfe must be denied"
    );
    assert!(refused(fs::read_dir(&metalfe_cache_dir)), "listing com.apple.metalfe must be denied");
    assert!(
        refused(fs::write(gpuarchiver_real.join("poison.bin"), b"x")),
        "direct write to com.apple.gpuarchiver must be denied"
    );
    assert!(
        refused(fs::read_dir(&gpuarchiver_real)),
        "direct listing of com.apple.gpuarchiver must be denied"
    );

    // When `MTLSetShaderCachePath` redirected Metal caches to `cache_real/metal-cache`, even
    // `sandbox_extension_issue_file` on `<DARWIN_USER_CACHE_DIR>/com.apple.gpuarchiver` is denied.
    // On the fallback path, literal issue succeeds for XPC but self-consume and subpath issue stay denied.
    let c_gpuarch = CString::new(gpuarchiver_real.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: static class and NUL-terminated path.
    let tok = unsafe {
        sandbox_extension_issue_file(c"com.apple.app-sandbox.read-write".as_ptr(), c_gpuarch.as_ptr(), 0)
    };
    if redirected {
        if !tok.is_null() {
            // SAFETY: allocated by `sandbox_extension_issue_file`.
            unsafe { libc::free(tok.cast()) };
            panic!("gpuarchiver extension issue must be denied when MTLSetShaderCachePath redirected caches");
        }
    } else {
        assert!(!tok.is_null(), "fallback literal gpuarchiver extension issue must succeed");
        // SAFETY: `tok` is NUL-terminated and malloc'd by `sandbox_extension_issue_file`.
        unsafe {
            let _ = sandbox_extension_consume(tok);
            libc::free(tok.cast());
        }
        assert!(
            refused(fs::write(gpuarchiver_real.join("poison-after-consume.bin"), b"x")),
            "self-consumed gpuarchiver extension must NOT grant write access"
        );
        assert!(
            refused(fs::read_dir(&gpuarchiver_real)),
            "self-consumed gpuarchiver extension must NOT grant listing access"
        );
    }
    let c_gpuarch_child =
        CString::new(gpuarchiver_real.join("child").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: static class and NUL-terminated path.
    let child_tok = unsafe {
        sandbox_extension_issue_file(
            c"com.apple.app-sandbox.read-write".as_ptr(),
            c_gpuarch_child.as_ptr(),
            0,
        )
    };
    if !child_tok.is_null() {
        // SAFETY: allocated by `sandbox_extension_issue_file`.
        unsafe { libc::free(child_tok.cast()) };
        panic!("subpath extension inside com.apple.gpuarchiver must be denied");
    }
    assert!(refused(TcpStream::connect(tcp_addr)), "TCP connect must be denied");
    assert!(refused(UdpSocket::bind(("127.0.0.1", 0))), "UDP bind must be denied");
    assert!(refused(Command::new("/usr/bin/true").status()), "posix_spawn/exec must be denied");
    // SAFETY: fork child exits immediately if fork ever unexpectedly succeeded.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: immediate exit with no heap/IO.
        unsafe { libc::_exit(0) };
    }
    assert!(
        pid == -1 && std::io::Error::last_os_error().kind() == ErrorKind::PermissionDenied,
        "fork must fail with EPERM"
    );
    assert!(
        !mach_look_up(foreign_service),
        "foreign Mach lookup ({foreign_service}) must be denied inside sandbox"
    );
    // `file-issue-extension` must be strictly scoped to writable cache dirs, never arbitrary paths.
    // SAFETY: both arguments are static NUL-terminated strings; null return requires no free.
    let ext = unsafe {
        sandbox_extension_issue_file(
            c"com.apple.app-sandbox.read-write".as_ptr(),
            c"/private/etc/passwd".as_ptr(),
            0,
        )
    };
    if !ext.is_null() {
        // SAFETY: `sandbox_extension_issue_file` allocates via malloc.
        unsafe { libc::free(ext.cast()) };
        panic!("sandbox_extension_issue_file for /private/etc/passwd must be denied");
    }
    drop(tcp_listener);

    // --- Positive probes inside the sandbox ---
    // 1. Shader/pipeline cache writes, renames, reads, and subdir creation inside `cache_real`.
    let sub = cache_real.join("shaders/v1");
    fs::create_dir_all(&sub).expect("create subdir inside allowed cache dir");
    let tmp_cache = sub.join("shader.tmp");
    let final_cache = sub.join("shader.bin");
    fs::write(&tmp_cache, b"compiled-shader-cache").expect("write inside cache dir");
    fs::rename(&tmp_cache, &final_cache).expect("rename inside cache dir");
    assert_eq!(fs::read(&final_cache).unwrap(), b"compiled-shader-cache");

    // 2. Metal device creation, shader compile (MTLCompilerService), IOSurface GPU rendering +
    //    pixel readback, and Metal 4 pipeline archive serialization into `cache_real`.
    let probe_info = guesthouse_pvg_host::sandbox::metal_sandbox_probe(&cache_real).expect(
        "Metal device, shader compilation, GPU rendering, and MTL4 archive must work under pvg_host sandbox",
    );
    if redirected {
        let entries = fs::read_dir(&metal_per_vm_cache)
            .expect("list per-VM metal-cache")
            .filter_map(Result::ok)
            .count();
        assert!(entries > 0, "per-VM metal-cache must receive Metal cache entries when redirected");
    }
    println!("T-JAIL-PVG Metal probe PASS (redirected={redirected}): {probe_info}");

    // Clean up inside cache dir (parent dir removal happens from unconfined parent or OS tmp).
    let _ = fs::remove_dir_all(&cache_real);
}

fn control_cmd(control: &Path, line: &str) -> String {
    let mut s = UnixStream::connect(control).expect("connect control socket");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
    writeln!(s, "{line}").unwrap();
    let mut reply = String::new();
    s.read_to_string(&mut reply).unwrap();
    reply.trim().to_owned()
}

fn run_binary_sandbox_check(jail_off: bool) {
    let root = env::temp_dir().join(format!("t-jail-pvg-bin-{}-{jail_off}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let frame_dir = root.join("frames");
    let outside_dir = root.join("outside");
    fs::create_dir_all(&frame_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    let sock = root.join("host.sock");
    let ctrl = root.join("control.sock");
    let frames_name = format!("guesthouse.test-jail-{}-{jail_off}", std::process::id());

    // Backing file for 1 MiB mock guest RAM containing an early framebuffer (64x64 BGRA).
    let ram_path = root.join("guest-ram.bin");
    let ram_len: u64 = 1024 * 1024;
    let ram_file =
        File::options().read(true).write(true).create(true).truncate(true).open(&ram_path).unwrap();
    ram_file.set_len(ram_len).unwrap();
    // Fill pixel (0,0) with BGRA (0x10, 0x20, 0x30, 0x00).
    let mut fb_bytes = vec![0u8; 64 * 64 * 4];
    for chunk in fb_bytes.as_chunks_mut::<4>().0 {
        chunk.copy_from_slice(&[0x10, 0x20, 0x30, 0x00]);
    }
    (&ram_file).write_all(&fb_bytes).unwrap();
    let (bell_r, _bell_w) = UnixStream::pair().unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_guesthouse-pvg-host"));
    cmd.env_remove("GUESTHOUSE_JAIL")
        .env("GUESTHOUSE_KOSM", "stub")
        .env("GUESTHOUSE_NO_FRAME_SYNC_BROKER", "1")
        .env(guesthouse_pvg_host::sandbox::ENV_FRAME_DIR, &frame_dir)
        .args([
            "--socket",
            sock.to_str().unwrap(),
            "--control",
            ctrl.to_str().unwrap(),
            "--frames",
            &frames_name,
            "--modes",
            "640x480@60",
        ])
        .stderr(Stdio::piped());
    if jail_off {
        cmd.env("GUESTHOUSE_JAIL", "off");
    }
    let mut child = cmd.spawn().expect("spawn guesthouse-pvg-host");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut qemu = loop {
        match UnixStream::connect(&sock) {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => {
                assert!(child.try_wait().unwrap().is_none(), "pvg-host exited before accepting");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let out = child.wait_with_output().unwrap();
                panic!("connect host.sock failed: {e}\nstderr:\n{}", String::from_utf8_lossy(&out.stderr));
            }
        }
    };
    qemu.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

    // Send QEMU greeting: HELLO(protocol=1, ranges=1), RANGE, read READY, send DOORBELL.
    const RAM_GPA: u64 = 0x4000_0000;
    send(&qemu, &wire_msg(1, 1, 1, 0, 0), None).unwrap();
    send(&qemu, &wire_msg(2, 0, RAM_GPA, ram_len, 0), Some(ram_file.as_fd())).unwrap();
    let mut ready = [0u8; MESSAGE_BYTES];
    qemu.read_exact(&mut ready).unwrap();
    assert_eq!(u32::from_le_bytes(ready[0..4].try_into().unwrap()), 0x82, "expected READY");
    send(&qemu, &wire_msg(6, 0, 0, 0, 0), Some(bell_r.as_fd())).unwrap();

    // Wait for control socket to answer `status` (which proves sandbox entry has completed).
    let status = loop {
        match UnixStream::connect(&ctrl) {
            Ok(_) => break control_cmd(&ctrl, "status"),
            Err(_) if Instant::now() < deadline => {
                assert!(child.try_wait().unwrap().is_none(), "pvg-host exited before control.sock ready");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let out = child.wait_with_output().unwrap();
                panic!("connect control.sock failed: {e}\nstderr:\n{}", String::from_utf8_lossy(&out.stderr));
            }
        }
    };
    assert!(status.starts_with("ok picture "), "unexpected status: {status}");

    // Verify sandbox state of live `guesthouse-pvg-host` process.
    let disabled = jail_off && cfg!(debug_assertions);
    assert_eq!(is_sandboxed(child.id()), !disabled, "pvg-host sandbox_check mismatch (jail_off={jail_off})");

    // Verify control socket `modes` works inside sandbox.
    let modes_reply = control_cmd(&ctrl, "modes 800x600@60");
    assert!(modes_reply.starts_with("ok "), "modes failed: {modes_reply}");

    // Send EARLY_FB (kind=9) so the exporter has a live 64x64 picture, then verify `frame`
    // writes succeed inside `GUESTHOUSE_PVG_FRAME_DIR` and fail outside when sandboxed.
    let size_word = 64u64 | (64u64 << 32);
    send(&qemu, &wire_msg(9, 0, RAM_GPA, size_word, 64 * 64 * 4), None).unwrap();
    let allowed_ppm = frame_dir.join("shot.ppm");
    let frame_deadline = Instant::now() + Duration::from_secs(3);
    let ok_reply = loop {
        let reply = control_cmd(&ctrl, &format!("frame {}", allowed_ppm.display()));
        if reply.starts_with("ok ") {
            break reply;
        }
        assert!(Instant::now() < frame_deadline, "early frame never became available: {reply}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(ok_reply, "ok 64 64");
    assert!(allowed_ppm.is_file(), "allowed PPM file must be written");

    if !disabled {
        let denied_ppm = outside_dir.join("escape.ppm");
        let denied_reply = control_cmd(&ctrl, &format!("frame {}", denied_ppm.display()));
        assert!(
            denied_reply.starts_with("error "),
            "frame write outside allowed dir must fail inside sandbox, got: {denied_reply}"
        );
        assert!(!denied_ppm.exists(), "denied PPM file must not be created");

        // Shared `<DARWIN_USER_CACHE_DIR>/com.ruxn.guesthouse.pvg-host` (including
        // `com.apple.gpuarchiver`) must NOT be writable by `guesthouse-pvg-host` (`SEC-W3C-05`).
        if let Some(darwin_cache) = darwin_user_cache_dir() {
            let bundle_cache = darwin_cache.join("com.ruxn.guesthouse.pvg-host");
            for target in [
                bundle_cache.join(format!("escape-{}.ppm", std::process::id())),
                bundle_cache.join("com.apple.gpuarchiver").join(format!("escape-{}.ppm", std::process::id())),
            ] {
                let reply = control_cmd(&ctrl, &format!("frame {}", target.display()));
                assert!(
                    reply.starts_with("error "),
                    "pvg-host must not write into shared Darwin cache {}: got {reply}",
                    target.display()
                );
                assert!(!target.exists(), "shared Darwin cache file must not be created");
            }
        }
    }

    // Verify QEMU RESET (kind=5) still gets Reply(0) inside the sandbox.
    send(&qemu, &wire_msg(5, 0, 0, 0, 0), None).unwrap();
    let mut reset_reply = [0u8; MESSAGE_BYTES];
    qemu.read_exact(&mut reset_reply).unwrap();
    assert_eq!(u32::from_le_bytes(reset_reply[0..4].try_into().unwrap()), 0x80, "expected Reply");

    // Close QEMU socket -> pvg-host (and its keeper) exit cleanly.
    drop(qemu);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "pvg-host exited abnormally: {:?}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    if disabled {
        assert!(
            stderr.contains("running without a sandbox (GUESTHOUSE_JAIL=off)"),
            "expected opt-out notice in stderr:\n{stderr}"
        );
    } else {
        assert!(stderr.contains("sandboxed, everything else refused:"), "expected sandbox log:\n{stderr}");
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn t_jail_pvg_binary_enters_sandbox_and_serves() {
    run_binary_sandbox_check(false);
}

#[test]
fn t_jail_pvg_binary_honors_jail_off_in_debug() {
    run_binary_sandbox_check(true);
}

#[test]
fn t_jail_pvg_per_vm_archive_isolation_blocks_sibling_vm_and_parent_kosm() {
    const NAME: &str = "t_jail_pvg_per_vm_archive_isolation_blocks_sibling_vm_and_parent_kosm";
    if env::var(CHILD_VAR).as_deref() != Ok(NAME) {
        run_in_child(NAME);
        return;
    }

    let root = PathBuf::from(env::var_os(ROOT_VAR).expect("ROOT_VAR set by parent"));
    let support = root.join("support");
    let vm_a_dir = guesthouse_pvg_host::sandbox::archive_dir_for_vm(&support, "vm-a");
    let vm_b_dir = guesthouse_pvg_host::sandbox::archive_dir_for_vm(&support, "vm-b");
    fs::create_dir_all(&vm_a_dir).unwrap();
    fs::create_dir_all(&vm_b_dir).unwrap();
    let vm_b_archive = vm_b_dir.join("kosm-pipelines.mtl4archive");
    let parent_shared = support.join("kosm/shared.mtl4archive");
    fs::write(&vm_b_archive, b"vm-b-secret-archive").unwrap();
    fs::write(&parent_shared, b"legacy-shared").unwrap();

    let vm_a_real = fs::canonicalize(&vm_a_dir).unwrap();
    let vm_b_real = fs::canonicalize(&vm_b_archive).unwrap();
    let parent_real = fs::canonicalize(&parent_shared).unwrap();

    // Confine process strictly to VM A's per-VM archive directory (NOT parent `kosm`).
    let _applied = jail::pvg_host(std::slice::from_ref(&vm_a_real), &[])
        .expect("pvg_host sandbox entry must succeed")
        .expect("sandbox must be active");
    assert!(is_sandboxed(std::process::id()));

    // VM A can read, write, and issue sandbox extensions for its own archive.
    let vm_a_archive = vm_a_real.join("kosm-pipelines.mtl4archive");
    fs::write(&vm_a_archive, b"vm-a-archive").expect("VM A must write its own archive");
    assert_eq!(fs::read(&vm_a_archive).unwrap(), b"vm-a-archive");
    let c_a = CString::new(vm_a_archive.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: static class and NUL-terminated path; returned malloc'd token freed below.
    let ext_a = unsafe {
        sandbox_extension_issue_file(c"com.apple.app-sandbox.read-write".as_ptr(), c_a.as_ptr(), 0)
    };
    assert!(!ext_a.is_null(), "VM A must be able to issue extension for its own archive");
    // SAFETY: allocated by `sandbox_extension_issue_file`.
    unsafe { libc::free(ext_a.cast()) };

    // VM A is strictly denied reading, writing, listing, or issuing extensions for VM B or parent `kosm`.
    assert!(refused(fs::read(&vm_b_real)), "VM A must not read VM B archive");
    assert!(refused(fs::write(&vm_b_real, b"poison")), "VM A must not write VM B archive");
    assert!(refused(fs::read_dir(vm_b_real.parent().unwrap())), "VM A must not list VM B folder");
    assert!(refused(fs::read(&parent_real)), "VM A must not read parent kosm folder");
    assert!(refused(fs::write(&parent_real, b"poison")), "VM A must not write parent kosm folder");

    let c_b = CString::new(vm_b_real.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: static class and NUL-terminated path.
    let ext_b = unsafe {
        sandbox_extension_issue_file(c"com.apple.app-sandbox.read-write".as_ptr(), c_b.as_ptr(), 0)
    };
    if !ext_b.is_null() {
        // SAFETY: allocated by `sandbox_extension_issue_file`.
        unsafe { libc::free(ext_b.cast()) };
        panic!("VM A must not issue file extension for VM B archive");
    }
}

#[test]
fn t_jail_pvg_allows_seccode_validity_via_trustd() {
    const NAME: &str = "t_jail_pvg_allows_seccode_validity_via_trustd";
    if env::var(CHILD_VAR).as_deref() != Ok(NAME) {
        run_in_child(NAME);
        return;
    }

    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: *const c_void,
            buffer: *const u8,
            buf_len: isize,
            is_directory: u8,
        ) -> *const c_void;
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn SecStaticCodeCreateWithPath(
            path: *const c_void,
            flags: u32,
            static_code: *mut *const c_void,
        ) -> i32;
        fn SecRequirementCreateWithString(
            text: *const c_void,
            flags: u32,
            requirement: *mut *const c_void,
        ) -> i32;
        fn SecStaticCodeCheckValidity(
            static_code: *const c_void,
            flags: u32,
            requirement: *const c_void,
        ) -> i32;
    }
    const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    let root = PathBuf::from(env::var_os(ROOT_VAR).expect("ROOT_VAR set by parent"));
    let cache_dir = root.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();
    let cache_real = fs::canonicalize(&cache_dir).unwrap();

    // Enter pvg-host's Seatbelt sandbox with `/usr/bin` readable so we can verify an
    // Apple-signed binary through `trustd` even in unsigned CI builds.
    let _applied = jail::pvg_host(&[cache_real], &[PathBuf::from("/usr/bin")])
        .expect("pvg_host sandbox entry must succeed")
        .expect("sandbox must be active");
    assert!(is_sandboxed(std::process::id()), "process must report sandboxed");
    assert!(
        mach_look_up(jail::TRUSTD_AGENT_SERVICE),
        "pvg_host sandbox must permit lookup of {}",
        jail::TRUSTD_AGENT_SERVICE
    );

    let target = b"/usr/bin/true";
    // SAFETY: valid static paths/strings; every non-null CF object is released before return.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            std::ptr::null(),
            target.as_ptr(),
            target.len().cast_signed(),
            0,
        );
        assert!(!url.is_null(), "CFURLCreateFromFileSystemRepresentation failed");
        let mut code: *const c_void = std::ptr::null();
        let create_rc = SecStaticCodeCreateWithPath(url, 0, &raw mut code);
        CFRelease(url);
        assert_eq!(create_rc, 0, "SecStaticCodeCreateWithPath failed: {create_rc}");

        let req_text =
            CFStringCreateWithCString(std::ptr::null(), c"anchor apple".as_ptr(), CF_STRING_ENCODING_UTF8);
        assert!(!req_text.is_null(), "CFStringCreateWithCString failed");
        let mut req: *const c_void = std::ptr::null();
        let req_rc = SecRequirementCreateWithString(req_text, 0, &raw mut req);
        CFRelease(req_text);
        assert_eq!(req_rc, 0, "SecRequirementCreateWithString failed: {req_rc}");

        let valid_rc = SecStaticCodeCheckValidity(code, 0, req);
        CFRelease(req);
        CFRelease(code);
        assert_eq!(valid_rc, 0, "SecStaticCodeCheckValidity failed inside pvg_host sandbox: {valid_rc}");
    }
    println!("T-JAIL-PVG trustd SecStaticCodeCheckValidity ok");
}
