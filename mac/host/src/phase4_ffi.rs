// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! C interface entrypoints for Phase 4 guest-channel actions: ping, drag-and-drop file transfer,
//! idle detection, post-install Remote Desktop / SSH / account changes, Lean Windows, and
//! Microsoft Defender scan exclusions.

use crate::machines_ffi::text;
use crate::{
    error_json, guest_channel, guest_files, guest_manage, idle, into_c_string, lean, scan_exclusions, store,
};
use serde_json::json;
use std::ffi::c_char;
use std::path::PathBuf;

fn folder() -> Result<PathBuf, String> {
    store::default_folder().ok_or_else(|| "No machines folder: HOME is not set.".to_owned())
}

fn flag(value: i32) -> Option<bool> {
    match value {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Pings the guest agent for running machine `id`. Returns `{"ok": true, "guest": "..."}` or
/// `{"error": "..."}`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_guest_ping(id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match guest_channel::ping_and_sync(&machines, id) {
            Ok(reply) => json!({
                "ok": true,
                "guest": reply.guest,
                "driver_version": reply.driver_version,
            })
            .to_string(),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Transfers the host file/folder paths in `paths_json` onto the guest's Desktop. Returns
/// `{"sent": [...], "bytes": N}` or `{"error": "..."}`.
///
/// # Safety
/// `id` and `paths_json` are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_guest_drop_files(
    id: *const c_char,
    paths_json: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, paths_json) = unsafe { (text(id), text(paths_json)) };
    into_c_string(match (folder(), id, paths_json) {
        (Ok(machines), Some(id), Some(raw)) => match serde_json::from_str::<Vec<String>>(raw) {
            Ok(list) => {
                let paths: Vec<PathBuf> = list.into_iter().map(PathBuf::from).collect();
                match store::find(&machines, id)
                    .and_then(|_| guest_files::send_files(&guest_channel::socket_path(&machines, id), &paths))
                {
                    Ok(report) => {
                        serde_json::to_string(&report).unwrap_or_else(|e| error_json(&e.to_string()))
                    }
                    Err(error) => error_json(&error),
                }
            }
            Err(e) => error_json(&format!("Paths list is not valid JSON: {e}")),
        },
        (Err(e), _, _) => error_json(&e),
        _ => error_json("The machine identifier or file list is missing."),
    })
}

/// Checks whether machine `id` is idle. Returns `IdleSummary` JSON or `{"error": "..."}`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_guest_idle(id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match idle::check_idle(&machines, id, idle::DEFAULT_SAMPLE_WINDOW) {
            Ok(summary) => serde_json::to_string(&summary).unwrap_or_else(|e| error_json(&e.to_string())),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Updates post-install Remote Desktop (`0`/`1`, `-1` unchanged) and/or SSH (`0`/`1`, `-1`
/// unchanged) for machine `id`. Returns `{"message": "..."}` or `{"error": "..."}`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_guest_set_remote_access(
    id: *const c_char,
    remote_desktop: i32,
    ssh: i32,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => {
            match guest_manage::set_remote_access(&machines, id, flag(remote_desktop), flag(ssh)) {
                Ok(message) => json!({ "message": message }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Changes a guest account password (`action = "password"`) or creates a local admin/sudo
/// account (`action = "create"`). Returns `{"message": "..."}` or `{"error": "..."}`.
///
/// # Safety
/// All pointers are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_guest_account(
    id: *const c_char,
    action: *const c_char,
    account: *const c_char,
    password: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, action, account, password) = unsafe { (text(id), text(action), text(account), text(password)) };
    into_c_string(match (folder(), id, action, account, password) {
        (Ok(machines), Some(id), Some(action), Some(account), Some(password)) => {
            match guest_manage::update_account(&machines, id, action, account, password) {
                Ok(message) => json!({ "message": message }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _, _, _, _) => error_json(&e),
        _ => error_json("The machine identifier, action, account, or password is missing."),
    })
}

/// Returns Lean Windows status and description JSON for machine `id`, or `{"error": "..."}`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_lean_status(id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match lean::status(&machines, id) {
            Ok(status) => serde_json::to_string(&status).unwrap_or_else(|e| error_json(&e.to_string())),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Runs Lean Windows debloat inside running Windows machine `id` via the guest agent. Returns
/// updated `LeanStatus` JSON or `{"error": "..."}`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_apply_lean(id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match lean::apply_now(&machines, id) {
            Ok(status) => serde_json::to_string(&status).unwrap_or_else(|e| error_json(&e.to_string())),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Reads saved Microsoft Defender scan exclusions and explanation JSON for machine `id`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_scan_exclusions(id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match scan_exclusions::read(&machines, id) {
            Ok(state) => serde_json::to_string(&state).unwrap_or_else(|e| error_json(&e.to_string())),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Validates and updates Microsoft Defender scan exclusions (`folders_json` JSON array) for
/// Windows machine `id`. Returns `{"message": "..."}` or `{"error": "..."}`.
///
/// # Safety
/// `id` and `folders_json` are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_set_scan_exclusions(
    id: *const c_char,
    folders_json: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, folders_json) = unsafe { (text(id), text(folders_json)) };
    into_c_string(match (folder(), id, folders_json) {
        (Ok(machines), Some(id), Some(raw)) => match serde_json::from_str::<Vec<String>>(raw) {
            Ok(folders) => match scan_exclusions::set(&machines, id, folders) {
                Ok(message) => json!({ "message": message }).to_string(),
                Err(error) => error_json(&error),
            },
            Err(e) => error_json(&format!("Scan exclusions list is not valid JSON: {e}")),
        },
        (Err(e), _, _) => error_json(&e),
        _ => error_json("The machine identifier or exclusion list is missing."),
    })
}
