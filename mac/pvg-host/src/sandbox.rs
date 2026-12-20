// SPDX-License-Identifier: GPL-2.0-or-later
//! Seatbelt sandbox setup for `guesthouse-pvg-host` (`SEC-RT-01`).
//!
//! Entered after initial startup (frame publisher & vdec Mach check-ins, `libkosm_host.dylib`
//! `dlopen`, QEMU greeting & keeper spawn, control socket bind, and Metal device warm-up) and
//! strictly before any untrusted guest command stream is consumed.

use crate::bypass::{self, Taker};
use crate::own;
use crate::process::Options;
use guesthouse_helper_mac::environment;
use std::ffi::{CStr, c_void};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const BUNDLE_ID: &str = "com.ruxn.guesthouse.pvg-host";
/// Maximum length of a sanitized per-VM archive directory identifier.
pub const MAX_VM_ID_LEN: usize = 64;
/// Fallback per-VM identifier when neither `--frames` nor `--socket` yields a valid name.
pub const DEFAULT_VM_ID: &str = "default";

static ACTIVE_VM_ID: Mutex<Option<String>> = Mutex::new(None);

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

/// Derives a sanitized per-VM identifier from `--frames <name>` (stripping a leading
/// `guesthouse.` prefix) or, failing that, `--socket <run_dir>/host.sock`'s parent directory
/// basename, falling back to [`DEFAULT_VM_ID`].
pub fn derive_vm_id(frames: Option<&str>, socket: &Path) -> String {
    if let Some(name) = frames {
        let candidate = name.strip_prefix("guesthouse.").unwrap_or(name);
        if let Some(id) = sanitize_vm_id(candidate) {
            return id;
        }
    }
    if let Some(dir_name) = socket.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str())
        && let Some(id) = sanitize_vm_id(dir_name)
    {
        return id;
    }
    DEFAULT_VM_ID.to_owned()
}

/// Records the active per-VM identifier for this `guesthouse-pvg-host` process.
pub(crate) fn set_active_vm_id(vm_id: String) {
    let safe = sanitize_vm_id(&vm_id).unwrap_or_else(|| DEFAULT_VM_ID.to_owned());
    *ACTIVE_VM_ID.lock().unwrap_or_else(|p| p.into_inner()) = Some(safe);
}

/// Returns the active per-VM identifier for this `guesthouse-pvg-host` process (default `"default"`).
pub(crate) fn active_vm_id() -> String {
    ACTIVE_VM_ID.lock().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(|| DEFAULT_VM_ID.to_owned())
}

/// Returns the per-VM writable pipeline archive folder `<support>/kosm/machines/<vm_id>`.
pub fn archive_dir_for_vm(support_dir: &Path, vm_id: &str) -> PathBuf {
    let safe = sanitize_vm_id(vm_id).unwrap_or_else(|| DEFAULT_VM_ID.to_owned());
    support_dir.join("kosm").join("machines").join(safe)
}

/// Optional development env var naming a writable folder for `control.sock`'s `frame PATH`.
pub const ENV_FRAME_DIR: &str = "GUESTHOUSE_PVG_FRAME_DIR";
/// Optional development env vars used by `libkosm_host.dylib` for debug trace/pipeline dumps.
const ENV_KOSM_DUMP: &str = "GUESTHOUSE_KOSM_DUMP";
const ENV_KOSM_PIPELINE_DUMP: &str = "GUESTHOUSE_KOSM_PIPELINE_DUMP";

