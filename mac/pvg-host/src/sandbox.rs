// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Seatbelt sandbox setup for `guesthouse-pvg-host` (`SEC-RT-01`).
//!
//! Entered after initial startup (frame publisher & vdec Mach check-ins, `libkosm_host.dylib`
//! `dlopen`, QEMU greeting & keeper spawn, control socket bind, and Metal device warm-up) and
//! strictly before any untrusted guest command stream is consumed.

use crate::bypass::{self, Taker};
use crate::own;
use crate::process::Options;
use guesthouse_helper_mac::environment;
use std::ffi::{CStr, CString, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const BUNDLE_ID: &str = "com.ruxn.guesthouse.pvg-host";
const GPUARCHIVER_SUBDIR: &str = "com.apple.gpuarchiver";
/// Maximum length of a sanitized per-VM archive directory identifier.
pub const MAX_VM_ID_LEN: usize = 64;
/// Fallback per-VM identifier used only when neither `--frames` nor `--socket` supplies any raw
/// non-empty identity at all.
pub const DEFAULT_VM_ID: &str = "default";

static ACTIVE_VM_ID: Mutex<Option<String>> = Mutex::new(None);

/// Computes the first 8 bytes of FIPS 180-4 SHA-256 over `domain || data`, formatted as
/// `vm-<16 lowercase hex chars>`.
fn hashed_vm_id(domain: &[u8], data: &[u8]) -> String {
    let digest = sha256_two(domain, data);
    let mut out = String::with_capacity(3 + 16);
    out.push_str("vm-");
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Minimal FIPS 180-4 SHA-256 over `a || b` with zero external crate dependencies.
fn sha256_two(a: &[u8], b: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut state: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut buf = Vec::with_capacity(a.len() + b.len() + 72);
    buf.extend_from_slice(a);
    buf.extend_from_slice(b);
    let bit_len = (buf.len() as u64).wrapping_mul(8);
    buf.push(0x80);
    while (buf.len() % 64) != 56 {
        buf.push(0);
    }
    buf.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in buf.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a0, mut b0, mut c0, mut d0, mut e0, mut f0, mut g0, mut h0] = state;
        for i in 0..64 {
            let s1 = e0.rotate_right(6) ^ e0.rotate_right(11) ^ e0.rotate_right(25);
            let ch = (e0 & f0) ^ ((!e0) & g0);
            let t1 = h0.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a0.rotate_right(2) ^ a0.rotate_right(13) ^ a0.rotate_right(22);
            let maj = (a0 & b0) ^ (a0 & c0) ^ (b0 & c0);
            let t2 = s0.wrapping_add(maj);
            h0 = g0;
            g0 = f0;
            f0 = e0;
            e0 = d0.wrapping_add(t1);
            d0 = c0;
            c0 = b0;
            b0 = a0;
            a0 = t1.wrapping_add(t2);
        }
        for (s, delta) in state.iter_mut().zip([a0, b0, c0, d0, e0, f0, g0, h0]) {
            *s = s.wrapping_add(delta);
        }
    }

    let mut out = [0u8; 32];
    for (slot, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *slot = word.to_be_bytes();
    }
    out
}

/// Validates a candidate per-VM identifier for path-traversal-proof directory isolation.
///
/// Only ASCII `[A-Za-z0-9._-]` characters (1..=64 chars) are permitted; empty strings, `.`,
/// `..`, embedded `..`, and any path separators or special characters are rejected.
pub fn sanitize_vm_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_VM_ID_LEN {
        return None;
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return None;
    }
    if !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Normalizes a raw per-VM identifier into a safe directory component: passes clean ASCII IDs
