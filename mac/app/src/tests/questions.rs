// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What lies over a page or is asked on it: a question comes where it can be seen and goes when the
//! machine starts, one thing closes at a time, nothing opens under a sheet, and Send Report starts
//! anew once one was saved.

use guesthouse_core::install::plan::{Guest, Plan, Step};
use guesthouse_core::install::state::{InstallInfo, Source};
use guesthouse_core::protocol::MachineState;
use guesthouse_core::{agent::PID_FILE, process, store};
use guesthouse_ui::areas::devices::DevicesAction;
use guesthouse_ui::areas::dialogs::{DialogsAction, DialogsSheet, Key};
use guesthouse_ui::areas::storage::{StorageAction, StorageAsk};
use guesthouse_ui::{DialogKind, TabId, UiAction};

use super::window::{send, two_machines};
use crate::agent::{AgentEvent, AgentPacket};
use crate::app::App;
use crate::app::message::AppMsg;
use crate::view_model::dialogs::OpenSheet;

/// An installation of the first machine that has failed, so that its page stands in for the tabs.
fn failed_install(app: &mut App) {
    let mut info = InstallInfo::new("win", &Plan::for_guest(Guest::Windows), Source::Download);
    info.fail(Step::Fetch, None, "The download stopped.");
    app.machines[0].install = Some(info.clone());
    app.install_states.insert("win".into(), info);
}

/// The agent says the first machine is in `state`.
fn agent_says(app: &mut App, state: &str) {
    let line = MachineState { machine: "win".into(), state: state.into(), ..Default::default() };
    app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(AgentPacket::State(line)))));
}

fn said(app: &App) -> String {
    app.build_model().toast.map(|toast| toast.message).unwrap_or_default()
}

fn asked(app: &App) -> Option<&str> {
    app.areas.devices.confirm_remove.as_deref()
}

#[test]
fn a_question_at_the_end_of_a_page_brings_the_page_to_its_end() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let end = |app: &App| app.build_model().page_to_end;
    let first = end(&app);
    send(&mut app, UiAction::AskDeleteMachine("win".into()));
    assert_eq!((app.build_model().active_tab, asked(&app)), (TabId::Advanced, Some("win")));
    assert!(end(&app) != first && app.build_model().dialog.is_none());

    let before = end(&app);
    send(&mut app, UiAction::SelectTab(TabId::Storage));
    assert_eq!(end(&app), before, "a page is turned to its top");
    send(&mut app, UiAction::Storage(StorageAction::Duplicate));
    assert!(end(&app) != before);
}

#[test]
fn a_machine_whose_install_failed_is_deleted_from_its_page() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    failed_install(&mut app);
    let here = |app: &App| {
        let model = app.build_model();
        let page = model.machines[0].install_view.is_some();
        (page, model.active_tab, model.page_to_end)
    };
    let before = here(&app);
    for no in [UiAction::CancelDialog, UiAction::CloseModal] {
        send(&mut app, UiAction::AskDeleteMachine("win".into()));
        let dialog = app.build_model().dialog.expect("the question is over the page");
        assert!(dialog.destructive && dialog.title.contains("Windows 11"));
        assert_eq!(dialog.kind, DialogKind::DeleteMachine("win".into()));
        send(&mut app, no);
        assert!(app.build_model().dialog.is_none() && asked(&app).is_none());
        assert_eq!(here(&app), before);
    }
    send(&mut app, UiAction::AskDeleteMachine("win".into()));
    send(&mut app, UiAction::ConfirmDialog);
    let model = app.build_model();
    assert!(model.dialog.is_none());
    assert_eq!(model.toast.unwrap().message, "Moved 'Windows 11' to Trash");
}

#[test]
fn a_question_about_a_machine_that_is_off_goes_as_it_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    for over_an_install in [false, true] {
        if over_an_install {
            failed_install(&mut app);
        }
        agent_says(&mut app, "off");
        send(&mut app, UiAction::AskDeleteMachine("win".into()));
        assert_eq!((app.dialog.is_some(), asked(&app)), (over_an_install, Some("win")));
        agent_says(&mut app, "off");
        assert_eq!(asked(&app), Some("win"), "still off, still asked");
        agent_says(&mut app, "starting");
        assert!(app.dialog.is_none() && asked(&app).is_none());
        // A press on its way as the question went answers nothing.
        send(&mut app, UiAction::ConfirmDialog);
        send(&mut app, UiAction::Devices(DevicesAction::Answer(true)));
        assert_eq!((said(&app), app.machines.len()), (String::new(), 2));
    }

    let mut app = two_machines(tmp.path());
    let storage = |app: &App| app.areas.storage.asking.as_ref().map(|(_, ask)| ask.clone());
    send(&mut app, UiAction::Storage(StorageAction::Duplicate));
    agent_says(&mut app, "running");
    assert_eq!(storage(&app), None);
    // A snapshot can be taken of one that runs.
    send(&mut app, UiAction::Storage(StorageAction::TakeSnapshot));
    agent_says(&mut app, "running");
    assert!(matches!(storage(&app), Some(StorageAsk::TakeSnapshot { .. })));
}