unsafe extern "C" {
    fn CFBundleGetMainBundle() -> *const c_void;
    fn pvg_metal_sandbox_probe(
        cache_dir: *const libc::c_char,
        out_info: *mut libc::c_char,
        out_info_len: usize,
        err: *mut libc::c_char,
        err_len: usize,
    ) -> bool;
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

/// Enters `guesthouse-pvg-host`'s Seatbelt sandbox.
///
/// Derives the per-VM identifier from `options` (`--frames` / `--socket`) so Metal pipeline
/// archive storage and `file-issue-extension` are strictly confined to
/// `<support>/kosm/machines/<vm_id>` (never the parent `<support>/kosm` folder).
/// Honors `GUESTHOUSE_JAIL=off` in development builds only (via `guesthouse_jail::macos::wanted`).
/// Fails closed if the sandbox is enabled and cannot be entered.
pub(crate) fn enter(taker: &Taker, options: &Options) -> io::Result<()> {
    set_active_vm_id(derive_vm_id(options.frames.as_deref(), &options.socket));
    let writable = collect_writable_dirs(taker);
    let readonly = collect_readonly_dirs();
    match guesthouse_helper_mac::jail::pvg_host(&writable, &readonly) {
        Ok(Some(applied)) => {
            eprintln!("pvg-host: {applied}");
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(why) => Err(io::Error::other(format!("sandbox refused: {why}"))),
    }
}

fn collect_writable_dirs(taker: &Taker) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut add_dir = |dir: PathBuf| {
        if std::fs::create_dir_all(&dir).is_ok() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    if let Some(archive_dir) = bypass::prepare_archive(taker) {
        add_dir(archive_dir);
    }
    if let Some(metal_cache) = darwin_bundle_cache_dir() {
        add_dir(metal_cache);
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

/// Returns `<DARWIN_USER_CACHE_DIR>/com.ruxn.guesthouse.pvg-host`, where macOS Metal stores
/// per-bundle compiled GPU shader caches.
fn darwin_bundle_cache_dir() -> Option<PathBuf> {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: `buf` is a writable buffer of length `PATH_MAX` for `confstr`.
    let len = unsafe {
        libc::confstr(libc::_CS_DARWIN_USER_CACHE_DIR, buf.as_mut_ptr().cast::<libc::c_char>(), buf.len())
    };
    if len == 0 || len > buf.len() {
        return None;
    }
    let base = CStr::from_bytes_until_nul(&buf).ok()?.to_str().ok()?;
    (!base.is_empty()).then(|| PathBuf::from(base).join(BUNDLE_ID))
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
    fn darwin_bundle_cache_dir_is_scoped_to_bundle_identifier() {
        let dir = darwin_bundle_cache_dir().expect("Darwin user cache dir");
        assert!(dir.is_absolute());
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some(BUNDLE_ID));
    }

    #[test]
    fn vm_id_derivation_and_path_traversal_sanitization() {
        let sock = Path::new("/tmp/run/lane-fallback/host.sock");
        assert_eq!(derive_vm_id(Some("guesthouse.lane1"), sock), "lane1");
        assert_eq!(derive_vm_id(Some("guesthouse.win11_arm64-2.0"), sock), "win11_arm64-2.0");
        assert_eq!(derive_vm_id(Some("custom.id"), sock), "custom.id");

        // Invalid or traversal frame names fall back to sanitized socket parent dir basename.
        for bad in [
            "guesthouse.",
            "guesthouse...",
            "guesthouse.../vm-b",
            "../etc/passwd",
            "a/b",
            "a\\b",
            "foo..bar",
            ".",
            "..",
            "",
            "has space",
            "quote\"name",
            &"a".repeat(MAX_VM_ID_LEN + 1),
        ] {
            assert_eq!(derive_vm_id(Some(bad), sock), "lane-fallback", "bad frames={bad:?}");
        }

        // Exact 64-char valid identifier is accepted.
        let max_valid = "a".repeat(MAX_VM_ID_LEN);
        assert_eq!(sanitize_vm_id(&max_valid), Some(max_valid));

        // When both frames and socket parent are invalid/unusable, fall back to "default".
        assert_eq!(derive_vm_id(None, Path::new("/host.sock")), DEFAULT_VM_ID);
        assert_eq!(derive_vm_id(Some("../escape"), Path::new("/bad dir/host.sock")), DEFAULT_VM_ID);
        assert_eq!(derive_vm_id(None, Path::new("/tmp/run/fedora/host.sock")), "fedora");
    }

    #[test]
    fn distinct_vms_receive_isolated_sandbox_archive_roots_without_parent_write_access() {
        let support = Path::new("/private/tmp/gh-support");
        let dir_a = archive_dir_for_vm(support, "vm-a");
        let dir_b = archive_dir_for_vm(support, "vm-b");
        assert_eq!(dir_a, support.join("kosm/machines/vm-a"));
        assert_eq!(dir_b, support.join("kosm/machines/vm-b"));
        assert_ne!(dir_a, dir_b);

        let profile_a =
            guesthouse_helper_mac::jail::pvg_host_plan(std::slice::from_ref(&dir_a), &[]).profile();
        let profile_b =
            guesthouse_helper_mac::jail::pvg_host_plan(std::slice::from_ref(&dir_b), &[]).profile();

        let param_for = |profile: &[(String, Vec<u8>)], target: &Path| -> Option<String> {
            use std::os::unix::ffi::OsStrExt;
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

        // VM B grants subpath read/write/file-issue-extension ONLY for vm-b, never `vm-a`.
        let p_b = param_for(&profile_b.parameters, &dir_b).expect("vm-b param");
        assert!(profile_b.text.contains(&format!("(allow file-write* (subpath (param \"{p_b}\")))")));
        assert!(param_for(&profile_b.parameters, &dir_a).is_none(), "vm-b plan must not mention vm-a");
    }
}
