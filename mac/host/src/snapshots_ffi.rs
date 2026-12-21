// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The C functions for a machine's snapshots. Like the rest of the interface they give JSON text,
//! freed with `guesthouse_string_free`, and a failure is `{"error": "..."}` with a sentence to show.

use crate::snapshots::{self, MAX_SNAPSHOT_NAME, MOST};
use crate::{error_json, into_c_string, store};
use serde_json::json;
use std::ffi::{CStr, c_char};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The machines folder and `id` as text, or the error to give.
///
/// # Safety
/// `id` is null or points to a nul-terminated string.
unsafe fn machine(id: *const c_char) -> Result<(PathBuf, String), String> {
    let machines = store::default_folder().ok_or("no machines folder")?;
    if id.is_null() {
        return Err("the machine is not text".into());
    }
    // SAFETY: the caller promises a nul-terminated string.
    let id = unsafe { CStr::from_ptr(id) }.to_str().map_err(|_| "the machine is not text")?;
    Ok((machines, id.to_owned()))
}

/// Machine `id`'s snapshots, oldest first: `{"snapshots": [{"id", "name", "taken", "own_bytes"}],
/// "most": N, "longest_name": N}`, with `taken` in seconds since 1970 and `own_bytes` null where the
/// volume doesn't say.
///
/// # Safety
/// `id` is null or points to a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_snapshot_list(id: *const c_char) -> *mut c_char {
    // SAFETY: passed on from the caller.
    let listed = unsafe { machine(id) }.and_then(|(machines, id)| snapshots::list(&machines, &id));
    into_c_string(match listed {
        Ok(found) => {
            json!({ "snapshots": found, "most": MOST, "longest_name": MAX_SNAPSHOT_NAME }).to_string()
        }
        Err(error) => error_json(&error),
    })
}

/// Takes a snapshot of stopped machine `id` called `name`: `{"ok": true, "id": N}`. Clones are
/// instant, but a slow volume may take a moment: call it off the main thread.
///
/// # Safety
/// Both are null or point to nul-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_snapshot_take(id: *const c_char, name: *const c_char) -> *mut c_char {
    // SAFETY: passed on from the caller.
    let found = unsafe { machine(id) };
    // SAFETY: the caller promises null or a nul-terminated string.
    let name = (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned());
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let taken =
        found.and_then(|(machines, id)| snapshots::take(&machines, &id, name.as_deref().unwrap_or(""), now));
    into_c_string(match taken {
        Ok(snapshot) => json!({ "ok": true, "id": snapshot }).to_string(),
        Err(error) => error_json(&error),
    })
}

/// Puts stopped machine `id` back as its snapshot `snapshot` has it: `{"ok": true}`.
///
/// # Safety
/// `id` is null or points to a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_snapshot_go_back(id: *const c_char, snapshot: u64) -> *mut c_char {
    // SAFETY: passed on from the caller.
    let done = unsafe { machine(id) }.and_then(|(machines, id)| snapshots::go_back(&machines, &id, snapshot));
    into_c_string(match done {
        Ok(()) => json!({ "ok": true }).to_string(),
        Err(error) => error_json(&error),
    })
}

/// Deletes machine `id`'s snapshot `snapshot`: `{"ok": true}`.
///
/// # Safety
/// `id` is null or points to a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_snapshot_delete(id: *const c_char, snapshot: u64) -> *mut c_char {
    // SAFETY: passed on from the caller.
    let done = unsafe { machine(id) }.and_then(|(machines, id)| snapshots::delete(&machines, &id, snapshot));
    into_c_string(match done {
        Ok(()) => json!({ "ok": true }).to_string(),
        Err(error) => error_json(&error),
    })
}