/// through verbatim, hashes non-empty unusual/traversal/overlong IDs deterministically into
/// `vm-<16hex>` (`SEC-W3D-04`), and falls back to [`DEFAULT_VM_ID`] only when completely empty.
fn normalize_vm_id(raw: &str) -> String {
    if let Some(id) = sanitize_vm_id(raw) {
        return id;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() { DEFAULT_VM_ID.to_owned() } else { hashed_vm_id(b"id:", trimmed.as_bytes()) }
}

/// Derives a safe per-VM identifier from `--frames <name>` (stripping a leading `guesthouse.`
/// prefix) or, when `--frames` is absent/empty, from `--socket <run_dir>/host.sock`.
///
/// Any non-empty `--frames` candidate that does not pass [`sanitize_vm_id`] (e.g. spaces,
/// non-ASCII characters, `..`, or `> 64` bytes) is deterministically hashed into `vm-<16hex>`
/// rather than falling through to `socket`'s parent basename (which is often a shared `"run"`
/// folder) or colliding onto `"default"` (`SEC-W3D-04`).
pub fn derive_vm_id(frames: Option<&str>, socket: &Path) -> String {
    derive_vm_id_with_origin(frames, socket).0
}

fn derive_vm_id_with_origin(frames: Option<&str>, socket: &Path) -> (String, bool) {
    if let Some(name) = frames {
        let candidate = name.strip_prefix("guesthouse.").unwrap_or(name).trim();
        if !candidate.is_empty() {
            return match sanitize_vm_id(candidate) {
                Some(id) => (id, false),
                None => (hashed_vm_id(b"frames:", candidate.as_bytes()), true),
            };
        }
    }
    if let Some(dir_name) = socket.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str())
        && let Some(id) = sanitize_vm_id(dir_name)
    {
        return (id, false);
    }
    let basis =
        socket.parent().filter(|p| !p.as_os_str().is_empty() && *p != Path::new("/")).unwrap_or(socket);
    if !basis.as_os_str().is_empty() && basis != Path::new("/") {
        return (hashed_vm_id(b"socket:", basis.as_os_str().as_bytes()), true);
    }
    (DEFAULT_VM_ID.to_owned(), false)
}

/// Records the active per-VM identifier for this `guesthouse-pvg-host` process.
pub(crate) fn set_active_vm_id(vm_id: String) {
    let safe = normalize_vm_id(&vm_id);
    *ACTIVE_VM_ID.lock().unwrap_or_else(|p| p.into_inner()) = Some(safe);
}

/// Returns the active per-VM identifier for this `guesthouse-pvg-host` process (default `"default"`).
pub(crate) fn active_vm_id() -> String {
    ACTIVE_VM_ID.lock().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(|| DEFAULT_VM_ID.to_owned())
}

/// Returns the per-VM writable pipeline archive folder `<support>/kosm/machines/<vm_id>`.
pub fn archive_dir_for_vm(support_dir: &Path, vm_id: &str) -> PathBuf {
    let safe = normalize_vm_id(vm_id);
    support_dir.join("kosm").join("machines").join(safe)
}

/// Optional development env var naming a writable folder for `control.sock`'s `frame PATH`.
pub const ENV_FRAME_DIR: &str = "GUESTHOUSE_PVG_FRAME_DIR";
/// Optional development env vars used by `libkosm_host.dylib` for debug trace/pipeline dumps.
const ENV_KOSM_DUMP: &str = "GUESTHOUSE_KOSM_DUMP";
const ENV_KOSM_PIPELINE_DUMP: &str = "GUESTHOUSE_KOSM_PIPELINE_DUMP";

unsafe extern "C" {
    fn CFBundleGetMainBundle() -> *const c_void;
    fn pvg_set_metal_shader_cache_path(cache_dir: *const libc::c_char) -> bool;
    fn pvg_metal_sandbox_probe(
        cache_dir: *const libc::c_char,
        out_info: *mut libc::c_char,
        out_info_len: usize,
        err: *mut libc::c_char,
        err_len: usize,
    ) -> bool;
}

