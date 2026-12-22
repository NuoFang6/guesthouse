// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A request on its way: the stick made for it, the record that it is waiting, and the end of it
//! once the guest has said how it went.
//!
//! The record (`PENDING_FILE`) is kept in the machine's folder from the moment the stick is made
//! until the machine is off with a final result in hand; then the stick goes, and the result is
//! kept (`LAST_FILE`) for the page to show. The version the guest says is in place goes through
//! `driver_version::record_reported`, which takes only three numbers. The clipboard's parts a request
//! carries are said and kept apart from the driver (`clipboard_parts`): a driver request ends on the
//! driver's result alone, and one for the parts alone ends once each part has a final word.

use super::carrier::{self, Entry, GRAPHICS_DRIVER, RUN_FILE};
use super::clipboard_parts::{self, Part, Ready};
use super::offer::Action;
use super::report::{self, Heard, Outcome};
use super::windows_task;
use crate::driver_version;
use crate::install::driver::{self, Package};
use crate::install::plan::Guest;
use crate::install::steps::set_keys;
use crate::install::windows::{STATUS_BYTES, STATUS_FILE};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// The request waiting on the stick, in the machine's folder.
const PENDING_FILE: &str = "driver-update.json";
/// How the last request ended.
const LAST_FILE: &str = "driver-update-last.json";
/// The start-time task's version, as the guest last reported it.
const START_TASK_FILE: &str = "start-task.txt";
/// The stick's image and its key in the machine's file, as the install names them.
pub const STICK_IMAGE: &str = "stick.img";
const STICK_KEY: &str = "stick";
/// Where the stick's own files are written before they go on it.
const STAGING_FOLDER: &str = "driver-update-files";

/// Makes a stick image holding the files, at the top of its volume (`install::stick::make`).
pub type MakeStick<'a> = dyn FnMut(&Path, &[PathBuf]) -> Result<(), String> + 'a;

/// A request waiting for, or in the middle of, a start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub action: Action,
    /// The package's version, which the guest is asked to put in.
    pub version: String,
    pub request: String,
    /// When the stick was made, in seconds since 1970: a serial log older than that is from an
    /// earlier start and says nothing about this request.
    pub made_at: u64,
    /// The clipboard's parts it carries. A request made before they could be carried has none.
    #[serde(default)]
    pub parts: Vec<Part>,
}

/// How a request ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Last {
    pub action: Action,
    pub version: String,
    pub installed: bool,
    pub code: Option<String>,
    /// The version the guest said is in place after a failure.
    pub still: Option<String>,
}

pub fn pending(machine: &Path) -> Option<Pending> {
    serde_json::from_str(&fs::read_to_string(machine.join(PENDING_FILE)).ok()?).ok()
}

pub fn last(machine: &Path) -> Option<Last> {
    serde_json::from_str(&fs::read_to_string(machine.join(LAST_FILE)).ok()?).ok()
}

/// The start-time task's version, when the guest has reported one.
pub fn start_task(machine: &Path) -> Option<u32> {
    fs::read_to_string(machine.join(START_TASK_FILE)).ok()?.trim().parse().ok()
}

/// Keeps what the guest reported that outlasts a request: its start-time task and its driver's
/// version.
pub fn keep_heard(machine: &Path, heard: &Heard) {
    if let Some(version) = heard.start_task {
        let _ = fs::write(machine.join(START_TASK_FILE), format!("{version}\n"));
    }
    if let Some(version) = heard.installed_version() {
        let _ = driver_version::record_reported(machine, version);
    }
    clipboard_parts::keep_heard(machine, &heard.parts);
}

/// The files the stick carries for `guest`, besides the packages' own: the list of what to run,
/// and on Windows the start-time task, the driver's entry (when `version` names a driver) and the
/// empty status file. The driver's entry is the list's first, so the parts never hold it up.
fn carrier_files(
    guest: Guest,
    staging: &Path,
    request: &str,
    version: Option<&str>,
    parts: &[Part],
) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(staging).map_err(|e| format!("Cannot make {}: {e}", staging.display()))?;
    let mut entries: Vec<Entry> = Vec::new();
    if guest == Guest::Windows {
        entries.extend(version.map(|_| GRAPHICS_DRIVER));
        entries.extend(parts.iter().map(|part| part.entry()));
    }
    let mut written = vec![(RUN_FILE, carrier::text(request, &entries)?.into_bytes())];
    if guest == Guest::Windows {
        written.push((windows_task::START_TASK_FILE, windows_task::start_task_script().into_bytes()));
        if let Some(version) = version {
            written.push((GRAPHICS_DRIVER.file, windows_task::graphics_driver_script(version).into_bytes()));
        }
        written.push((STATUS_FILE, vec![0u8; STATUS_BYTES]));
    }
    written
        .into_iter()
        .map(|(name, bytes)| {
            let path = staging.join(name);
            fs::write(&path, bytes).map_err(|e| format!("Cannot write {name}: {e}"))?;
            Ok(path)
        })
        .collect()
}

