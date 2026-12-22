//! The Dialogs area: the GTK app's Preferences rows on the Settings page, the main menu, About, the
//! log, the keyboard shortcuts and their keys, and Send Report from its choices to a saved or sent file.

use super::{act, app_with, machines, run_jobs};
use crate::actions::dialogs::{DialogsMsg, Open, started};
use crate::app::{App, Message, Question};
use crate::view_model::dialogs::accel_label;
use guesthouse_app_core::log::write_log;
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::areas::dialogs::{DialogsAction, DialogsField, DialogsSheet, Key, ReportSheetVm};
use guesthouse_ui::{PathKind, TabId, TextFieldId, UiAction};

fn dialogs(action: DialogsAction) -> UiAction {
    UiAction::Dialogs(action)
}

fn report_of(model: &guesthouse_ui::AppModel) -> ReportSheetVm {
    match &model.areas.dialogs.open {
        Some(DialogsSheet::Report(report)) => report.clone(),
        other => panic!("no report open: {other:?}"),
    }
}

#[test]
fn the_settings_page_has_the_gtk_preferences_rows_and_they_are_remembered() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = act(&mut app, UiAction::OpenSettings);
    let prefs = model.areas.dialogs.preferences.clone().expect("the rows");
    assert!(!prefs.tray && prefs.notifications && prefs.shortcuts_to_guest, "the GTK app's defaults");
    // The note names the page that says which machines the tools may use.
    assert!(model.host.mcp_settings_note.contains("Sharing"));
    assert!(model.tabs().contains(&TabId::Sharing));
    act(&mut app, dialogs(DialogsAction::ToggleNotifications));
    let model = act(&mut app, dialogs(DialogsAction::ToggleShortcutsToGuest));
    let prefs = model.areas.dialogs.preferences.unwrap();
    assert!(!prefs.notifications && !prefs.shortcuts_to_guest);
    let saved = app.prefs();
    assert_eq!(saved.get("notifications"), Some(&false.into()));
    assert_eq!(saved.get("shortcuts_on_focus"), Some(&false.into()));
    // The next start reads them back.
    let mut again = app_with(&scratch, machines(&scratch));
    started(&mut again);
    let prefs = crate::view_model::build(&again).areas.dialogs.preferences.unwrap();
    assert!(!prefs.notifications && !prefs.shortcuts_to_guest);
}

#[test]
fn the_tray_switch_says_so_where_there_is_no_tray() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = act(&mut app, dialogs(DialogsAction::ToggleTray));
    assert!(!model.areas.dialogs.preferences.unwrap().tray);
    assert_eq!(model.toast.unwrap().message, "This desktop has no tray for the icon to go in.");
    assert_eq!(app.prefs().get("tray"), Some(&false.into()));
}

#[test]
fn the_menu_and_keys_are_the_gtk_app_s_and_about_and_shortcuts_open() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = crate::view_model::build(&app);
    assert!(model.areas.dialogs.menu && model.areas.dialogs.keys);
    let model = act(&mut app, dialogs(DialogsAction::OpenAbout));
    let Some(DialogsSheet::About(about)) = model.areas.dialogs.open else { panic!("About") };
    assert_eq!(about.version, guesthouse_app_core::updates::VERSION);
    act(&mut app, UiAction::CloseModal);
    let model = act(&mut app, dialogs(DialogsAction::Key(Key::Shortcuts)));
    let Some(DialogsSheet::Shortcuts(keys)) = model.areas.dialogs.open else { panic!("shortcuts") };
    let titles: Vec<&str> = keys.groups.iter().map(|(title, _)| title.as_str()).collect();
    assert_eq!(titles, ["Library", "Guest Screen"]);
    assert!(keys.groups[0].1.contains(&("Quit".to_owned(), "Ctrl+Q".to_owned())));
    assert!(keys.groups[1].1.contains(&("Fullscreen".to_owned(), "Ctrl+Alt+Enter".to_owned())));
    assert_eq!(accel_label("<Control><Alt>g"), "Ctrl+Alt+G");
    // Import and Run Setup Again are other areas' flows: the menu closes and theirs begins.
    act(&mut app, UiAction::CloseModal);
    app.more_menu_open = true;
    act(&mut app, dialogs(DialogsAction::Import));
    assert!(!app.more_menu_open);
    assert_eq!(app.question, None);
}