/// The agent can be away, or not have told of a start yet: the machine's process is asked for too.
#[test]
fn a_machine_whose_process_runs_keeps_its_folder_and_its_disk_s_size() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let run = store::run_folder(&app.machines_dir(), "win");
    std::fs::create_dir_all(&run).unwrap();
    let this = process::identify(std::process::id() as i32).unwrap();
    process::write_file(&run.join(PID_FILE), &this).unwrap();

    send(&mut app, UiAction::AskDeleteMachine("win".into()));
    send(&mut app, UiAction::Devices(DevicesAction::Answer(true)));
    assert_eq!(said(&app), "Shut down the machine before moving it to the Trash.");
    failed_install(&mut app);
    app.toast = None;
    send(&mut app, UiAction::AskDeleteMachine("win".into()));
    send(&mut app, UiAction::ConfirmDialog);
    assert_eq!(said(&app), "Shut down the machine before moving it to the Trash.");
    send(&mut app, UiAction::Storage(StorageAction::AskGrowDisk));
    send(&mut app, UiAction::Storage(StorageAction::Confirm));
    assert_eq!(said(&app), "Shut down the machine first to grow the disk.");
    assert!(crate::actions::work::of(&app, "win").is_none(), "nothing grows it");

    std::fs::remove_file(run.join(PID_FILE)).unwrap();
    send(&mut app, UiAction::AskDeleteMachine("win".into()));
    send(&mut app, UiAction::ConfirmDialog);
    assert_eq!(said(&app), "Moved 'Windows 11' to Trash");
}

/// The agent calls a machine off while the files of its installation come down.
#[test]
fn a_machine_that_is_being_installed_is_not_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let info = InstallInfo::new("win", &Plan::for_guest(Guest::Windows), Source::Download);
    app.install_states.insert("win".into(), info);
    agent_says(&mut app, "off");
    assert!(!app.build_model().machines[0].can_delete);
    send(&mut app, UiAction::AskDeleteMachine("win".into()));
    assert!(app.dialog.is_none() && asked(&app).is_none());
    failed_install(&mut app);
    assert!(app.build_model().machines[0].can_delete);
}

#[test]
fn one_thing_closes_at_a_time_from_the_top() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::OpenSettings);
    send(&mut app, UiAction::OpenNewMachine);
    app.areas.new_machine.name = "Half done".into();
    failed_install(&mut app);
    send(&mut app, UiAction::OpenPalette);
    send(&mut app, UiAction::Devices(DevicesAction::Remove));
    app.areas.dialogs.open = Some(OpenSheet::About);
    let open = |app: &App| {
        let model = app.build_model();
        let areas = &model.areas;
        [
            model.dialog.is_some(),
            model.palette.open,
            areas.new_machine.dialog.is_some(),
            areas.dialogs.open.is_some(),
            model.settings.open,
        ]
    };
    for left in (0..=5).rev() {
        let expected: Vec<bool> = (0..5).map(|n| n >= 5 - left).collect();
        assert_eq!(open(&app).to_vec(), expected);
        if left == 4 {
            assert_eq!(app.areas.new_machine.name, "Half done");
        }
        send(&mut app, UiAction::CloseModal);
    }
}

