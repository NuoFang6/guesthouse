//! What the Dialogs area shows (the report, the log, About, Preferences, keyboard shortcuts, the main menu's entries), from what the app knows. Its actions are
//! `actions/dialogs.rs`; the window's side is `shared/ui/src/areas/dialogs.rs`.

use crate::actions::dialogs::{Open, Report};
use crate::app::App;
use guesthouse_app_core::report::ProblemKind;
use guesthouse_app_core::screen::keys::SHORTCUTS as SCREEN_SHORTCUTS;
use guesthouse_app_core::updates::VERSION;
use guesthouse_ui::areas::dialogs::{
    AboutVm, DialogsArea, DialogsSheet, LogVm, PreferencesVm, ReportSendVm, ReportSheetVm, ShortcutsVm,
};

/// The app's icon, as the desktop shows it, for About.
const APP_ICON: &[u8] =
    include_bytes!("../../data/icons/hicolor/scalable/apps/io.github.xnixy.Guesthouse.svg");

/// The report's choice of no machine, as the GTK app words it.
const NO_MACHINE: &str = "None, it's about the app";
/// The library's keys, as the GTK app lists them (`window/actions.rs`), with the palette's.
const LIBRARY_KEYS: [(&str, &str); 5] = [
    ("New Machine", "Ctrl+N"),
    ("Settings of the Selected Machine", "Ctrl+,"),
    ("Command Palette", "Ctrl+K"),
    ("Keyboard Shortcuts", "Ctrl+?"),
    ("Quit", "Ctrl+Q"),
];

pub fn fill(app: &App, area: &mut DialogsArea) {
    let state = &app.areas.dialogs;
    area.preferences = Some(PreferencesVm {
        tray: app.tray.is_some(),
        notifications: state.notifications,
        shortcuts_to_guest: state.shortcuts_to_guest,
    });
    area.menu = true;
    area.keys = true;
    area.open = state.open.as_ref().map(|open| match open {
        Open::About => DialogsSheet::About(AboutVm { version: VERSION.to_owned(), icon_svg: Some(APP_ICON) }),
        Open::Log(text, read) => DialogsSheet::Log(LogVm {
            path: app.context.paths.log_file().display().to_string(),
            text: text.clone(),
            read: *read,
        }),
        Open::PluginDetails(details) => DialogsSheet::PluginDetails(details.clone()),
        Open::Shortcuts => DialogsSheet::Shortcuts(shortcuts()),
        Open::Report(report) => DialogsSheet::Report(report_vm(report)),
    });
}

fn shortcuts() -> ShortcutsVm {
    let library =
        LIBRARY_KEYS.iter().map(|(title, keys)| ((*title).to_owned(), (*keys).to_owned())).collect();
    let screen = SCREEN_SHORTCUTS
        .iter()
        .map(|shortcut| (shortcut.title.to_owned(), accel_label(shortcut.accelerator)))
        .collect();
    ShortcutsVm { groups: vec![("Library".to_owned(), library), ("Guest Screen".to_owned(), screen)] }
}

/// A GTK accelerator ("<Control><Alt>Return") as a label ("Ctrl+Alt+Enter").
pub fn accel_label(accel: &str) -> String {
    let mut parts = Vec::new();
    let mut rest = accel;
    while let Some(after) = rest.strip_prefix('<') {
        let Some((modifier, tail)) = after.split_once('>') else { break };
        parts.push(match modifier {
            "Control" | "Primary" => "Ctrl".to_owned(),
            other => other.to_owned(),
        });
        rest = tail;
    }
    parts.push(match rest {
        "Return" => "Enter".to_owned(),
        key if key.chars().count() == 1 => key.to_uppercase(),
        key => key.to_owned(),
    });
    parts.join("+")
}

fn report_vm(report: &Report) -> ReportSheetVm {
    let mut machines: Vec<String> = report.machines.iter().map(|machine| machine.name.clone()).collect();
    machines.push(NO_MACHINE.to_owned());
    ReportSheetVm {
        machines,
        machine: report.machine,
        kinds: ProblemKind::ALL.iter().map(|kind| kind.label().to_owned()).collect(),
        kind: report.kind,
        guest_serial: report.guest_serial,
        guest_logs: report.guest_logs,
        thin: report.thin(),
        description: report.description.clone(),
        contact: report.contact.clone(),
        contents: report.contents(),
        ready: report.collected.is_some() && !report.writing && !report.sending,
        saved: report.saved.as_ref().map(|path| path.display().to_string()),
        send: Some(ReportSendVm {
            sending: report.sending,
            id: report.sent.clone(),
            problem: report.send_problem.clone(),
        }),
    }
}