#[test]
fn the_keys_do_what_the_gtk_window_s_do_and_nothing_over_a_sheet() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = act(&mut app, dialogs(DialogsAction::Key(Key::MachineSettings)));
    assert_eq!(model.shown_tab(), TabId::Display);
    app.tab = TabId::Overview;
    act(&mut app, dialogs(DialogsAction::OpenAbout));
    act(&mut app, dialogs(DialogsAction::Key(Key::MachineSettings)));
    act(&mut app, dialogs(DialogsAction::Key(Key::NewMachine)));
    act(&mut app, dialogs(DialogsAction::Key(Key::Shortcuts)));
    assert_eq!(app.tab, TabId::Overview);
    assert!(app.areas.new_machine.dialog.is_none());
    assert!(matches!(app.areas.dialogs.open, Some(Open::About)));
    act(&mut app, UiAction::CloseModal);
    // Settings is a page: the keys work there, and Ctrl+comma leaves it for the machine's.
    act(&mut app, UiAction::OpenSettings);
    let model = act(&mut app, dialogs(DialogsAction::Key(Key::MachineSettings)));
    assert!(!model.settings.open);
    assert_eq!(model.shown_tab(), TabId::Display);
    app.tab = TabId::Overview;
    let by_key = act(&mut app, dialogs(DialogsAction::Key(Key::NewMachine)));
    let mut clicked = app_with(&scratch, machines(&scratch));
    let by_click = act(&mut clicked, UiAction::OpenNewMachine);
    assert_eq!(format!("{by_key:?}"), format!("{by_click:?}"), "Ctrl+N does what New Machine does");
    // Over New Machine's own sheet, Ctrl+N asks for nothing more.
    let jobs = app.jobs.whats();
    let again = act(&mut app, dialogs(DialogsAction::Key(Key::NewMachine)));
    assert_eq!((app.jobs.whats(), format!("{again:?}")), (jobs, format!("{by_key:?}")));
    // Ctrl+Q quits over anything: the window closes, and then the app ends.
    let model = act(&mut app, dialogs(DialogsAction::Key(Key::Quit)));
    assert!(model.should_close);
}

/// The ··· menu can be opened over a sheet, as the title bar is above it.
#[test]
fn the_menu_opens_nothing_over_a_sheet_but_the_report_the_log_asks_for() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let menu = [
        UiAction::OpenReport,
        UiAction::OpenSettings,
        dialogs(DialogsAction::OpenLog),
        dialogs(DialogsAction::OpenShortcuts),
        dialogs(DialogsAction::OpenAbout),
    ];
    let pressed = |app: &mut App, entry: &UiAction| {
        act(app, UiAction::ToggleMoreMenu);
        let jobs = app.jobs.whats();
        let model = act(app, entry.clone());
        assert!(!app.more_menu_open && !model.settings.open, "{entry:?}");
        assert_eq!(app.jobs.whats(), jobs, "{entry:?}");
        model.areas.dialogs.open
    };
    act(&mut app, UiAction::OpenNewMachine);
    for entry in &menu {
        assert_eq!(pressed(&mut app, entry), None, "{entry:?}");
        assert!(app.areas.new_machine.is_open(), "{entry:?}");
    }
    act(&mut app, UiAction::CloseModal);
    app.question = Some(Question::ForceOff("w11".into()));
    for entry in menu.iter().chain([&UiAction::OpenNewMachine]) {
        assert_eq!(pressed(&mut app, entry), None, "{entry:?}");
        assert!(!app.areas.new_machine.is_open(), "{entry:?}");
    }
    act(&mut app, UiAction::CancelDialog);

    // The log's own button asks for the report, which takes its place and keeps what is typed.
    act(&mut app, dialogs(DialogsAction::OpenLog));
    for entry in &menu[1..] {
        assert!(matches!(pressed(&mut app, entry), Some(DialogsSheet::Log(_))), "{entry:?}");
    }
    act(&mut app, UiAction::OpenReport);
    let field = TextFieldId::Dialogs(DialogsField::ReportDescription);
    act(&mut app, UiAction::TextChanged { field, value: "It froze".into() });
    for entry in &menu {
        assert!(pressed(&mut app, entry).is_some(), "{entry:?}");
        assert_eq!(report_of(&crate::view_model::build(&app)).description, "It froze", "{entry:?}");
    }
}

