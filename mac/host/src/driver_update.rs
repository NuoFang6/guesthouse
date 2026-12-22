// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Install, Update and Reinstall Driver for a machine that is already installed.
//!
//! The Mac host has no agent in the guest and no network door into it, so a driver goes in the way
//! the install put the first one in: on a stick. When the person asks, the newest published package
//! is fetched and checked exactly as the install fetches it (`driver::fetch_package_of`: a manifest
//! signed by a release key, every file against its SHA-256, safe names, no private key), put on a
//! stick with a list of what to run (`carrier`), and the stick is attached to the machine's next
//! start. In the guest a start-time task finds the stick and does it:
//!
//! - **Windows**: a scheduled task (`windows_task`), registered at the first logon of an install
//!   from this version. A machine installed before it needs the person to run `ONE_TIME_COMMAND`
//!   once, and the page says so instead of pretending.
//! - **Linux**: the driver's service every install from the Mac has (`ubuntu::DRIVER_RUNNER`).
//!   One installed before this version puts in any newer version, but not the same one again.
//!
//! The guest reports on the channel the install already reads, the stick's `GHSTAT.TXT` on Windows
//! and the serial port on Linux, and only a version and a result code are taken from it
//! (`report`). When the machine is off with a final result, the stick comes off (`request`).
//!
//! A Windows machine with the clipboard's port that has not reported its serial driver and helper
//! gets them on the same stick, after the driver, or alone when asked (`clipboard_parts`).

pub mod carrier;
pub mod clipboard_parts;
pub mod offer;
pub mod report;
pub mod request;
pub mod windows_task;

use crate::driver_version;
use crate::install::driver::{self, LINUX, LINUX_DEBIAN, LINUX_FEDORA, Package, WINDOWS};
use crate::install::fetch::Transport;
use crate::install::plan::{Guest, Step};
use crate::install::state::{self, Phase, StepStatus};
use crate::install::virtio_win::{self, VirtioDriver};
use offer::{Action, Facts};
use request::{Pending, Stage};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

/// The newest published version, as the last look at the file site found it, kept beside the
/// packages so the page can offer Update without asking the site each time.
const PUBLISHED_FILE: &str = "published-version.txt";

/// A machine, by its folders.
pub struct Machine<'a> {
    /// Guesthouse's support folder, which holds `Downloads`.
    pub support: &'a Path,
    pub folder: &'a Path,
    /// Its run folder, which holds the `serial.log` since it was last started, over restarts.
    pub run_folder: &'a Path,
}

/// The package a guest's driver comes in.
pub fn package_of(guest: Guest) -> &'static Package {
    match guest {
        Guest::Windows => &WINDOWS,
        Guest::Ubuntu => &LINUX,
        Guest::Debian => &LINUX_DEBIAN,
        Guest::Fedora => &LINUX_FEDORA,
    }
}

fn downloads(support: &Path) -> PathBuf {
    support.join("Downloads")
}

/// The version on the last verified manifest, falling back to a kept package before the first check.
pub fn published_version(support: &Path, guest: Guest) -> Option<String> {
    let package = package_of(guest);
    let downloads = downloads(support);
    fs::read_to_string(downloads.join(package.folder).join(PUBLISHED_FILE))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|version| guesthouse_update_check::is_version(version))
        .or_else(|| {
            let folder = driver::kept_package_of(package, &downloads)?;
            let text = fs::read_to_string(folder.join(package.manifest)).ok()?;
            Some(driver::Manifest::parse_for(package, &text).ok()?.version)
        })
}

/// Asks the file site for `guest`'s manifest, takes it only when a release key signed it, and keeps
/// its version. Downloads nothing else.
pub fn look_for_published(
    support: &Path,
    guest: Guest,
    transport: &mut dyn Transport,
) -> Result<String, String> {
    let package = package_of(guest);
    let text = transport.text(&format!("{}{}", package.base, package.manifest)).map_err(|e| e.message)?;
    let manifest = driver::Manifest::parse_signed(package, &text, &transport.release_keys())?;
    keep_release(support, package, &manifest, &text)?;
    Ok(manifest.version)
}

const VERIFIED_MANIFEST: &str = "published-manifest.json";

fn keep_release(
    support: &Path,
    package: &Package,
    manifest: &driver::Manifest,
    text: &str,
) -> Result<(), String> {
    let dir = downloads(support).join(package.folder);
    fs::create_dir_all(&dir)
        .and_then(|_| fs::write(dir.join(VERIFIED_MANIFEST), text))
        .map_err(|e| format!("Cannot save the signed driver manifest: {e}"))?;
    keep_published(support, package, &manifest.version)
}