#[test]
fn nothing_opens_unseen_under_a_sheet() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let key = |key| UiAction::Dialogs(DialogsAction::Key(key));
    let run = |key: &str| UiAction::PaletteRunKey(key.into());
    let from_menu = [
        UiAction::Dialogs(DialogsAction::OpenAbout),
        UiAction::Dialogs(DialogsAction::OpenShortcuts),
        UiAction::Dialogs(DialogsAction::OpenLog),
        UiAction::OpenReport,
        UiAction::OpenSettings,
    ];
    let asks = [
        key(Key::MachineSettings),
        key(Key::Shortcuts),
        UiAction::OpenNewMachine,
        run("cmd:new"),
        run("cmd:settings"),
        run("cmd:about"),
        run("cmd:log"),
        run("cmd:report"),
    ];
    send(&mut app, UiAction::OpenNewMachine);
    app.areas.new_machine.name = "Half done".into();
    for ask in from_menu.iter().chain(&asks) {
        send(&mut app, UiAction::ToggleMoreMenu);
        send(&mut app, ask.clone());
        assert!(!app.settings_open && app.areas.dialogs.open.is_none(), "{ask:?}");
        assert_eq!(app.areas.new_machine.name, "Half done", "{ask:?}");
    }
    send(&mut app, UiAction::CloseModal);

    // The report keeps its place too, and the log gives its own to the report its button asks for.
    send(&mut app, UiAction::Dialogs(DialogsAction::OpenLog));
    for ask in from_menu.iter().filter(|ask| **ask != UiAction::OpenReport) {
        send(&mut app, ask.clone());
        assert_eq!((app.areas.dialogs.open, app.settings_open), (Some(OpenSheet::Log), false), "{ask:?}");
    }
    send(&mut app, UiAction::OpenReport);
    for ask in &from_menu {
        send(&mut app, ask.clone());
        assert_eq!((app.areas.dialogs.open, app.settings_open), (Some(OpenSheet::Report), false), "{ask:?}");
    }
    // What would do nothing is grey in the palette.
    let grey = |app: &mut App| {
        send(app, UiAction::OpenPalette);
        let entries = app.build_model().palette.entries;
        send(app, UiAction::CloseModal);
        entries.into_iter().filter(|entry| !entry.enabled).map(|entry| entry.key).collect::<Vec<_>>()
    };
    let rest = ["cmd:settings", "cmd:report", "cmd:shortcuts", "cmd:log", "cmd:about"];
    assert_eq!(grey(&mut app), rest);
    send(&mut app, UiAction::CloseModal);
    assert!(grey(&mut app).is_empty());

    send(&mut app, UiAction::OpenPalette);
    send(&mut app, UiAction::OpenSettings);
    assert!(app.settings_open && !app.palette_open, "the palette makes way");
}

#[test]
fn nothing_opens_under_a_question() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    failed_install(&mut app);
    send(&mut app, UiAction::AskDeleteMachine("win".into()));
    for ask in [
        UiAction::OpenPalette,
        UiAction::OpenNewMachine,
        UiAction::OpenReport,
        UiAction::Dialogs(DialogsAction::OpenAbout),
        UiAction::Dialogs(DialogsAction::Key(Key::NewMachine)),
    ] {
        send(&mut app, ask.clone());
        // Enter would run the first command of a palette that is not seen.
        send(&mut app, UiAction::PaletteRunSelected);
        assert!(app.dialog.is_some() && !app.palette_open, "{ask:?}");
        assert!(!app.areas.new_machine.open && app.areas.dialogs.open.is_none(), "{ask:?}");
    }
}

#[test]
fn a_new_report_starts_anew_after_a_saved_one_and_is_about_the_machine_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let report = |app: &App| match app.build_model().areas.dialogs.open {
        Some(DialogsSheet::Report(report)) => report,
        _ => panic!("the sheet is open"),
    };
    send(&mut app, UiAction::SelectMachine("work".into()));
    send(&mut app, UiAction::OpenReport);
    assert_eq!(report(&app).machines[report(&app).machine], "Work");

    // What was typed stays, with the machine it is about.
    app.areas.dialogs.report_description = "It stops at the logo".into();
    send(&mut app, UiAction::CloseModal);
    send(&mut app, UiAction::SelectMachine("win".into()));
    send(&mut app, UiAction::OpenReport);
    let again = report(&app);
    assert_eq!((again.description.as_str(), again.machine), ("It stops at the logo", 1));

    app.areas.dialogs.report_saved = Some("/tmp/report.zip".into());
    app.areas.dialogs.report_issue = Some("https://example.com".into());
    send(&mut app, UiAction::OpenReport);
    assert!(report(&app).saved.is_some(), "an open sheet stays as it is");
    send(&mut app, UiAction::CloseModal);
    send(&mut app, UiAction::PaletteRunKey("cmd:report".into()));
    let new = report(&app);
    assert_eq!((new.saved, new.description.as_str(), new.machine), (None, "", 0));
    assert!(app.areas.dialogs.report_issue.is_none());
}

#[test]
fn what_was_copied_is_never_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::CopyText("s3cret".into()));
    assert_eq!(app.build_model().toast.unwrap().message, "Copied.");
}
