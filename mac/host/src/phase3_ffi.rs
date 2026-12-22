// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! C interface entrypoints for Phase 3 machine actions: duplication, throwaway mode,
//! `.guesthouse` export/import, automatic snapshots, extra virtual disks, and networking.

use crate::machines_ffi::text;
use crate::{
    auto_snapshot, carry, duplicate, error_json, extra_disks, into_c_string, network, store, throwaway,
};
use serde_json::json;
use std::ffi::c_char;
use std::path::{Path, PathBuf};

fn folder() -> Result<PathBuf, String> {
    store::default_folder().ok_or_else(|| "No machines folder: HOME is not set.".to_owned())
}

/// Duplicates stopped machine `id` as `name`. Returns `{"id": "..."}` or `{"error": "..."}`.
///
/// # Safety
/// `id` and `name` are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_duplicate(
    id: *const c_char,
    name: *const c_char,
    throwaway_copy: bool,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, name) = unsafe { (text(id), text(name)) };
    into_c_string(match (folder(), id, name) {
        (Ok(machines), Some(id), Some(name)) => {
            match duplicate::duplicate(&machines, id, name, throwaway_copy) {
                Ok(new_id) => json!({ "id": new_id }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _, _) => error_json(&e),
        _ => error_json("The machine identifier or name is missing."),
    })
}

/// Enables or disables throwaway mode on stopped machine `id`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_set_throwaway(id: *const c_char, on: bool) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match throwaway::set_enabled(&machines, id, on) {
            Ok(()) => json!({ "ok": true }).to_string(),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Exports stopped machine `id` to a `.guesthouse` archive at `destination`.
///
/// # Safety
/// `id` and `destination` are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_export(
    id: *const c_char,
    destination: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, destination) = unsafe { (text(id), text(destination)) };
    into_c_string(match (folder(), id, destination) {
        (Ok(machines), Some(id), Some(destination)) => {
            match carry::export(&machines, id, Path::new(destination)) {
                Ok(()) => json!({ "ok": true }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _, _) => error_json(&e),
        _ => error_json("The machine identifier or export destination is missing."),
    })
}

/// Imports a `.guesthouse` archive into the machines folder.
///
/// # Safety
/// Pointers are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_import(
    archive: *const c_char,
    name_override: *const c_char,
    firmware_dir: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (archive, name_override, firmware_dir) =
        unsafe { (text(archive), text(name_override), text(firmware_dir)) };
    into_c_string(match (folder(), archive) {
        (Ok(machines), Some(archive)) => {
            match carry::import(&machines, Path::new(archive), name_override, firmware_dir.map(Path::new)) {
                Ok(id) => json!({ "id": id }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _) => error_json(&e),
        _ => error_json("The archive path is missing."),
    })
}

/// Enables or disables automatic pre-change snapshots for machine `id`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_set_auto_snapshot(id: *const c_char, on: bool) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match auto_snapshot::set_enabled(&machines, id, on) {
            Ok(()) => json!({ "ok": true }).to_string(),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Returns `{"snapshot": {...}|null}` for machine `id`'s newest automatic snapshot, or `{"error": "..."}`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_latest_auto_snapshot(id: *const c_char) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => match auto_snapshot::latest(&machines, id) {
            Ok(snapshot) => json!({ "snapshot": snapshot }).to_string(),
            Err(error) => error_json(&error),
        },
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Creates a sparse raw extra disk of `size_gb` GiB and attaches it to stopped machine `id`.
///
/// # Safety
/// String arguments are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_extra_disk_create(
    id: *const c_char,
    size_gb: u64,
    disk_folder: *const c_char,
    label: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, disk_folder, label) = unsafe { (text(id), text(disk_folder), text(label)) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => {
            let dir = disk_folder.filter(|s| !s.trim().is_empty()).map(Path::new);
            match extra_disks::create_disk(&machines, id, size_gb, dir, label) {
                Ok(disk) => json!({ "disk": disk }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Attaches an existing raw disk image at `path` to stopped machine `id`.
///
/// # Safety
/// String arguments are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_extra_disk_attach(
    id: *const c_char,
    path: *const c_char,
    read_only: bool,
    label: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, path, label) = unsafe { (text(id), text(path), text(label)) };
    into_c_string(match (folder(), id, path) {
        (Ok(machines), Some(id), Some(path)) => {
            match extra_disks::attach_disk(&machines, id, Path::new(path), read_only, label) {
                Ok(disk) => json!({ "disk": disk }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _, _) => error_json(&e),
        _ => error_json("The machine identifier or disk path is missing."),
    })
}

/// Detaches the extra disk at `index` from stopped machine `id`.
///
/// # Safety
/// `id` is null or a nul-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_extra_disk_detach(
    id: *const c_char,
    index: u32,
    delete_file: bool,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let id = unsafe { text(id) };
    into_c_string(match (folder(), id) {
        (Ok(machines), Some(id)) => {
            match extra_disks::detach_disk(&machines, id, index as usize, delete_file) {
                Ok(()) => json!({ "ok": true }).to_string(),
                Err(error) => error_json(&error),
            }
        }
        (Err(e), _) => error_json(&e),
        _ => error_json("The machine identifier is missing."),
    })
}

/// Validates and saves `network_json` (`network::NetworkSettings`) for stopped machine `id`.
/// Answers `{"ok": true}`, `{"problems": [...]}`, or `{"error": "..."}`.
///
/// # Safety
/// `id` and `network_json` are null or nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_set_network(
    id: *const c_char,
    network_json: *const c_char,
) -> *mut c_char {
    // SAFETY: forwarded from C caller.
    let (id, json_str) = unsafe { (text(id), text(network_json)) };
    into_c_string(match (folder(), id, json_str) {
        (Ok(machines), Some(id), Some(json_str)) => {
            match serde_json::from_str::<network::NetworkSettings>(json_str) {
                Ok(settings) => match network::set_network(&machines, id, settings) {
                    Ok(()) => json!({ "ok": true }).to_string(),
                    Err(problems) => json!({ "problems": problems }).to_string(),
                },
                Err(e) => error_json(&format!("The network settings are not valid: {e}")),
            }
        }
        (Err(e), _, _) => error_json(&e),
        _ => error_json("The machine identifier or network settings are missing."),
    })
}

/// Lists active host interfaces suitable for bridged networking (`{"interfaces": [...]}`).
#[unsafe(no_mangle)]
pub extern "C" fn guesthouse_network_interfaces() -> *mut c_char {
    into_c_string(json!({ "interfaces": network::list_host_interfaces() }).to_string())
}

/// Generates a random QEMU-range unicast MAC address (`{"mac": "52:54:00:..."}`).
#[unsafe(no_mangle)]
pub extern "C" fn guesthouse_network_new_mac() -> *mut c_char {
    let taken: Vec<String> = store::default_folder()
        .and_then(|dir| store::list(&dir).ok())
        .map(|l| l.machines.into_iter().filter_map(|m| m.network.mac).collect())
        .unwrap_or_default();
    let mac = network::new_mac(taken.iter().map(String::as_str));
    into_c_string(json!({ "mac": mac }).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};

    #[test]
    fn host_network_helpers_return_valid_json() {
        let ifaces_ptr = guesthouse_network_interfaces();
        let ifaces_txt = unsafe { CStr::from_ptr(ifaces_ptr) }.to_str().unwrap().to_owned();
        unsafe { crate::guesthouse_string_free(ifaces_ptr) };
        let ifaces_val: serde_json::Value = serde_json::from_str(&ifaces_txt).unwrap();
        assert!(ifaces_val["interfaces"].is_array());

        let mac_ptr = guesthouse_network_new_mac();
        let mac_txt = unsafe { CStr::from_ptr(mac_ptr) }.to_str().unwrap().to_owned();
        unsafe { crate::guesthouse_string_free(mac_ptr) };
        let mac_val: serde_json::Value = serde_json::from_str(&mac_txt).unwrap();
        let mac = mac_val["mac"].as_str().unwrap();
        assert!(network::mac_problem(mac).is_none());

        let bad_id = CString::new("nonexistent-vm").unwrap();
        let res_ptr = unsafe { guesthouse_machine_latest_auto_snapshot(bad_id.as_ptr()) };
        let res_txt = unsafe { CStr::from_ptr(res_ptr) }.to_str().unwrap().to_owned();
        unsafe { crate::guesthouse_string_free(res_ptr) };
        let res_val: serde_json::Value = serde_json::from_str(&res_txt).unwrap();
        assert!(res_val["error"].is_string());
    }
}