fn host_advice(manifest: &driver::Manifest, host: &str, installed: Option<&str>) -> Option<String> {
    use guesthouse_update_check::newer;
    let required = manifest.macos_features_from.as_deref()?;
    if !newer(required, host) || installed.is_some_and(|v| newer(v, &manifest.version)) {
        return None;
    }
    Some(format!(
        "Update Guesthouse on your Mac to {required} or later first to use all Kosmodrom features in driver {}. This Mac runs Guesthouse {host}.",
        manifest.version
    ))
}

/// Offline advice from the last signed check, only for the release currently shown to the user.
pub fn published_host_advice(support: &Path, guest: Guest, host: &str, status: &Value) -> Option<String> {
    let package = package_of(guest);
    let text = fs::read_to_string(downloads(support).join(package.folder).join(VERIFIED_MANIFEST)).ok()?;
    let manifest =
        driver::Manifest::parse_signed(package, &text, guesthouse_update_check::signed::RELEASE_KEYS).ok()?;
    if status["published"].as_str()? != manifest.version {
        return None;
    }
    host_advice(&manifest, host, status["installed"].as_str())
}

fn keep_published(support: &Path, package: &Package, version: &str) -> Result<(), String> {
    let folder = downloads(support).join(package.folder);
    fs::create_dir_all(&folder)
        .and_then(|_| fs::write(folder.join(PUBLISHED_FILE), format!("{version}\n")))
        .map_err(|e| format!("Cannot save the published driver version: {e}"))
}

/// What an install's last start reported, kept for the page: the driver's version and the
/// start-time task. Called by the install's first start with all the guest said.
pub fn note_install(machine: &Path, said: &str) {
    request::keep_heard(machine, &report::parse(said, false));
    // The first logon restarts Windows after the helper went in, so nobody has to sign in again.
    clipboard_parts::forget_sign_in(machine);
}

/// The facts the rules look at, from the machine's folder. A request on its way is settled first
/// when the machine is off.
fn facts_of<'a>(
    m: &Machine,
    running: bool,
    installed: Option<&'a str>,
    published: Option<&'a str>,
) -> Facts<'a> {
    let info = state::load(m.folder);
    let driver_step = info.as_ref().and_then(|i| i.steps.iter().find(|s| s.step == Step::InstallDriver));
    let pending = request::pending(m.folder);
    Facts {
        guest: info.as_ref().map(|i| i.guest),
        install_finished: info.as_ref().is_some_and(|i| i.state == Phase::Done),
        install_put_driver_in: driver_step.map(|s| s.status == StepStatus::Done),
        running,
        pending: pending.is_some(),
        pending_clipboard: pending.is_some_and(|p| p.action == Action::Clipboard),
        installed,
        published,
        start_task: request::start_task(m.folder).is_some(),
    }
}

struct RequestOptions<'a> {
    serial: &'a VirtioDriver,
    mac: Option<MacHost<'a>>,
}

pub struct MacHost<'a> {
    pub version: &'a str,
    pub displayed_advice: Option<&'a str>,
}

/// Asks for `action`: fetches and checks the newest package, makes the stick and attaches it to
/// the next start, with the clipboard's parts the machine wants. Clipboard asks for those parts
/// alone. Refused unless the page would offer it now. Takes a while: off the main thread.
pub fn ask(
    m: &Machine,
    action: Action,
    running: bool,
    transport: &mut dyn Transport,
    now_seconds: u64,
    make_stick: &mut request::MakeStick,
) -> Result<Pending, String> {
    ask_with_serial(
        m,
        action,
        running,
        transport,
        now_seconds,
        make_stick,
        RequestOptions { serial: &virtio_win::SERIAL, mac: None },
    )
}

/// A button showing a host advisory may continue on this Mac. If the freshly verified
/// package has a different advisory, surface it before downloading any payload.
pub fn ask_on_mac(
    m: &Machine,
    action: Action,
    host: MacHost,
    transport: &mut dyn Transport,
    now_seconds: u64,
    make_stick: &mut request::MakeStick,
) -> Result<Pending, String> {
    ask_with_serial(
        m,
        action,
        false,
        transport,
        now_seconds,
        make_stick,
        RequestOptions { serial: &virtio_win::SERIAL, mac: Some(host) },
    )
}