/// Makes the stick for a request, attaches it to the machine's next start and keeps the record.
/// `driver` is the package and the folder it is in, or none for the clipboard's parts alone. Each
/// file of the package is checked as the install checks it (`package_files_of`), as
/// `fetch_package_of` checked each against its manifest; the parts in `parts` were checked as
/// they were gathered (`clipboard_parts::gather`).
pub fn prepare(
    machine: &Path,
    guest: Guest,
    driver: Option<(&Package, &Path)>,
    parts: &Ready,
    action: Action,
    made_at: u64,
    make_stick: &mut MakeStick,
) -> Result<Pending, String> {
    let (version, mut files) = match driver {
        Some((package, package_folder)) => {
            let text = fs::read_to_string(package_folder.join(package.manifest))
                .map_err(|e| format!("The driver's manifest could not be read: {e}"))?;
            let version = driver::Manifest::parse_for(package, &text)?.version;
            (Some(version), driver::package_files_of(package, package_folder)?)
        }
        None => (None, Vec::new()),
    };
    let request = carrier::request_id(made_at, action.name());
    let staging = machine.join(STAGING_FOLDER);
    // The parts' files first, in a folder of their own: when they cannot be written, a driver goes
    // without them rather than not at all.
    let carried = match clipboard_parts::stick_files(parts, &staging.join("clipboard")) {
        Ok(part_files) => {
            files.extend(part_files);
            parts.parts.clone()
        }
        Err(why) if version.is_some() => {
            eprintln!("guesthouse: the clipboard's parts stay off this stick: {why}");
            Vec::new()
        }
        Err(why) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(why);
        }
    };
    let made = carrier_files(guest, &staging, &request, version.as_deref(), &carried).and_then(|extra| {
        files.extend(extra);
        make_stick(&machine.join(STICK_IMAGE), &files)
    });
    let _ = fs::remove_dir_all(&staging);
    made?;
    let pending = Pending { action, version: version.unwrap_or_default(), request, made_at, parts: carried };
    let record = serde_json::to_string_pretty(&pending).map_err(|e| e.to_string())?;
    fs::write(machine.join(PENDING_FILE), record).map_err(|e| format!("Cannot keep the request: {e}"))?;
    let _ = fs::remove_file(machine.join(LAST_FILE));
    set_keys(machine, &[(STICK_KEY, Some(STICK_IMAGE))]).map_err(|e| e.message)?;
    Ok(pending)
}

/// What the guest has said about the request so far: Windows writes into the stick's status file,
/// Linux on its serial port (the machine's run folder keeps the log since the last start, over restarts).
pub fn guest_said(guest: Guest, machine: &Path, run_folder: &Path, pending: &Pending) -> String {
    if guest == Guest::Windows {
        return crate::install::stick::read_text(&machine.join(STICK_IMAGE), STATUS_FILE).unwrap_or_default();
    }
    let log = run_folder.join("serial.log");
    let written = fs::metadata(&log).and_then(|m| m.modified()).ok();
    let since = written.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs());
    match since {
        Some(since) if since >= pending.made_at => fs::read_to_string(&log).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Where a request stands, from what the guest said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// Nothing said yet: waiting for a start, or in the middle of one.
    Waiting,
    /// In, and in use after a restart; the next start checks it.
    NeedsRestart,
    /// Ended, and the record put away.
    Ended(Last),
    /// A request for the clipboard's parts alone has each part's final word; the parts' record
    /// (`clipboard_parts::record`) says how it went.
    ClipboardEnded,
}

/// Reads what the guest said and, when the machine is off and the result is final, ends the
/// request: the version kept, the result kept, the stick taken off.
pub fn settle(machine: &Path, guest: Guest, pending: &Pending, said: &str, running: bool) -> Stage {
    let heard = report::parse(said, guest.is_linux());
    keep_heard(machine, &heard);
    if pending.parts.contains(&Part::ClipboardHelper)
        && heard.parts.helper == Some(clipboard_parts::Said::RestartPorts)
    {
        return Stage::NeedsRestart;
    }
    if pending.action == Action::Clipboard {
        if !clipboard_parts::all_final(pending, &heard.parts) {
            return Stage::Waiting;
        }
        if !running {
            let _ = take_off_stick(machine);
        }
        return Stage::ClipboardEnded;
    }
    let last = match heard.outcome {
        None => return Stage::Waiting,
        Some(Outcome::NeedsRestart { .. }) => return Stage::NeedsRestart,
        Some(Outcome::Installed { version }) => {
            // An older Linux guest says only that it worked: the version is the one it was given.
            let version = version.unwrap_or_else(|| pending.version.clone());
            let _ = driver_version::record_reported(machine, &version);
            Last { action: pending.action, version, installed: true, code: None, still: None }
        }
        Some(Outcome::Failed { code, still }) => Last {
            action: pending.action,
            version: pending.version.clone(),
            installed: false,
            code: Some(code),
            still,
        },
    };
    if running {
        // The stick stays attached while QEMU holds it; it goes once the machine is off.
        return Stage::Ended(last);
    }
    if let Ok(text) = serde_json::to_string_pretty(&last) {
        let _ = fs::write(machine.join(LAST_FILE), text);
    }
    let _ = take_off_stick(machine);
    Stage::Ended(last)
}

/// Takes the stick off the machine's next start and forgets the request.
pub fn take_off_stick(machine: &Path) -> Result<(), String> {
    set_keys(machine, &[(STICK_KEY, None)]).map_err(|e| e.message)?;
    let _ = fs::remove_file(machine.join(STICK_IMAGE));
    let _ = fs::remove_file(machine.join(PENDING_FILE));
    Ok(())
}