#[test]
fn the_log_shows_its_end_once_read() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    write_log(&app.context, "app: the card answered late").unwrap();
    let model = act(&mut app, dialogs(DialogsAction::OpenLog));
    let Some(DialogsSheet::Log(log)) = model.areas.dialogs.open else { panic!("the log") };
    assert_eq!(log.text, None);
    assert!(log.path.ends_with("guesthouse.log"));
    assert_eq!(app.jobs.whats(), ["read the log"]);
    run_jobs(&mut app);
    let Some(DialogsSheet::Log(log)) = crate::view_model::build(&app).areas.dialogs.open else { panic!() };
    assert!(log.text.unwrap().contains("the card answered late"));
    let model = act(&mut app, UiAction::CloseModal);
    assert_eq!(model.areas.dialogs.open, None);
}

#[test]
fn a_report_is_gathered_for_the_choices_and_saved() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = act(&mut app, UiAction::OpenReport);
    let report = report_of(&model);
    assert_eq!(report.machines, ["Windows 11", "Ubuntu", "None, it's about the app"]);
    assert_eq!(report.machine, 2, "no machine has run");
    assert_eq!(report.kinds.last().map(String::as_str), Some("Something else"));
    assert_eq!(report.kind, report.kinds.len() - 1);
    assert!(report.guest_serial && report.guest_logs && !report.ready);
    assert_eq!(app.jobs.whats(), ["latest machine"]);
    run_jobs(&mut app);
    assert_eq!(app.jobs.whats(), ["gather report"]);
    act(&mut app, dialogs(DialogsAction::ReportMachine(0)));
    act(&mut app, dialogs(DialogsAction::ToggleGuestSerial));
    // Each change gathers again; only the last look's answer counts.
    assert_eq!(app.jobs.whats(), ["gather report", "gather report", "gather report"]);
    run_jobs(&mut app);
    let model = act(
        &mut app,
        UiAction::TextChanged {
            field: TextFieldId::Dialogs(DialogsField::ReportDescription),
            value: "The picture froze".into(),
        },
    );
    let report = report_of(&model);
    assert!(report.ready && !report.guest_serial && report.machine == 0);
    // A machine that never ran makes a thin report, and the warning says so before it goes.
    assert!(report.thin.is_some(), "a thin report's warning");
    assert_eq!(report.send, Some(Default::default()), "Send is offered, nothing sent yet");
    assert!(report.contents.contains("description.txt, summary.json, manifest.txt"));
    assert_eq!(report.description, "The picture froze");
    act(&mut app, dialogs(DialogsAction::SaveReport));
    assert_eq!(app.jobs.whats(), ["write report"]);
    run_jobs(&mut app);
    let request = crate::view_model::build(&app).path_request.expect("the chooser");
    let PathKind::Save { name: Some(name), .. } = &request.kind else { panic!("a save chooser") };
    assert!(name.starts_with("guesthouse-report-"));
    let place = scratch.path("saved-report");
    act(&mut app, UiAction::PathsChosen { id: request.id, paths: vec![place.clone()] });
    assert_eq!(app.jobs.whats(), ["copy report"]);
    run_jobs(&mut app);
    let report = report_of(&crate::view_model::build(&app));
    assert_eq!(report.saved, Some(place.display().to_string()));
    assert!(place.is_file());
    // The issue is only offered; its link opens in the browser, which a test doesn't run.
    act(&mut app, dialogs(DialogsAction::OpenReportIssue));
    assert_eq!(app.jobs.whats(), ["issue link"]);
    assert!(matches!(app.areas.dialogs.open, Some(Open::Report(_))));
}