/// As `ask`, with the serial driver's pins given: the tests' stand-in site serves other bytes.
fn ask_with_serial(
    m: &Machine,
    action: Action,
    running: bool,
    transport: &mut dyn Transport,
    now_seconds: u64,
    make_stick: &mut request::MakeStick,
    options: RequestOptions,
) -> Result<Pending, String> {
    let RequestOptions { serial, mac } = options;
    let installed = driver_version::reported_version(m.folder);
    let guest = state::load(m.folder).map(|info| info.guest);
    let published = guest.and_then(|guest| published_version(m.support, guest));
    let facts = facts_of(m, running, installed.as_deref(), published.as_deref());
    let mut wanted = clipboard_parts::wanted(m.folder, guest);
    // Refresh the bundled binary on every Windows driver install, even when
    // this machine already has the current clipboard protocol.
    if action != Action::Clipboard
        && guest == Some(Guest::Windows)
        && crate::install::windows::osmose_helper().is_some()
        && !wanted.contains(&clipboard_parts::Part::ClipboardHelper)
    {
        wanted.push(clipboard_parts::Part::ClipboardHelper);
    }
    let offered = if action == Action::Clipboard {
        let carried = request::pending(m.folder).is_some_and(|p| !p.parts.is_empty());
        clipboard_parts::offer(&facts, &wanted, carried)
    } else {
        offer::offers(&facts).into_iter().find(|o| o.action == action)
    };
    match (guest, offered) {
        (Some(guest), Some(offer)) if offer.off_because.is_none() && action == Action::Clipboard => {
            let parts = clipboard_parts::gather(&wanted, serial, transport, &downloads(m.support));
            if parts.parts.is_empty() {
                return Err(parts.left_out.unwrap_or_else(|| "The clipboard's parts are already in.".into()));
            }
            // The serial driver may have taken a while to download. Recheck
            // the machine and its pending stick just as for graphics updates.
            let live = crate::process::read_file(&m.run_folder.join(crate::agent::PID_FILE))
                .is_some_and(|pid| crate::process::is_running(&pid));
            let facts = facts_of(m, live, installed.as_deref(), published.as_deref());
            let offer = clipboard_parts::offer(&facts, &wanted, false)
                .ok_or_else(|| offer::NOT_INSTALLED_HERE.to_owned())?;
            if let Some(reason) = offer.off_because {
                return Err(reason.into());
            }
            request::prepare(m.folder, guest, None, &parts, action, now_seconds, make_stick)
        }
        (Some(guest), Some(offer)) if offer.off_because.is_none() => {
            let package = package_of(guest);
            let folder =
                driver::fetch_package_checked(package, transport, &downloads(m.support), |manifest, text| {
                    keep_release(m.support, package, manifest, text)?;
                    if let Some(host) = mac
                        && let Some(message) = host_advice(manifest, host.version, installed.as_deref())
                        && host.displayed_advice != Some(message.as_str())
                    {
                        return Err(message);
                    }
                    Ok(())
                })
                .map_err(|e| e.message)?;
            // The parts come along when they can; one that cannot be had stays behind, never the driver.
            let parts = clipboard_parts::gather(&wanted, serial, transport, &downloads(m.support));
            // The release can change between the offer and the download, and the VM can start
            // while the files are being fetched. Check again before touching its stick.
            let manifest = fs::read_to_string(folder.join(package.manifest)).map_err(|e| e.to_string())?;
            let version = driver::Manifest::parse_for(package, &manifest)?.version;
            let live = crate::process::read_file(&m.run_folder.join(crate::agent::PID_FILE))
                .is_some_and(|pid| crate::process::is_running(&pid));
            let installed = driver_version::reported_version(m.folder);
            let facts = facts_of(m, live, installed.as_deref(), Some(&version));
            let offer = offer::offers(&facts)
                .into_iter()
                .find(|o| o.action == action)
                .ok_or_else(|| format!("{} is no longer offered for this machine.", action.title()))?;
            if let Some(reason) = offer.off_because {
                return Err(reason.into());
            }
            let pending = request::prepare(
                m.folder,
                guest,
                Some((package, &folder)),
                &parts,
                action,
                now_seconds,
                make_stick,
            )?;
            Ok(pending)
        }
        (_, Some(offer)) => Err(offer.off_because.unwrap_or(offer::NOT_INSTALLED_HERE).to_owned()),
        (_, None) => Err(format!("{} is not offered for this machine now.", action.title())),
    }
}

/// Takes a waiting request back while the machine is off: the stick comes off.
pub fn cancel(m: &Machine, running: bool) -> Result<(), String> {
    if running {
        return Err(offer::RUNNING.to_owned());
    }
    request::take_off_stick(m.folder)
}

