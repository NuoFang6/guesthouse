//! The Dialogs area: the problem report, the log, About, Preferences, keyboard shortcuts, and the main menu's entries.
//!
//! GTK source to match: `linux/app-gtk/src/` report_dialog/, log_dialog.rs, about.rs, preferences.rs; `window/actions.rs`, `window/library_page.rs`'s menu. The view is `dialogs_view.rs`; `shared/ui/README.md` says how to add to
//! both.
//!
//! Preferences are the shared Settings sheet's (`modals.rs`), with the GTK app's rows it lacks drawn
//! from `DialogsArea::preferences`; the main menu is the titlebar's more menu, from `DialogsArea::menu`.

use crate::model::{AppModel, UiAction};

/// What the area shows for the whole app, in `AppModel::areas.dialogs`. Each section is an `Option`: a host that
/// leaves it `None` (the Windows app leaves all of them) shows nothing of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DialogsArea {
    /// The Settings sheet's rows the GTK app's Preferences have and the sheet doesn't.
    pub preferences: Option<PreferencesVm>,
    /// Mac-specific Settings rows (menu bar, quit behavior, notifications, QEMU and CLI paths).
    pub mac_settings: Option<MacSettingsVm>,
    /// The more menu holds the host's main menu in place of its own Settings and Send Report.
    pub menu: bool,
    /// Omit Linux's "Run Setup Again" entry from `menu`.
    pub hide_run_setup: bool,
    /// The window sends the library's keys (`Key`) to the host.
    pub keys: bool,
    /// The area's dialog that is open.
    pub open: Option<DialogsSheet>,
}

/// Mac-specific Settings rows inside the shared Settings sheet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacSettingsVm {
    pub menu_bar_item: bool,
    /// `0` = Ask, `1` = Keep Running, `2` = Shut Down All.
    pub quit_behavior: usize,
    pub notifications: bool,
    pub shortcuts_to_guest: bool,
    pub nightly_updates: bool,
    pub machines_folder: String,
    pub qemu_path: String,
    pub qemu_status: String,
    pub agent_route: String,
    pub guesthouse_vm_path: Option<String>,
}

/// The GTK app's Preferences rows, as switches: its Running and Machine Screens groups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreferencesVm {
    /// Keep Running in the Tray.
    pub tray: bool,
    pub notifications: bool,
    /// Send Desktop Shortcuts to the Guest.
    pub shortcuts_to_guest: bool,
}

/// One of the area's dialogs.
#[derive(Clone, Debug, PartialEq)]
pub enum DialogsSheet {
    About(AboutVm),
    Log(LogVm),
    PluginDetails(PluginDetailsVm),
    Shortcuts(ShortcutsVm),
    Report(ReportSheetVm),
}

/// About Guesthouse. Its words are the GTK app's, in the view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AboutVm {
    pub version: String,
    /// The app's icon, an SVG, drawn above its name.
    pub icon_svg: Option<&'static [u8]>,
}

/// Read-only details from the reviewed package, kept together while the plugin list refreshes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginDetailsVm {
    pub title: &'static str,
    pub name: String,
    pub text: std::sync::Arc<str>,
}

/// The end of the app's log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogVm {
    /// The log file, under the title.
    pub path: String,
    /// `None` while it is read.
    pub text: Option<String>,
    /// A new number each time the log is read, so the view scrolls to its end once each time.
    pub read: u64,
}

/// The keys, by group: each a title and its keys as a label ("Ctrl+N").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShortcutsVm {
    pub groups: Vec<(String, Vec<(String, String)>)>,
}

/// Send Report: what the person chose, what they wrote, and what the report holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReportSheetVm {
    /// The machines by name, then the choice of none.
    pub machines: Vec<String>,
    pub machine: usize,
    pub kinds: Vec<String>,
    pub kind: usize,
    pub guest_serial: bool,
    pub guest_logs: bool,
    /// Said above the rows when the report would be thin, and how to make it fuller.
    pub thin: Option<String>,
    pub description: String,
    pub contact: String,
    /// The files it holds and what isn't in it, or that it is being gathered.
    pub contents: String,
    /// Gathered, and nothing is being written: it can be saved.
    pub ready: bool,
    /// Where it was saved, once it was: the dialog then offers an issue.
    pub saved: Option<String>,
    /// Sending, on a host that sends reports; `None` shows no Send.
    pub send: Option<ReportSendVm>,
}

/// Send Report's sending: under way, the ID the server gave, or why it wasn't sent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReportSendVm {
    pub sending: bool,
    /// Once sent: the dialog says it and then offers an issue.
    pub id: Option<String>,
    /// Why the last try wasn't sent; it can be tried again or saved.
    pub problem: Option<String>,
}

/// The pages the area opens in the browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Website,
    Issues,
    Discord,
}

