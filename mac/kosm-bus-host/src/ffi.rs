// SPDX-License-Identifier: GPL-2.0-or-later
//! C FFI surface for `libkosm_bus_host.a`, matching `include/kosm_bus_host.h`
//! byte-for-byte. All entry points validate pointers and catch Rust panics so
//! unwinding never crosses the FFI boundary into QEMU.

use crate::{
    ClockOffsetHandler, DoorbellInfo, HostCallbacks, HostConfig, KosmBusHost, RaiseMsixHandler,
    SliceInfo,
};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

pub type KosmBusRaiseMsixFn = Option<unsafe extern "C" fn(opaque: *mut c_void, vector: u32)>;
pub type KosmBusClockOffsetFn = Option<unsafe extern "C" fn(opaque: *mut c_void) -> u64>;

#[repr(C)]
pub struct KosmBusHostConfig {
    pub run_dir: *const c_char,
    pub service_mask: u32,
    pub _reserved: u32,
    pub raise_msix: KosmBusRaiseMsixFn,
    pub clock_offset: KosmBusClockOffsetFn,
    pub opaque: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KosmBusSliceInfo {
    pub fd: c_int,
    pub bar4_offset: u64,
    pub size: u64,
    pub service_id: u32,
    pub slice_id: u32,
}

impl From<SliceInfo> for KosmBusSliceInfo {
    fn from(s: SliceInfo) -> Self {
        Self {
            fd: s.fd,
            bar4_offset: s.bar4_offset,
            size: s.size,
            service_id: s.service_id,
            slice_id: s.slice_id,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KosmBusDoorbellInfo {
    pub fd: c_int,
    pub service_id: u32,
    pub queue_id: u32,
    pub bar0_offset: u32,
}

impl From<DoorbellInfo> for KosmBusDoorbellInfo {
    fn from(d: DoorbellInfo) -> Self {
        Self {
            fd: d.fd,
            service_id: d.service_id,
            queue_id: d.queue_id,
            bar0_offset: d.bar0_offset,
        }
    }
}

/// Writes a NUL-terminated UTF-8 error message into `err_buf[0..err_cap]` when provided.
unsafe fn write_c_error(err_buf: *mut c_char, err_cap: usize, msg: &str) {
    if err_buf.is_null() || err_cap == 0 {
        return;
    }
    let max_bytes = err_cap - 1;
    let src = msg.as_bytes();
    let copy_len = src.len().min(max_bytes);
    for (i, &b) in src[..copy_len].iter().enumerate() {
        let sanitized = if b == 0 { b' ' } else { b };
        // SAFETY: caller guarantees `err_buf` is valid for `err_cap` writable bytes and `i < err_cap - 1`.
        unsafe {
            *err_buf.add(i) = sanitized as c_char;
        }
    }
    // SAFETY: `copy_len < err_cap` inside caller-supplied `err_buf`.
    unsafe {
        *err_buf.add(copy_len) = 0;
    }
}

/// Creates a new `KosmBusHost` instance. Returns NULL on error and populates `err_buf`.
///
/// # Safety
/// - `cfg` must be a valid non-null pointer to `KosmBusHostConfig` with a NUL-terminated `run_dir`.
/// - If `err_buf` is non-null, it must point to at least `err_cap` writable bytes.
/// - Any supplied `raise_msix` / `clock_offset` callbacks and `opaque` must remain thread-safe
///   and valid until `kosm_bus_host_destroy` returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_create(
    cfg: *const KosmBusHostConfig,
    err_buf: *mut c_char,
    err_cap: usize,
) -> *mut KosmBusHost {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if !err_buf.is_null() && err_cap > 0 {
            // SAFETY: `err_buf` is non-null and `err_cap > 0` per caller contract.
            unsafe { *err_buf = 0 };
        }
        if cfg.is_null() {
            // SAFETY: `err_buf` / `err_cap` validated by caller contract.
            unsafe { write_c_error(err_buf, err_cap, "kosm_bus_host_create: cfg is null") };
            return std::ptr::null_mut();
        }
        // SAFETY: `cfg` was checked non-null and is valid for reading per caller contract.
        let cfg_ref = unsafe { &*cfg };
        if cfg_ref.run_dir.is_null() {
            // SAFETY: `err_buf` / `err_cap` validated by caller contract.
            unsafe {
                write_c_error(err_buf, err_cap, "kosm_bus_host_create: cfg->run_dir is null");
            }
            return std::ptr::null_mut();
        }
        // SAFETY: `cfg_ref.run_dir` is a valid NUL-terminated C string per caller contract.
        let c_dir = unsafe { CStr::from_ptr(cfg_ref.run_dir) };
        let run_dir = {
            #[cfg(unix)]
            {
                PathBuf::from(std::ffi::OsStr::from_bytes(c_dir.to_bytes()))
            }
            #[cfg(not(unix))]
            {
                match c_dir.to_str() {
                    Ok(s) => PathBuf::from(s),
                    Err(_) => {
                        unsafe {
                            write_c_error(err_buf, err_cap, "run_dir is not valid UTF-8");
                        }
                        return std::ptr::null_mut();
                    }
                }
            }
        };

        let opaque_addr = cfg_ref.opaque as usize;
        let raise_msix = match cfg_ref.raise_msix {
            Some(func) => RaiseMsixHandler::C { func, opaque: opaque_addr },
            None => RaiseMsixHandler::None,
        };
        let clock_offset = match cfg_ref.clock_offset {
            Some(func) => ClockOffsetHandler::C { func, opaque: opaque_addr },
            None => ClockOffsetHandler::None,
        };

        let host_cfg = HostConfig {
            run_dir,
            service_mask: cfg_ref.service_mask,
            callbacks: HostCallbacks { raise_msix, clock_offset },
        };

        match KosmBusHost::create(host_cfg) {
            Ok(host) => Box::into_raw(Box::new(host)),
            Err(err) => {
                // SAFETY: `err_buf` / `err_cap` validated by caller contract.
                unsafe { write_c_error(err_buf, err_cap, &err.to_string()) };
                std::ptr::null_mut()
            }
        }
    }));

