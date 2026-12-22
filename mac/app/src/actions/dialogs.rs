// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Actions for Settings (shared + Mac extras), Bug Reports, Shortcuts, Updates, and App Log.

use std::path::PathBuf;
use std::thread;

use guesthouse_core::report::{self, bundle, collect};
use guesthouse_report_core::issue::issue_link_with_words;
use guesthouse_report_core::summary;
use guesthouse_ui::areas::dialogs::{DialogsAction, DialogsField, Key, MacUiAction, PowerAsk};

use crate::actions::library;
use crate::app::App;
use crate::app::message::AppMsg;
use crate::shell::prefs::QuitBehavior;
use crate::view_model::dialogs::OpenSheet;

#[derive(Default)]
pub struct DialogsState {
    pub open: Option<OpenSheet>,
    pub log_read: u64,
    pub report_busy: bool,
    pub report_machine: usize,
    pub report_kind: usize,
    pub report_serial: bool,
    pub report_guest_logs: bool,
    pub report_description: String,
    pub report_contact: String,
    pub report_saved: Option<String>,
    /// The link to a new issue about the report that was saved.
    pub report_issue: Option<String>,
}

/// A report in its file.
pub struct SavedReport {
    pub archive: PathBuf,
    /// The link to a new issue about it, filled in.
    pub issue: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFor {
    InstallInstaller(String),
}

const KINDS: [&str; 6] = ["wont-start", "crashed", "picture", "slow", "install-failed", "other"];

pub fn act(app: &mut App, action: DialogsAction) {
    match action {
        DialogsAction::Key(key) => pressed(app, key),
        DialogsAction::Import => {
            app.more_menu_open = false;
            super::new_machine::choose_bundle(app);
        }
        DialogsAction::OpenAbout => open_sheet(app, OpenSheet::About),
        DialogsAction::OpenShortcuts => open_sheet(app, OpenSheet::Shortcuts),
        DialogsAction::OpenLog => open_sheet(app, OpenSheet::Log),
        DialogsAction::OpenLink(link) => {
            app.shell.open_url(link.address());
        }
        DialogsAction::ReportMachine(idx) => {
            app.areas.dialogs.report_machine = idx;
        }
        DialogsAction::ReportKind(idx) => {
            app.areas.dialogs.report_kind = idx.min(KINDS.len() - 1);
        }
        DialogsAction::ToggleGuestSerial => {
            app.areas.dialogs.report_serial = !app.areas.dialogs.report_serial;
        }
        DialogsAction::ToggleGuestLogs => {
            app.areas.dialogs.report_guest_logs = !app.areas.dialogs.report_guest_logs;
        }
        DialogsAction::SaveReport => start_report_bundle(app),
        DialogsAction::OpenReportIssue => {
            if let Some(link) = &app.areas.dialogs.report_issue {
                app.shell.open_url(link);
            }
        }
        DialogsAction::Mac(mac) => act_mac(app, mac),
        _ => {}
    }
}

/// The window's keys. The palette lists them, and makes way for what they open.
fn pressed(app: &mut App, key: Key) {
    if key != Key::Quit {
        app.palette_open = false;
    }
    match key {
        Key::Quit => {
            if !super::work::hold_close(app) && app.should_allow_close() {
                app.closing.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        // Nothing opens under a sheet unseen, and nothing filled in on one is thrown away.
        _ if super::sheet_open(app) => {}
        Key::NewMachine => super::new_machine::open(app),
        Key::MachineSettings => app.settings_open = true,
        Key::Shortcuts => open_sheet(app, OpenSheet::Shortcuts),
    }
}

/// Opens `sheet` from a menu, a key or the palette, which makes way for it. While another sheet or a
/// question is open nothing opens: a new one would come unseen, or take the place of one half done.
pub fn open_sheet(app: &mut App, sheet: OpenSheet) {
    app.more_menu_open = false;
    app.palette_open = false;
    if super::sheet_open(app) {
        return;
    }
    if sheet == OpenSheet::Log {
        app.areas.dialogs.log_read += 1;
    }
    app.areas.dialogs.open = Some(sheet);
}

/// Settings from a menu or the palette: a page, which a sheet over it would hide.
pub fn open_settings(app: &mut App) {
    pressed(app, Key::MachineSettings);
}

/// Opens Send Report, as `open_sheet` does, and in the place of the log, whose own button asks for it.
/// What was typed and not saved is still there; after a report that was saved it starts anew, about
/// the machine that is shown.
pub fn open_report(app: &mut App) {
    app.more_menu_open = false;
    app.palette_open = false;
    let another = !matches!(app.areas.dialogs.open, None | Some(OpenSheet::Log));
    if another || app.dialog.is_some() || app.areas.new_machine.open {
        return;
    }
    let shown = app.current_id();
    let shown = app.machines.iter().position(|entry| Some(&entry.machine.id) == shown.as_ref());
    let st = &mut app.areas.dialogs;
    if !st.report_busy {
        if st.report_saved.take().is_some() {
            st.report_issue = None;
            st.report_description.clear();
        }
        if st.report_description.is_empty() {
            st.report_machine = shown.unwrap_or(0);
        }
    }
    st.open = Some(OpenSheet::Report);
}

fn start_report_bundle(app: &mut App) {
    if app.areas.dialogs.report_busy {
        return;
    }
    app.areas.dialogs.report_busy = true;
    app.areas.dialogs.report_saved = None;
    app.areas.dialogs.report_issue = None;
    let st = &app.areas.dialogs;
    let chosen_machine = app.machines.get(st.report_machine);
    let req = report::Request {
        machine: chosen_machine.map(|m| m.machine.id.clone()),
        kind: KINDS.get(st.report_kind).copied().unwrap_or("other").to_string(),
        description: st.report_description.clone(),
        contact: st.report_contact.clone(),
        include_serial: st.report_serial,
        include_guest_logs: st.report_guest_logs,
        machine_running: chosen_machine.is_some_and(|m| m.is_running()),
        app_version: app.shell.bundle_info().version,
        driver_version: None,
    };
    let places = collect::Places {
        support: app.support_dir.clone(),
        home: std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp")),
    };
    let tx = app.tx.clone();
    thread::Builder::new()
        .name("bug-report".into())
        .spawn(move || {
            let gathered = collect::collect(&req, &places);
            let made = bundle::prepare(&req, &gathered, &places)
                .map(|made| SavedReport { issue: issue_link(&made), archive: made.archive });
            let _ = tx.send(AppMsg::ReportMade(made));
        })
        .ok();
}

/// A link to a new issue with the report's name, its facts and what the person wrote. An issue is
/// public, so the words are the report's own, which have the names of the person, the Mac and the
/// machines taken out. No line of a log goes in: the agent's log names machines by their folders.
pub(crate) fn issue_link(made: &bundle::Prepared) -> String {
    let name = made.folder.file_name().unwrap_or_default().to_string_lossy();
    let words = made.summary.get(summary::DESCRIPTION).unwrap_or_default();
    issue_link_with_words(&name, &made.summary, words, &[])
}

/// The report is in its file, or why it isn't.
pub fn report_made(app: &mut App, made: Result<SavedReport, String>) {
    app.areas.dialogs.report_busy = false;
    let told = made.map(|SavedReport { archive, issue }| {
        let archive = archive.to_string_lossy().into_owned();
        app.areas.dialogs.report_saved = Some(archive.clone());
        app.areas.dialogs.report_issue = Some(issue);
        Some(archive)
    });
    super::work::report(app, "Bug Report", told);
}

/// Leaves the ready page of the shown machine's finished install for good.
pub fn mark_install_seen(app: &mut App) {
    if let Some(id) = app.current_id() {
        app.seen_installs.insert(id);
        crate::shell::prefs::Prefs::set_seen_installs(
            app.shell.as_ref(),
            app.custom_support_dir,
            &app.seen_installs,
        );
    }
}

fn act_mac(app: &mut App, action: MacUiAction) {
    match action {
        MacUiAction::OverviewBanner(action_id) => {
            if let Some(id) = app.current_id() {
                library::handle_banner_action(app, &id, &action_id);
            }
        }
        MacUiAction::InstallChoice(choice) => {
            if let Some(id) = app.current_id() {
                library::handle_install_choice(app, &id, &choice);
            }
        }
        MacUiAction::MarkInstallSeen => mark_install_seen(app),
        MacUiAction::RefreshTelemetry => {
            app.refresh_telemetry_now();
        }
        MacUiAction::Power(id, ask) => {
            app.more_menu_open = false;
            match ask {
                PowerAsk::Pause => app.pause_machine(id),
                PowerAsk::Continue => app.continue_machine(id),
                PowerAsk::ShutDown => app.shutdown_machine(&id),
                PowerAsk::Restart => app.restart_machine(&id),
                PowerAsk::ForceRestart => app.force_restart_machine(&id),
                PowerAsk::ForceOff => app.force_off_machine(&id),
            }
        }
        MacUiAction::ToggleMenuBarItem => {
            app.prefs.show_in_menu_bar = !app.prefs.show_in_menu_bar;
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
            app.sync_menu_bar();
        }
        MacUiAction::SetQuitBehavior(idx) => {
            app.prefs.quit_behavior = match idx {
                1 => QuitBehavior::KeepRunning,
                2 => QuitBehavior::ShutDownAll,
                _ => QuitBehavior::Ask,
            };
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
        }
        MacUiAction::ToggleNotifications => {
            app.set_toast("Notifications are managed in macOS System Settings", false);
        }
        MacUiAction::ToggleShortcutsToGuest => {
            app.prefs.shortcuts_on_focus = !app.prefs.shortcuts_on_focus;
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
        }
        MacUiAction::ToggleNightlyUpdates => {
            app.nightly_updates = !app.nightly_updates;
            app.prefs.nightly_updates = Some(app.nightly_updates);
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
            let ver = app.shell.bundle_info().version;
            app.updates.start_check(
                ver,
                app.prefs.skipped_version.clone(),
                app.nightly_updates,
                app.tx.clone(),
            );
        }
        MacUiAction::ShowMachinesInFinder => {
            app.shell.show_in_finder(&app.support_dir.to_string_lossy());
        }
        MacUiAction::CopyCliPath => {
            let exe = app.shell.bundle_info().exe_path;
            app.set_toast(format!("CLI path: {exe}"), false);
        }
    }
}

pub fn set_field(app: &mut App, field: DialogsField, value: String) {
    match field {
        DialogsField::ReportDescription => {
            app.areas.dialogs.report_description = value;
        }
        DialogsField::ReportContact => {
            app.areas.dialogs.report_contact = value;
        }
    }
}

pub fn chosen_path(app: &mut App, target: PathFor, paths: Vec<PathBuf>) {
    let Some(first) = paths.into_iter().next() else {
        return;
    };
    match target {
        PathFor::InstallInstaller(machine_id) => {
            library::chosen_install_installer(app, &machine_id, first);
        }
    }
}