/// Everything the page shows about the driver, as JSON: the version in place (or null, shown as
/// not reported), the buttons with the reason one is off, a request on its way, how the last one
/// went, and the one-time command when the machine needs it.
pub fn status(m: &Machine, running: bool) -> Value {
    let guest = state::load(m.folder).map(|info| info.guest);
    let mut stage = None;
    if let (Some(guest), Some(pending)) = (guest, request::pending(m.folder)) {
        let said = request::guest_said(guest, m.folder, m.run_folder, &pending);
        stage = Some((request::settle(m.folder, guest, &pending, &said, running), pending));
    }
    let installed = driver_version::reported_version(m.folder);
    let published = guest.and_then(|guest| published_version(m.support, guest));
    let facts = facts_of(m, running, installed.as_deref(), published.as_deref());
    let offers: Vec<Value> = offer::offers(&facts)
        .into_iter()
        .map(|o| {
            json!({"action": o.action.name(), "title": o.action.title(), "enabled": o.off_because.is_none(),
                   "reason": o.off_because})
        })
        .collect();
    let title = guest.map_or("the guest", Guest::title);
    let needs_command = offer::needs_one_time_command(&facts);
    // A request for the clipboard's parts alone is the Clipboard section's to show.
    let driver_stage = stage.as_ref().filter(|(_, pending)| pending.action != Action::Clipboard);
    let (pending, message) = match driver_stage {
        Some((Stage::Ended(last), _)) => (Value::Null, Some(words::ended(last, title))),
        Some((Stage::NeedsRestart, pending)) => {
            (pending_json(pending, "restart"), Some(words::needs_restart(&pending.version)))
        }
        Some((Stage::Waiting, pending)) if needs_command => {
            (pending_json(pending, "waiting"), Some(words::run_command_now(&pending.version)))
        }
        Some((Stage::Waiting, pending)) => {
            (pending_json(pending, "waiting"), Some(words::waiting(&pending.version, title, running)))
        }
        Some((Stage::ClipboardEnded, _)) | None => {
            let ended = request::last(m.folder).map(|last| words::ended(&last, title));
            (Value::Null, ended.or_else(|| needs_command.then(|| words::OLDER_WINDOWS.to_owned())))
        }
    };
    // Shown with whatever else the page says, as it is about the clock, not the driver.
    let message = match (message, guest.filter(|_| helper_is_old(m.folder)).map(words::old_helper)) {
        (Some(message), Some(helper)) => Some(format!("{message} {helper}")),
        (message, helper) => message.or(helper),
    };
    let waiting_for_command = needs_command && matches!(driver_stage, Some((Stage::Waiting, _)));
    let clipboard =
        clipboard_parts::status(m.folder, &facts, stage.as_ref().map(|(s, p)| (s, p)), needs_command);
    json!({
        "installed": installed,
        "published": published,
        "offers": offers,
        "pending": pending,
        "message": message,
        "command": waiting_for_command.then_some(windows_task::ONE_TIME_COMMAND),
        "clipboard": clipboard,
    })
}

/// The machine's helper said a version before the one that sets the clock after the Mac sleeps.
fn helper_is_old(folder: &Path) -> bool {
    crate::guest_channel::reported_helper(folder).is_some_and(|v| v < crate::guest_channel::CLOCK_HELPER)
}

fn pending_json(pending: &Pending, stage: &str) -> Value {
    json!({"action": pending.action.name(), "version": pending.version, "stage": stage})
}

/// The page's sentences, here so the tests hold them.
pub mod words {
    use super::request::Last;
    use crate::install::plan::Guest;

    pub const OLDER_WINDOWS: &str = "This machine was installed before driver updates were possible. \
        When you choose a button below, Guesthouse shows one command to run once inside Windows.";

    pub fn run_command_now(version: &str) -> String {
        format!(
            "This machine was installed before driver updates were possible. Start it, open PowerShell \
             in Windows with Run as Administrator, and run this once. It puts driver {version} in now \
             and restarts Windows; later drivers go in by themselves at a start."
        )
    }

    pub fn waiting(version: &str, title: &str, running: bool) -> String {
        // A request is only made while the machine is off, so a running one started with the stick.
        if running {
            format!(
                "Driver {version} is going in during this start. {title} restarts once by itself if needed."
            )
        } else {
            format!(
                "Driver {version} goes in at the machine's next start. {title} restarts once by itself if needed."
            )
        }
    }

    /// A helper from before `guest_channel::CLOCK_HELPER`: what happens and what brings the new one.
    pub fn old_helper(guest: Guest) -> String {
        let how = match guest {
            Guest::Windows => "A newer Guesthouse brings the new one",
            _ => "A newer driver package brings the new one",
        };
        format!(
            "This machine's guest helper is older than this Guesthouse, so {}'s clock can stay behind after the Mac sleeps. {how}.",
            guest.title()
        )
    }

    pub fn needs_restart(version: &str) -> String {
        format!("Driver {version} is in and takes effect after a restart.")
    }

    pub fn ended(last: &Last, title: &str) -> String {
        let version = &last.version;
        if last.installed {
            return format!("Driver {version} went in.");
        }
        let code = last.code.as_deref().unwrap_or("no code");
        match &last.still {
            Some(still) => format!(
                "Driver {version} did not go in ({code}). The driver that was there, {still}, is still in place."
            ),
            None => format!(
                "Driver {version} did not go in ({code}). {title} did not say which driver it has now."
            ),
        }
    }
}

#[cfg(test)]
mod tests;
