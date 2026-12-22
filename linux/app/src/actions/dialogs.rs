//! The Dialogs area's actions (the report, the log, About, Preferences, keyboard shortcuts, the main menu's entries): what its controls ask, what is typed in its fields, the
//! files chosen for it, and its jobs' answers. Its view-model is `view_model/dialogs.rs`; the window's
//! side is `shared/ui/src/areas/dialogs.rs`. `linux/app/README.md` says how to add to it.
//!
//! Preferences are the shared Settings page; this area answers the rows of the GTK app's it adds
//! (the tray, notifications, the desktop's shortcuts in a screen). The report is `dialogs_report.rs`.

#[path = "dialogs_report.rs"]
mod report;

pub use report::{Report, open_report, report_asked};

use crate::app::{App, Message};
use crate::shell::{self, prefs};
use guesthouse_app_core::log::read_log;
use guesthouse_app_core::report::{Bundle, Collection};
use guesthouse_app_core::screen::keys;
use guesthouse_ui::TabId;
use guesthouse_ui::UiAction;
use guesthouse_ui::areas::dialogs::{DialogsAction, DialogsField, Key};
use serde_json::{Value, json};
use std::path::PathBuf;

/// What the area keeps between messages, in `App::areas.dialogs`.
#[derive(Debug)]
pub struct DialogsState {
    /// The two preferences the Settings page shows switches for, read as the app starts (`started`)
    /// and saved as they change.
    pub notifications: bool,
    pub shortcuts_to_guest: bool,
    /// The area's dialog that is open.
    pub open: Option<Open>,
    /// Each read of the log gets a number, so an older one that ends late is ignored.
    reads: u64,
}

impl Default for DialogsState {
    /// As the GTK app has them until they are read: both on.
    fn default() -> Self {
        Self { notifications: true, shortcuts_to_guest: true, open: None, reads: 0 }
    }
}

#[derive(Debug)]
pub enum Open {
    About,
    /// `None` while it is read; the read's number.
    Log(Option<String>, u64),
    PluginDetails(guesthouse_ui::areas::dialogs::PluginDetailsVm),
    Shortcuts,
    Report(Box<Report>),
}

/// Its jobs' answers, as `Message::Dialogs`.
pub enum DialogsMsg {
    LogRead(u64, String),
    /// The machine the report is about unless the person chooses: the latest to have run.
    Latest(Option<String>),
    Gathered(u32, Box<Collection>),
    Written(Result<Box<Bundle>, String>),
    Copied(Result<PathBuf, String>),
    /// Written and sent: the report and the ID the server gave it, or why it wasn't sent.
    Sent(Result<(Box<Bundle>, String), String>),
    IssueLink(String),
}

/// What a chooser it opened was for (`App::choose_paths`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFor {
    SaveReport,
}

/// Reads the preferences the Settings page shows, as `App::new` reads the look: once, as the app
/// starts (`App::start`), from the small preferences file.
pub fn started(app: &mut App) {
    let prefs = app.prefs();
    app.areas.dialogs.notifications = prefs::wants_notifications(&prefs);
    app.areas.dialogs.shortcuts_to_guest = keys::shortcuts_on_focus(&prefs);
}

/// The window's Escape, its scrim, a sheet's close: the area's dialog closes.
pub fn close(app: &mut App) {
    app.areas.dialogs.open = None;
}

/// Whether a sheet or a question is open over the page: the window's own, or an area's (New Machine's,
/// setup's, the recipe viewer, the Dialogs area's). A key or a menu's entry that opens one then does
/// nothing, and Escape closes it. Settings is a page, not one of them.
pub(super) fn sheet_open(app: &App) -> bool {
    app.palette.is_some()
        || app.question.is_some()
        || app.areas.dialogs.open.is_some()
        || app.areas.new_machine.is_open()
}

pub(super) fn show(app: &mut App, open: Open) {
    app.more_menu_open = false;
    app.areas.dialogs.open = Some(open);
}