#[test]
fn a_cancelled_chooser_leaves_the_report_to_save_again() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenReport);
    run_jobs(&mut app);
    run_jobs(&mut app);
    act(&mut app, dialogs(DialogsAction::SaveReport));
    assert!(!report_of(&crate::view_model::build(&app)).ready, "not while it is written");
    run_jobs(&mut app);
    let id = crate::view_model::build(&app).path_request.unwrap().id;
    let model = act(&mut app, UiAction::PathsChosen { id, paths: Vec::new() });
    let report = report_of(&model);
    assert!(report.ready && report.saved.is_none());
}

/// The report, written as the send job writes it, for a server's answer the test gives by hand: a
/// test never sends.
fn written(app: &crate::app::App) -> Box<guesthouse_app_core::report::Bundle> {
    let Some(Open::Report(report)) = &app.areas.dialogs.open else { panic!("no report open") };
    let collection = report.collected.clone().expect("gathered");
    let words = guesthouse_app_core::report::Words::default();
    Box::new(guesthouse_app_core::report::write_in_reports_folder(&app.context, &collection, &words).unwrap())
}

#[test]
fn a_sent_report_shows_its_id_and_the_issue_names_it() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenReport);
    run_jobs(&mut app);
    run_jobs(&mut app);
    act(&mut app, dialogs(DialogsAction::SendReport));
    assert_eq!(app.jobs.whats(), ["send report"]);
    let report = report_of(&crate::view_model::build(&app));
    assert!(report.send.as_ref().is_some_and(|send| send.sending) && !report.ready, "Sending…");
    // While it goes, the choices stay as they are.
    act(&mut app, dialogs(DialogsAction::ToggleGuestLogs));
    assert!(report_of(&crate::view_model::build(&app)).guest_logs);
    let bundle = written(&app);
    app.update(Message::Dialogs(DialogsMsg::Sent(Ok((bundle, "e78b6683a1".to_owned())))));
    let report = report_of(&crate::view_model::build(&app));
    let send = report.send.expect("sending is shown");
    assert_eq!(send.id.as_deref(), Some("e78b6683a1"));
    assert!(!send.sending && send.problem.is_none());
    // Sent, the choices are kept as they went, and the issue is the one thing left.
    act(&mut app, dialogs(DialogsAction::SendReport));
    act(&mut app, dialogs(DialogsAction::SaveReport));
    assert_eq!(app.jobs.whats(), ["send report"], "nothing new");
    act(&mut app, dialogs(DialogsAction::OpenReportIssue));
    assert_eq!(app.jobs.whats(), ["send report", "issue link"]);
}

#[test]
fn a_report_that_wasnt_sent_says_why_and_can_be_sent_again_or_saved() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenReport);
    run_jobs(&mut app);
    run_jobs(&mut app);
    act(&mut app, dialogs(DialogsAction::SendReport));
    let why = "It wasn't sent. The server didn't answer.".to_owned();
    app.update(Message::Dialogs(DialogsMsg::Sent(Err(why.clone()))));
    let report = report_of(&crate::view_model::build(&app));
    let send = report.send.expect("sending is shown");
    assert_eq!(send.problem, Some(why));
    assert!(!send.sending && send.id.is_none() && report.ready);
    act(&mut app, dialogs(DialogsAction::SaveReport));
    assert_eq!(app.jobs.whats(), ["send report", "write report"]);
    assert!(report_of(&crate::view_model::build(&app)).send.unwrap().problem.is_none(), "the try is past");
}
