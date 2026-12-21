// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! C FFI bindings for Phase 6 self-update installation.

use crate::{error_json, into_c_string, store};
use std::ffi::{CStr, c_char};
use std::path::Path;

unsafe fn text<'a>(value: *const c_char) -> Option<&'a str> {
    if value.is_null() {
        return None;
    }
    // SAFETY: caller passes a valid nul-terminated UTF-8 string.
    unsafe { CStr::from_ptr(value) }.to_str().ok()
}

/// Downloads, verifies, and stages an app update from the release/nightly DMG and spawns a
/// detached helper to replace `app_bundle` after `current_pid` exits.
///
/// # Safety
/// `current` and `app_bundle` must be nul-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_update_install(
    current: *const c_char,
    nightly: bool,
    app_bundle: *const c_char,
    current_pid: u32,
) -> *mut c_char {
    // SAFETY: caller promises valid nul-terminated C strings.
    let (current, bundle) = unsafe { (text(current), text(app_bundle)) };
    let answer = match (current, bundle, store::default_folder()) {
        (Some(current), Some(bundle), Some(machines)) => {
            match crate::self_update::install_update(
                current,
                nightly,
                Path::new(bundle),
                current_pid,
                &machines,
            ) {
                Ok(outcome) => serde_json::to_string(&outcome).expect("outcome serializes"),
                Err(error) => error_json(&error),
            }
        }
        (None, _, _) => error_json("Missing current version."),
        (_, None, _) => error_json("Missing application bundle path."),
        (_, _, None) => error_json("No machines folder."),
    };
    into_c_string(answer)
}