pub fn act(app: &mut App, action: DialogsAction) {
    match action {
        DialogsAction::Key(key) => pressed(app, key),
        // Two flows of other areas, reached from the menu.
        DialogsAction::Import => {
            app.more_menu_open = false;
            crate::actions::storage::act(app, guesthouse_ui::areas::storage::StorageAction::Import);
        }
        DialogsAction::RunSetup => crate::actions::new_machine::setup::run_again(app),
        // As by a key: over another sheet one would come unseen, or take the place of one half done.
        DialogsAction::OpenLog | DialogsAction::OpenShortcuts | DialogsAction::OpenAbout
            if sheet_open(app) =>
        {
            app.more_menu_open = false;
        }
        DialogsAction::OpenLog => open_log(app),
        DialogsAction::OpenShortcuts => show(app, Open::Shortcuts),
        DialogsAction::OpenAbout => show(app, Open::About),
        DialogsAction::OpenLink(link) => open_in_browser(app, link.address()),
        DialogsAction::ToggleTray => toggle_tray(app),
        DialogsAction::ToggleNotifications => {
            let on = !app.areas.dialogs.notifications;
            app.areas.dialogs.notifications = on;
            app.remember(fields(json!({ prefs::NOTIFICATIONS: on })));
        }
        DialogsAction::ToggleShortcutsToGuest => {
            let on = !app.areas.dialogs.shortcuts_to_guest;
            app.areas.dialogs.shortcuts_to_guest = on;
            app.remember(fields(json!({ keys::SHORTCUTS_ON_FOCUS: on })));
        }
        DialogsAction::ReportMachine(_)
        | DialogsAction::ReportKind(_)
        | DialogsAction::ToggleGuestSerial
        | DialogsAction::ToggleGuestLogs
        | DialogsAction::SaveReport
        | DialogsAction::SendReport
        | DialogsAction::OpenReportIssue => report::act(app, action),
        DialogsAction::Mac(guesthouse_ui::areas::dialogs::MacUiAction::Power(id, ask)) => {
            app.more_menu_open = false;
            app.power_machine(&id, ask);
        }
        DialogsAction::Mac(_) => {}
    }
}

/// The library's keys, as the GTK app's window answers them (`window/actions.rs`).
fn pressed(app: &mut App, key: Key) {
    match key {
        Key::Quit => app.quit(),
        _ if sheet_open(app) => {}
        Key::NewMachine => crate::actions::act(app, UiAction::OpenNewMachine),
        // A machine's settings are its pages here: the first after Overview, as a screen's ask opens.
        Key::MachineSettings if !app.machines.is_empty() => {
            app.more_menu_open = false;
            app.show_machine();
            app.tab = TabId::Display;
        }
        Key::MachineSettings => {}
        Key::Shortcuts => show(app, Open::Shortcuts),
    }
}

fn open_log(app: &mut App) {
    let state = &mut app.areas.dialogs;
    state.reads += 1;
    let read = state.reads;
    show(app, Open::Log(None, read));
    app.jobs
        .spawn("read the log", move |context| Message::Dialogs(DialogsMsg::LogRead(read, read_log(context))));
}

/// Puts the icon in the tray or takes it out, and remembers whether it's there now, as the GTK app's
/// switch does. A desktop with no tray leaves it out, and says so.
fn toggle_tray(app: &mut App) {
    let wanted = app.tray.is_none();
    if wanted {
        app.put_up_tray();
    } else if let Some(tray) = app.tray.take() {
        tray.stop();
    }
    let there = app.tray.is_some();
    app.remember(fields(json!({ prefs::TRAY: there })));
    if wanted && !there {
        app.problem("This desktop has no tray for the icon to go in.");
    }
}

fn fields(value: Value) -> guesthouse_app_core::settings::Fields {
    match value {
        Value::Object(fields) => fields,
        _ => Default::default(),
    }
}

fn open_in_browser(app: &mut App, address: &str) {
    if let Err(error) = shell::open_in_desktop(address) {
        app.problem(format!("{address} could not be opened: {error}"));
    }
}

pub fn typed(app: &mut App, field: DialogsField, value: String) {
    report::typed(app, field, value);
}

pub fn chosen(app: &mut App, what: PathFor, paths: Vec<PathBuf>) {
    match what {
        PathFor::SaveReport => report::chosen(app, paths),
    }
}

pub fn took(app: &mut App, msg: DialogsMsg) {
    match msg {
        DialogsMsg::LogRead(read, text) => {
            if let Some(Open::Log(shown, at)) = &mut app.areas.dialogs.open
                && *at == read
            {
                *shown = Some(text);
            }
        }
        DialogsMsg::IssueLink(link) => open_in_browser(app, &link),
        msg => report::took(app, msg),
    }
}
