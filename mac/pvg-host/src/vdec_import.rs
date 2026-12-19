// SPDX-License-Identifier: GPL-2.0-or-later
//! Zero-copy decoded video IOSurface receiver for `guesthouse-pvg-host`.
//!
//! Registers the VM-scoped Mach bootstrap service `<frames>.vdec` (e.g. `guesthouse.<id>.vdec`),
//! receives hardware-decoded NV12/P010 `IOSurface` Mach ports from sandboxed `guesthouse-vdec`,
//! manages a bounded 32-slot LRU/refcounted surface table with back-pressure and decoder crash
//! teardown, and forwards imported surfaces to `libkosm_host.dylib` (`kosm_host_vdec_bind_iosurface`).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

/// Callback invoked by `vdec_import.m` when an `IOSurface` is imported into a slot.
pub type BindFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    surface_handle: u32,
    surface: *mut c_void,
    width: u32,
    height: u32,
    fourcc: u32,
    pts: u64,
) -> c_int;

/// Callback invoked by `vdec_import.m` when a slot is released or evicted.
pub type UnbindFn = unsafe extern "C" fn(ctx: *mut c_void, surface_handle: u32) -> c_int;

/// Counters reported by `vdec_import.m`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub imported: u64,
    pub released: u64,
    pub lru_evictions: u64,
    pub backpressure_full: u64,
    pub decoder_deaths: u64,
    pub ignored: u64,
    pub last_handoff_ns: u64,
    pub max_handoff_ns: u64,
    pub sum_handoff_ns: u64,
    pub active: u32,
    pub pinned: u32,
    pub capacity: u32,
    pub reserved: u32,
}

/// Optional binding hooks into `libkosm_host.dylib` (`kosm_host_vdec_bind_iosurface` /
/// `kosm_host_vdec_unbind_iosurface`).
#[derive(Clone, Copy)]
pub struct KosmVdecHooks {
    pub bind: unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32, u32, u32, u64) -> c_int,
    pub unbind: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
}

struct HooksBox {
    hooks: Option<KosmVdecHooks>,
}

unsafe extern "C" fn shim_bind(
    ctx: *mut c_void,
    surface_handle: u32,
    surface: *mut c_void,
    width: u32,
    height: u32,
    fourcc: u32,
    pts: u64,
) -> c_int {
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: `ctx` is the `HooksBox` owned by `VdecImporter` until `pvg_vdec_import_close` completes.
    let state = unsafe { &*(ctx as *const HooksBox) };
    match state.hooks {
        Some(hooks) => unsafe { (hooks.bind)(ptr::null_mut(), surface_handle, surface, width, height, fourcc, pts) },
        None => 0,
    }
}

unsafe extern "C" fn shim_unbind(ctx: *mut c_void, surface_handle: u32) -> c_int {
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: same as `shim_bind`.
    let state = unsafe { &*(ctx as *const HooksBox) };
    match state.hooks {
        Some(hooks) => unsafe { (hooks.unbind)(ptr::null_mut(), surface_handle) },
        None => 0,
    }
}

unsafe extern "C" {
    fn pvg_vdec_import_open(
        service: *const c_char,
        bind_fn: Option<BindFn>,
        unbind_fn: Option<UnbindFn>,
        cb_ctx: *mut c_void,
        err: *mut c_char,
        err_len: usize,
    ) -> *mut c_void;
    fn pvg_vdec_import_close(srv: *mut c_void);
    fn pvg_vdec_import_pin(srv: *mut c_void, surface_handle: u32) -> *mut c_void;
    fn pvg_vdec_import_unpin(srv: *mut c_void, surface_handle: u32);
    fn pvg_vdec_import_stats(srv: *mut c_void, out: *mut Stats);
}

/// Live Mach receiver for zero-copy decoded video `IOSurface`s.
pub struct VdecImporter {
    raw: *mut c_void,
    service: String,
    _hooks: Box<HooksBox>,
}

// SAFETY: `pvg_vdec_import_*` synchronizes all internal state with its mutex and serial GCD queue.
unsafe impl Send for VdecImporter {}
// SAFETY: same as above.
unsafe impl Sync for VdecImporter {}