impl Link {
    pub fn address(self) -> &'static str {
        match self {
            Self::Website => "https://guesthouse.ruxn.com",
            Self::Issues => "https://github.com/ruxnlabs/guesthouse/issues",
            Self::Discord => "https://discord.gg/rN3VARayZV",
        }
    }
}

/// The library's keys, as the GTK app's window has them (`window/actions.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Ctrl+N.
    NewMachine,
    /// Ctrl+comma: the selected machine's settings.
    MachineSettings,
    /// Ctrl+Q.
    Quit,
    /// Ctrl+?.
    Shortcuts,
}

/// What the area's controls ask of the host, as `UiAction::Dialogs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogsAction {
    Key(Key),
    /// The main menu's.
    Import,
    RunSetup,
    OpenLog,
    OpenShortcuts,
    OpenAbout,
    OpenLink(Link),
    /// The Settings sheet's switches.
    ToggleTray,
    ToggleNotifications,
    ToggleShortcutsToGuest,
    /// Send Report's.
    ReportMachine(usize),
    ReportKind(usize),
    ToggleGuestSerial,
    ToggleGuestLogs,
    SaveReport,
    SendReport,
    OpenReportIssue,
    /// Mac-only actions (`dialogs_mac.rs`, `install_view.rs`, `overview.rs`).
    Mac(MacUiAction),
}

/// Actions specific to the Mac host shell, overview extras, and install view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MacUiAction {
    OverviewBanner(String),
    RefreshTelemetry,
    InstallChoice(String),
    MarkInstallSeen,
    ToggleMenuBarItem,
    SetQuitBehavior(usize),
    ToggleNotifications,
    ToggleShortcutsToGuest,
    ToggleNightlyUpdates,
    ShowMachinesInFinder,
    ChooseQemu,
    CopyCliPath,
    /// One of the more menu's power entries (`MachineVm::power_menu`) for the machine of that key.
    Power(String, PowerAsk),
}

/// How a machine is stopped or restarted from the more menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAsk {
    Pause,
    Continue,
    /// The guest is asked to power off (ACPI power button).
    ShutDown,
    /// The guest is asked to power off, and the machine is started again once it has.
    Restart,
    /// The machine is reset at once, the guest not asked.
    ForceRestart,
    /// The machine is ended at once, the guest not asked.
    ForceOff,
}

/// The area's text fields, as `TextFieldId::Dialogs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DialogsField {
    ReportDescription,
    ReportContact,
    MacQemuPath,
}

fn report_mut(model: &mut AppModel) -> Option<&mut ReportSheetVm> {
    match model.areas.dialogs.open.as_mut()? {
        DialogsSheet::Report(report) => Some(report),
        _ => None,
    }
}

/// The value a field shows.
pub(crate) fn read_field(model: &AppModel, field: DialogsField) -> String {
    if field == DialogsField::MacQemuPath {
        return model.areas.dialogs.mac_settings.as_ref().map(|m| m.qemu_path.clone()).unwrap_or_default();
    }
    let Some(DialogsSheet::Report(report)) = &model.areas.dialogs.open else { return String::new() };
    match field {
        DialogsField::ReportDescription => report.description.clone(),
        DialogsField::ReportContact => report.contact.clone(),
        DialogsField::MacQemuPath => unreachable!(),
    }
}

/// Keeps what was typed in a field until the host's next model says it too.
pub(crate) fn write_field(model: &mut AppModel, field: DialogsField, value: String) {
    if field == DialogsField::MacQemuPath {
        if let Some(mac) = model.areas.dialogs.mac_settings.as_mut() {
            mac.qemu_path = value;
        }
        return;
    }
    let Some(report) = report_mut(model) else { return };
    match field {
        DialogsField::ReportDescription => report.description = value,
        DialogsField::ReportContact => report.contact = value,
        DialogsField::MacQemuPath => unreachable!(),
    }
}

/// What Enter in a field asks for, if anything.
pub(crate) fn submit(field: DialogsField) -> Option<UiAction> {
    match field {
        DialogsField::ReportDescription | DialogsField::ReportContact | DialogsField::MacQemuPath => None,
    }
}

/// The library's key a key press is, where the host takes them: Ctrl+N, Ctrl+comma, Ctrl+Q and
/// Ctrl+? (Ctrl+Shift+/, which arrives as "?").
pub(crate) fn key(model: &AppModel, key: &str, ctrl: bool, alt: bool) -> Option<UiAction> {
    if !model.areas.dialogs.keys || !ctrl || alt {
        return None;
    }
    let key = match key {
        "n" => Key::NewMachine,
        "," => Key::MachineSettings,
        "q" => Key::Quit,
        "?" => Key::Shortcuts,
        _ => return None,
    };
    Some(UiAction::Dialogs(DialogsAction::Key(key)))
}