/// Redirects Apple's Metal shader, modules, and `gpuarchiver` caches into `cache_dir` using
/// `MTLSetShaderCachePath` when available. Must be called strictly before
/// `MTLCreateSystemDefaultDevice()`.
pub fn redirect_metal_shader_cache(cache_dir: &Path) -> bool {
    if std::fs::DirBuilder::new().recursive(true).mode(0o700).create(cache_dir).is_err() {
        return false;
    }
    let resolved = std::fs::canonicalize(cache_dir).unwrap_or_else(|_| cache_dir.to_path_buf());
    let Ok(cdir) = CString::new(resolved.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `cdir` is NUL-terminated for the duration of the call.
    unsafe { pvg_set_metal_shader_cache_path(cdir.as_ptr()) }
}

/// Runs an empirical Metal device, shader compiler, IOSurface render, and Metal 4 pipeline
/// archive probe inside the current process (intended for `T-JAIL-PVG` integration tests).
pub fn metal_sandbox_probe(cache_dir: &Path) -> Result<String, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let cdir = CString::new(cache_dir.as_os_str().as_bytes()).map_err(|_| "NUL in cache_dir".to_owned())?;
    let mut info = [0u8; 256];
    let mut err = [0u8; 512];
    // SAFETY: `cdir` is NUL-terminated; `info` and `err` are writable buffers of the passed sizes.
    let ok = unsafe {
        pvg_metal_sandbox_probe(
            cdir.as_ptr(),
            info.as_mut_ptr().cast(),
            info.len(),
            err.as_mut_ptr().cast(),
            err.len(),
        )
    };
    if ok {
        // SAFETY: `pvg_metal_sandbox_probe` NUL-terminates `info` on success.
        Ok(unsafe { CStr::from_ptr(info.as_ptr().cast()) }.to_string_lossy().into_owned())
    } else {
        // SAFETY: `pvg_metal_sandbox_probe` NUL-terminates `err` on failure.
        Err(unsafe { CStr::from_ptr(err.as_ptr().cast()) }.to_string_lossy().into_owned())
    }
}

/// Initializes CoreFoundation's main bundle and the default Metal device + command queue while
/// startup paths are still accessible, before entering the Seatbelt sandbox.
pub(crate) fn warm_up_metal() -> Option<own::Queue> {
    // IOSurface and Metal expect the main bundle to be cached even when running a build under
    // `$HOME` outside `/Applications`.
    // SAFETY: CoreFoundation owns the returned bundle; we retain no reference to it.
    unsafe { CFBundleGetMainBundle() };
    own::Queue::new()
}

/// Pre-sandbox paths and per-VM Metal cache state prepared before `warm_up_metal()`.
pub(crate) struct Prepared {
    writable: Vec<PathBuf>,
    readonly: Vec<PathBuf>,
    extension_only: Vec<PathBuf>,
}

/// Derives the per-VM identifier, creates the per-VM pipeline archive directory, and redirects
/// Metal's shader/modules/gpuarchiver caches into `<archive_dir>/metal-cache` **strictly before**
/// [`warm_up_metal`] calls `MTLCreateSystemDefaultDevice()`.
///
/// When `MTLSetShaderCachePath` succeeds (macOS 27.3+), `extension_only` is empty and the Seatbelt
/// profile grants **zero** rules of any kind on `<DARWIN_USER_CACHE_DIR>`. Only if a future OS
/// release omits `MTLSetShaderCachePath` does it fall back to literal-only `file-issue-extension`
/// on `com.apple.gpuarchiver` (still zero read-data / write access).
pub(crate) fn prepare(taker: &Taker, options: &Options) -> Prepared {
    let (vm_id, hashed) = derive_vm_id_with_origin(options.frames.as_deref(), &options.socket);
    if hashed {
        eprintln!("pvg-host: using hashed per-VM archive identifier {vm_id}");
    }
    set_active_vm_id(vm_id);
    let (writable, redirected) = collect_writable_dirs(taker);
    let readonly = collect_readonly_dirs();
    let extension_only = if redirected { Vec::new() } else { collect_extension_only_dirs() };
    Prepared { writable, readonly, extension_only }
}

