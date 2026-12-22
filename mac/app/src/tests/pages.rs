// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Which page the window is on: a machine's, All Machines in place of it, and Settings over both.

use std::sync::Arc;

use guesthouse_core::protocol::Response;
use guesthouse_ui::{TabId, UiAction};

use super::window::{enter, send, two_machines};
use crate::agent::{AgentEvent, AgentPacket};
use crate::app::App;
use crate::app::message::AppMsg;

/// All Machines and Settings, as the window is told of them.
fn pages(app: &App) -> (bool, bool) {
    let model = app.build_model();
    (model.all_machines, model.settings.open)
}

#[test]
fn all_machines_shows_when_asked_for_and_settings_closes_either_way() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    assert_eq!(pages(&app), (false, false));
    for on in [true, false, true] {
        send(&mut app, UiAction::OpenSettings);
        send(&mut app, UiAction::ShowAllMachines(on));
        assert_eq!(pages(&app), (on, false));
    }
}

#[test]
fn settings_opened_over_all_machines_goes_back_to_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::ShowAllMachines(true));
    for open in [UiAction::OpenSettings, UiAction::PaletteRunKey("cmd:settings".into())] {
        send(&mut app, open);
        assert_eq!(pages(&app), (true, true));
        send(&mut app, UiAction::CloseModal);
        assert_eq!(pages(&app), (true, false));
    }
    // Escape with nothing over the page leaves it too.
    send(&mut app, UiAction::CloseModal);
    assert_eq!(pages(&app), (true, false));
}

#[test]
fn choosing_a_machine_or_a_tab_leaves_all_machines_and_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    // The first is the machine that is selected already.
    for (choice, id, tab) in [
        (UiAction::SelectMachine("win".into()), "win", TabId::Overview),
        (UiAction::SelectMachine("work".into()), "work", TabId::Overview),
        (UiAction::SelectTab(TabId::Storage), "work", TabId::Storage),
        (UiAction::PaletteRunKey("machine:win".into()), "win", TabId::Storage),
        (UiAction::PaletteRunKey("tab:Network".into()), "win", TabId::Network),
        (UiAction::AskDeleteMachine("win".into()), "win", TabId::Advanced),
    ] {
        send(&mut app, UiAction::ShowAllMachines(true));
        send(&mut app, UiAction::OpenSettings);
        assert_eq!(pages(&app), (true, true));
        send(&mut app, choice.clone());
        assert_eq!(pages(&app), (false, false), "{choice:?}");
        let model = app.build_model();
        assert_eq!((model.selected_machine.as_deref(), model.active_tab), (Some(id), tab));
    }
}

#[test]
fn the_palette_opens_all_machines_over_settings_and_leaves_the_machine_selected() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::SelectMachine("work".into()));
    send(&mut app, UiAction::OpenSettings);
    enter(&mut app, "All Machines");
    assert_eq!(pages(&app), (true, false));
    assert!(!app.palette_open);
    assert_eq!(app.build_model().selected_machine.as_deref(), Some("work"));

    send(&mut app, UiAction::ShowAllMachines(false));
    send(&mut app, UiAction::OpenSettings);
    send(&mut app, UiAction::OpenPalette);
    send(&mut app, UiAction::PaletteRunKey("cmd:all-machines".into()));
    assert_eq!(pages(&app), (true, false));
    assert!(!app.palette_open);
}

#[test]
fn a_command_about_no_page_leaves_all_machines_under_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::ShowAllMachines(true));
    for command in ["Hide Machine Bar", "App Log", "About Guesthouse", "New Machine…"] {
        enter(&mut app, command);
        assert_eq!(pages(&app), (true, false), "{command}");
        send(&mut app, UiAction::CloseModal);
    }
}

#[test]
fn a_machine_just_made_is_shown_instead_of_all_machines_and_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    // The second time it is the selected one already.
    for _ in 0..2 {
        send(&mut app, UiAction::ShowAllMachines(true));
        send(&mut app, UiAction::OpenSettings);
        let reply = Response { machine: Some("work".into()), ..Response::ok(1) };
        let packet = AgentPacket::Reply(Arc::new(reply));
        app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(packet))));
        assert_eq!(app.build_model().selected_machine.as_deref(), Some("work"));
        assert_eq!(pages(&app), (false, false));
    }
}

#[test]
fn all_machines_stays_when_the_selected_machine_goes_away_until_there_is_none() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::SelectMachine("work".into()));
    send(&mut app, UiAction::ShowAllMachines(true));
    std::fs::remove_dir_all(app.machines_dir().join("work")).unwrap();
    app.reload_machines();
    let model = app.build_model();
    assert_eq!(model.selected_machine.as_deref(), Some("win"));
    assert!(model.shows_all_machines());

    std::fs::remove_dir_all(app.machines_dir().join("win")).unwrap();
    app.reload_machines();
    assert!(!app.build_model().shows_all_machines(), "the window shows its welcome");
}