impl VdecImporter {
    /// Opens the VM-scoped Mach service `service` (typically `format!("{frame_name}.vdec")`).
    pub fn open(service: &str, hooks: Option<KosmVdecHooks>) -> Result<Self, String> {
        let name = CString::new(service).map_err(|_| "vdec service name contains NUL".to_owned())?;
        let mut err = [0u8; 256];
        let hooks_box = Box::new(HooksBox { hooks });
        let ctx = &*hooks_box as *const HooksBox as *mut c_void;
        // SAFETY: `name`, `err`, and `ctx` remain valid; `hooks_box` is kept alive until Drop
        // synchronously finishes `pvg_vdec_import_close`.
        let raw = unsafe {
            pvg_vdec_import_open(
                name.as_ptr(),
                Some(shim_bind),
                Some(shim_unbind),
                ctx,
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if raw.is_null() {
            // SAFETY: `pvg_vdec_import_open` writes a NUL-terminated error string into `err`.
            let why = unsafe { CStr::from_ptr(err.as_ptr().cast()) }.to_string_lossy().into_owned();
            return Err(why);
        }
        Ok(Self { raw, service: service.to_owned(), _hooks: hooks_box })
    }

    pub fn service(&self) -> &str {
        &self.service
    }

    pub fn stats(&self) -> Stats {
        let mut out = Stats::default();
        // SAFETY: `self.raw` is live until Drop.
        unsafe { pvg_vdec_import_stats(self.raw, &raw mut out) };
        out
    }

    /// Pins a live surface handle so it stays readable even if the decoder crashes or releases it.
    /// Caller must release the returned `IOSurfaceRef` with `CFRelease` and call [`Self::unpin`].
    pub fn pin(&self, surface_handle: u32) -> *mut c_void {
        // SAFETY: `self.raw` is live until Drop.
        unsafe { pvg_vdec_import_pin(self.raw, surface_handle) }
    }

    /// Drops one pin acquired by [`Self::pin`].
    pub fn unpin(&self, surface_handle: u32) {
        // SAFETY: `self.raw` is live until Drop.
        unsafe { pvg_vdec_import_unpin(self.raw, surface_handle) };
    }

    /// Formats a one-line control-socket status summary.
    pub fn status_line(&self) -> String {
        let s = self.stats();
        let avg_us = if s.imported > 0 { (s.sum_handoff_ns / s.imported) as f64 / 1000.0 } else { 0.0 };
        format!(
            "ok service {} imported {} released {} active {}/{} pinned {} evictions {} full {} deaths {} avg_us {:.1} max_us {:.1}",
            self.service,
            s.imported,
            s.released,
            s.active,
            s.capacity,
            s.pinned,
            s.lru_evictions,
            s.backpressure_full,
            s.decoder_deaths,
            avg_us,
            s.max_handoff_ns as f64 / 1000.0,
        )
    }
}

impl Drop for VdecImporter {
    fn drop(&mut self) {
        // SAFETY: `pvg_vdec_import_close` synchronously cancels and drains the GCD source before
        // returning, so `_hooks` is never referenced after this call.
        unsafe { pvg_vdec_import_close(self.raw) };
    }
}

/// Derives the VM-scoped vdec Mach service name from the display frame bootstrap name.
pub fn service_name_for_frames(frames: &str) -> String {
    format!("{frames}.vdec")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mach_proto_header_matches_vdec_copy() {
        assert_eq!(
            include_str!("../shim/vdec_mach_proto.h"),
            include_str!("../../vdec/vdec_mach_proto.h")
        );
    }

    #[test]
    fn opens_and_closes_mach_service_cleanly() {
        let name = format!("guesthouse.test-vdec-{}.vdec", std::process::id());
        let importer = VdecImporter::open(&name, None).expect("bootstrap_check_in for vdec test service");
        let stats = importer.stats();
        assert_eq!(stats.active, 0);
        assert_eq!(stats.capacity, 32);
        assert_eq!(stats.imported, 0);
        assert!(importer.status_line().starts_with(&format!("ok service {name} ")));
        drop(importer);
        // Reopening immediately after Drop confirms synchronous teardown freed the Mach port.
        let reopened = VdecImporter::open(&name, None).expect("reopen after clean drop");
        assert_eq!(reopened.stats().capacity, 32);
    }
}