/// Enters `guesthouse-pvg-host`'s Seatbelt sandbox using the paths prepared by [`prepare`].
///
/// Honors `GUESTHOUSE_JAIL=off` in development builds only (via `guesthouse_jail::macos::wanted`).
/// Fails closed if the sandbox is enabled and cannot be entered.
pub(crate) fn enter(prepared: Prepared) -> io::Result<()> {
    match guesthouse_helper_mac::jail::pvg_host_with_extension_roots(
        &prepared.writable,
        &prepared.readonly,
        &prepared.extension_only,
    ) {
        Ok(Some(applied)) => {
            eprintln!("pvg-host: {applied}");
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(why) => Err(io::Error::other(format!("sandbox refused: {why}"))),
    }
}

fn collect_writable_dirs(taker: &Taker) -> (Vec<PathBuf>, bool) {
    let mut dirs = Vec::new();
    let mut redirected = false;
    let mut add_dir = |dir: PathBuf| {
        if std::fs::create_dir_all(&dir).is_ok() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    if let Some(archive_dir) = bypass::prepare_archive(taker) {
        redirected = redirect_metal_shader_cache(&archive_dir.join("metal-cache"));
        add_dir(archive_dir);
    }
    if let Some(frame_dir) = dev_dir_env(ENV_FRAME_DIR, false) {
        add_dir(frame_dir);
    }
    if let Some(dump_dir) = dev_dir_env(ENV_KOSM_DUMP, true) {
        add_dir(dump_dir);
    }
    if let Some(pl_dump_dir) = dev_dir_env(ENV_KOSM_PIPELINE_DUMP, false) {
        add_dir(pl_dump_dir);
    }
    (dirs, redirected)
}

/// Returns the extension-only staging directory needed by `MTL4PipelineDataSetSerializer`
/// (`<DARWIN_USER_CACHE_DIR>/com.ruxn.guesthouse.pvg-host/com.apple.gpuarchiver`).
///
/// The directory is pre-created before sandbox entry and granted ONLY `file-read-metadata` +
/// literal-only `file-issue-extension` (zero `file-read-data`, zero `file-write*`, zero access to
/// `com.apple.metal` or `com.apple.metalfe`).
fn collect_extension_only_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(gpuarchiver) = darwin_gpuarchiver_cache_dir()
        && std::fs::create_dir_all(&gpuarchiver).is_ok()
    {
        dirs.push(std::fs::canonicalize(&gpuarchiver).unwrap_or(gpuarchiver));
    }
    dirs
}

fn collect_readonly_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(contents) = app_bundle_contents_dir(&exe)
    {
        dirs.push(contents);
    }
    dirs
}

/// Returns `.../Contents` if `exe` lives inside `.../<App>.app/Contents/Helpers/<exe>`, so
/// `rmframes`'s `SecCodeCheckValidity` can read sibling helpers' code signatures inside the same
/// signed bundle.
fn app_bundle_contents_dir(exe: &Path) -> Option<PathBuf> {
    let helpers = exe.parent()?;
    if helpers.file_name()? != "Helpers" {
        return None;
    }
    let contents = helpers.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    contents.is_dir().then(|| contents.to_path_buf())
}

/// Returns `<DARWIN_USER_CACHE_DIR>/com.ruxn.guesthouse.pvg-host/com.apple.gpuarchiver`, the
/// single literal directory for which `Metal.framework` issues an XPC sandbox extension to
/// `com.apple.MTLCompilerService` during `MTL4PipelineDataSetSerializer` capture.
fn darwin_gpuarchiver_cache_dir() -> Option<PathBuf> {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: `buf` is a writable buffer of length `PATH_MAX` for `confstr`.
    let len = unsafe {
        libc::confstr(libc::_CS_DARWIN_USER_CACHE_DIR, buf.as_mut_ptr().cast::<libc::c_char>(), buf.len())
    };
    if len == 0 || len > buf.len() {
        return None;
    }
    let base = CStr::from_bytes_until_nul(&buf).ok()?.to_str().ok()?;
    (!base.is_empty()).then(|| PathBuf::from(base).join(BUNDLE_ID).join(GPUARCHIVER_SUBDIR))
}

