// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The C functions for a machine's graphics driver after its install (`driver_update`): what the
//! page shows, asking for Install, Update or Reinstall (or the clipboard's parts), taking a request
//! back, and looking at the file site for the newest version. `running` is the app's word that the
//! machine's process is or may be there; with it, nothing that QEMU holds is changed.

use crate::driver_update::{self, Machine, offer::Action};
use crate::install::fetch::CurlTransport;
use crate::install::stick;
use crate::machines_ffi::text;
use crate::{error_json, into_c_string, store};
use serde_json::json;
use std::ffi::c_char;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The support, machine and run folders of machine `id`, when `id` names one in the default folder.
fn folders(id: Option<&str>) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let id = id.filter(|id| !id.is_empty() && !id.contains('/') && !id.starts_with('.'))?;
    let support = store::support_folder()?;
    let machines = store::default_folder()?;
    let run = store::run_folder(&machines, id);
    Some((support, machines.join(id), run))
}

/// What machine `id`'s page shows about its driver (`driver_update::status`). When the machine is
/// off, a request whose result is in is ended here, and its stick taken off.
///
/// # Safety
/// `id` is null or points to a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_driver_update_status(id: *const c_char, running: bool) -> *mut c_char {
    // SAFETY: passed on from the caller.
    let id = unsafe { text(id) };
    into_c_string(match folders(id) {
        Some((support, folder, run_folder)) => {
            let machine = Machine { support: &support, folder: &folder, run_folder: &run_folder };
            driver_update::status(&machine, running).to_string()
        }
        None => error_json("no machines folder, or the machine is not text"),
    })
}

/// Asks for `action` (`install`, `update` or `reinstall`) on machine `id`: downloads and checks the
/// newest package and attaches it on a stick to the next start, with the clipboard's parts the
/// machine wants; `clipboard` asks for those parts alone. `{"ok": true, "version"}` or `{"error"}`.
/// Downloads, so call it off the main thread.
///
/// # Safety
/// Both are null or point to nul-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_driver_update_ask(
    id: *const c_char,
    action: *const c_char,
    running: bool,
) -> *mut c_char {
    // SAFETY: passed on from the caller.
    let (id, action) = unsafe { (text(id), text(action)) };
    let (Some((support, folder, run_folder)), Some(action)) =
        (folders(id), action.and_then(Action::from_name))
    else {
        return into_c_string(error_json("no such machine or action"));
    };
    let machine = Machine { support: &support, folder: &folder, run_folder: &run_folder };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let answer = driver_update::ask(&machine, action, running, &mut CurlTransport, now, &mut stick::make);
    into_c_string(match answer {
        Ok(pending) => json!({"ok": true, "version": pending.version}).to_string(),
        Err(error) => error_json(&error),
    })
}

/// Takes machine `id`'s waiting request back: the stick comes off. `{"ok": true}` or `{"error"}`.
///
/// # Safety
/// `id` is null or points to a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_driver_update_cancel(id: *const c_char, running: bool) -> *mut c_char {
    // SAFETY: passed on from the caller.
    let id = unsafe { text(id) };
    into_c_string(match folders(id) {
        Some((support, folder, run_folder)) => {
            let machine = Machine { support: &support, folder: &folder, run_folder: &run_folder };
            match driver_update::cancel(&machine, running) {
                Ok(()) => json!({"ok": true}).to_string(),
                Err(error) => error_json(&error),
            }
        }
        None => error_json("no machines folder, or the machine is not text"),
    })
}

/// Looks at the file site for the newest driver for machine `id`'s guest, and keeps its version
/// when a release key signed its manifest. `{"version"}` or `{"error"}`. Waits for the network,
/// so call it off the main thread. Downloads only the manifest.
///
/// # Safety
/// `id` is null or points to a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_driver_update_look(id: *const c_char) -> *mut c_char {
    // SAFETY: passed on from the caller.
    let id = unsafe { text(id) };
    let guest = folders(id)
        .and_then(|(support, folder, _)| Some((support, crate::install::state::load(&folder)?.guest)));
    into_c_string(match guest {
        Some((support, guest)) => {
            match driver_update::look_for_published(&support, guest, &mut CurlTransport) {
                Ok(version) => json!({"version": version}).to_string(),
                Err(error) => error_json(&error),
            }
        }
        None => error_json("the machine was not installed by Guesthouse"),
    })
}
