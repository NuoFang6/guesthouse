// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! C interface entrypoints for Phase 5: host USB enumeration/hot-plug, virtual TPM 2.0 / Secure Boot
//! status and settings, and host/VM GPU & memory telemetry.

use crate::machines_ffi::text;
use crate::{error_json, into_c_string, security, store, telemetry, usb};
use serde_json::json;
use std::ffi::c_char;
use std::path::PathBuf;

fn folder() -> Result<PathBuf, String> {
    store::default_folder().ok_or_else(|| "No machines folder: HOME is not set.".to_owned())
}

/// Lists host USB devices and marks those attached to machine `id`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_usb_list(id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match usb::list_for_machine(&machines, id) {
            Ok(devices) => json!({ "devices": devices }).to_string(),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Hot-plugs host USB device `vendor_id:product_id` onto running machine `id` via QMP.
///
/// # Safety
/// `id` and `device_id` are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_usb_attach(
    id: *const c_char,
    vendor_id: u16,
    product_id: u16,
    device_id: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, device_id) = unsafe { (text(id), text(device_id)) };
    into_c_string(match (folder(), id, device_id) {
        (Ok(machines), Some(id), Some(device_id)) => {
            match usb::attach(&machines, id, vendor_id, product_id, device_id) {
                Ok(()) => json!({ "ok": true }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _, _) => error_json(&e),
        _ => error_json("The machine or USB device identifier is missing."),
    })
}

/// Detaches hot-plugged USB device `device_id` from running machine `id` via QMP.
///
/// # Safety
/// `id` and `device_id` are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_usb_detach(id: *const c_char, device_id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, device_id) = unsafe { (text(id), text(device_id)) };
    into_c_string(match (folder(), id, device_id) {
        (Ok(machines), Some(id), Some(device_id)) => match usb::detach(&machines, id, device_id) {
            Ok(()) => json!({ "ok": true }).to_string(),
            Err(error) => error_json(&error),
        },
        (Err(e), _, _) => error_json(&e),
        _ => error_json("The machine or USB device identifier is missing."),
    })
}

/// Returns TPM 2.0 & Secure Boot status JSON for machine `id`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_security_status(id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match security::status(&machines, id) {
            Ok(status) => serde_json::to_string(&status).unwrap_or_else(|e| error_json(&e.to_string())),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Updates `tpm` and `secure_boot` settings for stopped machine `id`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_set_security(
    id: *const c_char,
    tpm: bool,
    secure_boot: bool,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match security::set_security(&machines, id, tpm, secure_boot) {
            Ok(()) => json!({ "ok": true }).to_string(),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Returns host memory/CPU and per-VM memory and graphics process telemetry JSON.
#[unsafe(no_mangle)]
pub extern "C" fn guesthouse_telemetry() -> *mut c_char {
    into_c_string(match folder() {
        Ok(machines) => match telemetry::collect(&machines) {
            Ok(snap) => serde_json::to_string(&snap).unwrap_or_else(|e| error_json(&e.to_string())),
            Err(error) => error_json(&error),
        },
        Err(e) => error_json(&e),
    })
}