    match res {
        Ok(ptr) => ptr,
        Err(_) => {
            // SAFETY: `err_buf` / `err_cap` validated by caller contract.
            unsafe {
                write_c_error(err_buf, err_cap, "internal panic in kosm_bus_host_create");
            }
            std::ptr::null_mut()
        }
    }
}

/// Destroys a `KosmBusHost` previously created by `kosm_bus_host_create`. Safe with NULL.
///
/// # Safety
/// `host` must be null or a valid pointer returned by `kosm_bus_host_create` that has not
/// already been destroyed, with no concurrent calls still using `host`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_destroy(host: *mut KosmBusHost) {
    if host.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `host` was allocated with `Box::into_raw` in `kosm_bus_host_create`.
        drop(unsafe { Box::from_raw(host) });
    }));
}

/// Resets device MMIO state and bumps service epochs. Safe with NULL.
///
/// # Safety
/// `host` must be null or a live `KosmBusHost` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_reset(host: *mut KosmBusHost) {
    if host.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `host` is a live `KosmBusHost` pointer per caller contract.
        unsafe { &*host }.reset();
    }));
}

/// Handles VM pause/resume state transitions. Safe with NULL.
///
/// # Safety
/// `host` must be null or a live `KosmBusHost` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_vm_state_change(host: *mut KosmBusHost, running: bool) {
    if host.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `host` is a live `KosmBusHost` pointer per caller contract.
        unsafe { &*host }.vm_state_change(running);
    }));
}

/// Handles BAR 0 MMIO read. Returns 0 if `host` is NULL or on internal error.
///
/// # Safety
/// `host` must be null or a live `KosmBusHost` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_mmio_read(
    host: *mut KosmBusHost,
    offset: u64,
    size: u32,
) -> u64 {
    if host.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `host` is a live `KosmBusHost` pointer per caller contract.
        unsafe { &*host }.mmio_read(offset, size)
    }))
    .unwrap_or(0)
}

/// Handles BAR 0 MMIO write (Page 0 registers and Doorbell Pages 1..16). Safe with NULL.
///
/// # Safety
/// `host` must be null or a live `KosmBusHost` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_mmio_write(
    host: *mut KosmBusHost,
    offset: u64,
    value: u64,
    size: u32,
) {
    if host.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `host` is a live `KosmBusHost` pointer per caller contract.
        unsafe { &*host }.mmio_write(offset, value, size);
    }));
}

/// Non-blocking doorbell kick for `(service_id, queue_id)` with optional `value`. Safe with NULL.
///
/// # Safety
/// `host` must be null or a live `KosmBusHost` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_doorbell_kick(
    host: *mut KosmBusHost,
    service_id: u32,
    queue_id: u32,
    value: u64,
) {
    if host.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `host` is a live `KosmBusHost` pointer per caller contract.
        unsafe { &*host }.doorbell_kick(service_id, queue_id, value);
    }));
}

/// Enumerates BAR 4 SHM slices. If `out` is NULL, returns total slice count;
/// otherwise writes up to `max_count` entries into `out` and returns the count written.
///
/// # Safety
/// - `host` must be null or a live `KosmBusHost` pointer.
/// - If `out` is non-null, it must be valid for writing `max_count` `KosmBusSliceInfo` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_list_slices(
    host: *const KosmBusHost,
    out: *mut KosmBusSliceInfo,
    max_count: usize,
) -> usize {
    if host.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `host` is a live `KosmBusHost` pointer per caller contract.
        let slices = unsafe { &*host }.slices();
        if out.is_null() {
            return slices.len();
        }
        let n = slices.len().min(max_count);
        for (i, &s) in slices[..n].iter().enumerate() {
            // SAFETY: `out` is valid for `max_count` elements and `i < n <= max_count`.
            unsafe {
                out.add(i).write(KosmBusSliceInfo::from(s));
            }
        }
        n
    }))
    .unwrap_or(0)
}

/// Enumerates doorbell notification write-end FDs. If `out` is NULL, returns total
/// doorbell count; otherwise writes up to `max_count` entries and returns the count written.
///
/// # Safety
/// - `host` must be null or a live `KosmBusHost` pointer.
/// - If `out` is non-null, it must be valid for writing `max_count` `KosmBusDoorbellInfo` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kosm_bus_host_list_doorbells(
    host: *const KosmBusHost,
    out: *mut KosmBusDoorbellInfo,
    max_count: usize,
) -> usize {
    if host.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `host` is a live `KosmBusHost` pointer per caller contract.
        let dbs = unsafe { &*host }.doorbells();
        if out.is_null() {
            return dbs.len();
        }
        let n = dbs.len().min(max_count);
        for (i, &d) in dbs[..n].iter().enumerate() {
            // SAFETY: `out` is valid for `max_count` elements and `i < n <= max_count`.
            unsafe {
                out.add(i).write(KosmBusDoorbellInfo::from(d));
            }
        }
        n
    }))
    .unwrap_or(0)
}