/// Reads an optional development path variable. When `parent_of_prefix` is true (e.g. a file
/// prefix like `GUESTHOUSE_KOSM_DUMP`), grants its parent folder instead of the prefix itself.
fn dev_dir_env(name: &str, parent_of_prefix: bool) -> Option<PathBuf> {
    let value = environment::development(name)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    if parent_of_prefix {
        path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
    } else {
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_bundle_contents_detected_only_for_helpers_inside_contents() {
        let root = std::env::temp_dir().join(format!("pvg-sandbox-bundle-{}", std::process::id()));
        let helpers = root.join("Demo.app/Contents/Helpers");
        std::fs::create_dir_all(&helpers).unwrap();
        let exe = helpers.join("guesthouse-pvg-host");
        assert_eq!(app_bundle_contents_dir(&exe), Some(root.join("Demo.app/Contents")));
        assert_eq!(app_bundle_contents_dir(&root.join("target/debug/guesthouse-pvg-host")), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn darwin_gpuarchiver_cache_dir_is_scoped_to_bundle_gpuarchiver_only() {
        let dir = darwin_gpuarchiver_cache_dir().expect("Darwin user cache dir");
        assert!(dir.is_absolute());
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some(GPUARCHIVER_SUBDIR));
        assert_eq!(dir.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()), Some(BUNDLE_ID));
    }

    #[test]
    fn sha256_matches_nist_test_vector() {
        assert_eq!(hashed_vm_id(b"", b"abc"), "vm-ba7816bf8f01cfea");
    }

    #[test]
    fn vm_id_derivation_hashing_and_path_traversal_isolation() {
        let sock = Path::new("/tmp/Machines/shared-run/run/host.sock");
        assert_eq!(derive_vm_id(Some("guesthouse.lane1"), sock), "lane1");
        assert_eq!(derive_vm_id(Some("guesthouse.win11_arm64-2.0"), sock), "win11_arm64-2.0");
        assert_eq!(derive_vm_id(Some("custom.id"), sock), "custom.id");

        // Exact 64-char valid identifier is accepted verbatim.
        let max_valid = "a".repeat(MAX_VM_ID_LEN);
        assert_eq!(sanitize_vm_id(&max_valid), Some(max_valid.clone()));
        assert_eq!(derive_vm_id(Some(&format!("guesthouse.{max_valid}")), sock), max_valid);

        // Empty frames after stripping `guesthouse.` falls through to sanitized socket parent.
        assert_eq!(
            derive_vm_id(Some("guesthouse."), Path::new("/tmp/run/lane-fallback/host.sock")),
            "lane-fallback"
        );
        assert_eq!(derive_vm_id(Some(""), Path::new("/tmp/run/lane-fallback/host.sock")), "lane-fallback");
        assert_eq!(derive_vm_id(None, Path::new("/tmp/run/fedora/host.sock")), "fedora");

        // Unusual, non-ASCII, overlong, or traversal frame IDs hash deterministically into
        // distinct `vm-<16hex>` IDs instead of colliding on `default` or a shared `run` parent.
        let mut seen = std::collections::HashSet::new();
        let overlong_a = format!("{}a", "x".repeat(MAX_VM_ID_LEN));
        let overlong_b = format!("{}b", "x".repeat(MAX_VM_ID_LEN));
        // `"guesthouse..."` strips `"guesthouse."` -> `".."`, matching raw `".."`.
        assert_eq!(derive_vm_id(Some("guesthouse..."), sock), derive_vm_id(Some(".."), sock));
        for unusual in [
            "guesthouse.My VM A",
            "guesthouse.My VM B",
            "guesthouse.büro",
            "guesthouse.café",
            "guesthouse.../vm-a",
            "guesthouse.../vm-b",
            "../etc/passwd",
            "a/b",
            "a\\b",
            "foo..bar",
            "foo..baz",
            ".",
            "..",
            "quote\"name",
            overlong_a.as_str(),
            overlong_b.as_str(),
        ] {
            let derived = derive_vm_id(Some(unusual), sock);
            assert!(derived.starts_with("vm-") && derived.len() == 19, "unusual={unusual:?} -> {derived}");
            assert_eq!(sanitize_vm_id(&derived), Some(derived.clone()));
            assert_ne!(derived, DEFAULT_VM_ID);
            assert_ne!(derived, "run");
            assert_eq!(derived, derive_vm_id(Some(unusual), sock), "hash must be deterministic");
            assert!(seen.insert(derived), "distinct unusual IDs must not collide: {unusual:?}");
        }

        // Unsanitizable socket parent directories with `frames = None` also hash distinctly.
        let bad_sock_a = derive_vm_id(None, Path::new("/tmp/VM A/host.sock"));
        let bad_sock_b = derive_vm_id(None, Path::new("/tmp/VM B/host.sock"));
        assert!(bad_sock_a.starts_with("vm-") && bad_sock_b.starts_with("vm-"));
        assert_ne!(bad_sock_a, bad_sock_b);

        // Only genuinely empty identity falls back to `DEFAULT_VM_ID`.
        assert_eq!(derive_vm_id(None, Path::new("")), DEFAULT_VM_ID);
        assert_eq!(derive_vm_id(None, Path::new("/")), DEFAULT_VM_ID);
    }

    #[test]
    fn distinct_vms_receive_isolated_sandbox_archive_roots_without_shared_darwin_cache_write() {
        let support = Path::new("/private/tmp/gh-support");
        let dir_a = archive_dir_for_vm(support, "vm-a");
        let dir_b = archive_dir_for_vm(support, "vm-b");
        let gpuarch = darwin_gpuarchiver_cache_dir().expect("gpuarchiver dir");
        assert_eq!(dir_a, support.join("kosm/machines/vm-a"));
        assert_eq!(dir_b, support.join("kosm/machines/vm-b"));
        assert_ne!(dir_a, dir_b);

        let profile_a = guesthouse_helper_mac::jail::pvg_host_plan_with_extension_roots(
            std::slice::from_ref(&dir_a),
            &[],
            std::slice::from_ref(&gpuarch),
        )
        .profile();
        let profile_b = guesthouse_helper_mac::jail::pvg_host_plan_with_extension_roots(
            std::slice::from_ref(&dir_b),
            &[],
            std::slice::from_ref(&gpuarch),
        )
        .profile();

        let param_for = |profile: &[(String, Vec<u8>)], target: &Path| -> Option<String> {
            profile
                .iter()
                .find(|(k, v)| k.starts_with("PATH") && v.as_slice() == target.as_os_str().as_bytes())
                .map(|(k, _)| k.clone())
        };

        // VM A grants subpath read/write/file-issue-extension ONLY for vm-a, never parent `kosm` or `vm-b`.
        let p_a = param_for(&profile_a.parameters, &dir_a).expect("vm-a param");
        assert!(profile_a.text.contains(&format!("(allow file-write* (subpath (param \"{p_a}\")))")));
        assert!(
            profile_a.text.contains(&format!("(allow file-issue-extension (subpath (param \"{p_a}\")))"))
        );
        assert!(param_for(&profile_a.parameters, &dir_b).is_none(), "vm-a plan must not mention vm-b");
        if let Some(p_kosm) = param_for(&profile_a.parameters, &support.join("kosm")) {
            assert!(
                !profile_a.text.contains(&format!("(allow file-write* (subpath (param \"{p_kosm}\")))")),
                "parent kosm dir must never get write access"
            );
            assert!(
                !profile_a
                    .text
                    .contains(&format!("(allow file-issue-extension (subpath (param \"{p_kosm}\")))")),
                "parent kosm dir must never get file-issue-extension"
            );
        }

        // `com.apple.gpuarchiver` receives ONLY literal metadata + literal file-issue-extension;
        // ZERO read-data, ZERO write*, and ZERO bundle-parent write access.
        let p_g = param_for(&profile_a.parameters, &gpuarch).expect("gpuarchiver param");
        assert!(profile_a.text.contains(&format!("(allow file-read-metadata (literal (param \"{p_g}\")))")));
        assert!(
            profile_a.text.contains(&format!("(allow file-issue-extension (literal (param \"{p_g}\")))"))
        );
        assert!(!profile_a.text.contains(&format!("(allow file-read* (subpath (param \"{p_g}\")))")));
        assert!(!profile_a.text.contains(&format!("(allow file-write* (subpath (param \"{p_g}\")))")));
        if let Some(p_bundle) = param_for(&profile_a.parameters, gpuarch.parent().unwrap()) {
            assert!(
                !profile_a.text.contains(&format!("(allow file-write* (subpath (param \"{p_bundle}\")))"))
            );
            assert!(
                !profile_a.text.contains(&format!("(allow file-read* (subpath (param \"{p_bundle}\")))"))
            );
        }

        // VM B grants subpath read/write/file-issue-extension ONLY for vm-b, never `vm-a`.
        let p_b = param_for(&profile_b.parameters, &dir_b).expect("vm-b param");
        assert!(profile_b.text.contains(&format!("(allow file-write* (subpath (param \"{p_b}\")))")));
        assert!(param_for(&profile_b.parameters, &dir_a).is_none(), "vm-b plan must not mention vm-a");
    }
}
