//! All Machines, a page in place of a machine's, with Settings over either: what turns to it, what
//! leaves it for a machine, and what leaves it showing.

use super::{act, app_with, machines};
use crate::actions::new_machine::NewMachineMsg;
use crate::app::{App, Message, Question};
use crate::instance::Asked;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::screen::app_request::AppRequest;
use guesthouse_app_core::tasks::{State, Status};
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::areas::dialogs::{DialogsAction, Key};
use guesthouse_ui::{AppModel, TabId, UiAction};

/// What shows: All Machines under or in place of what is over it, and Settings.
fn shows(model: &AppModel) -> (bool, bool) {
    (model.shows_all_machines(), model.settings.open)
}

/// The app on All Machines with Settings over it, Windows 11 the chosen machine.
fn settings_over_all(scratch: &Scratch) -> App {
    let mut app = app_with(scratch, machines(scratch));
    assert_eq!(shows(&act(&mut app, UiAction::ShowAllMachines(true))), (true, false));
    assert_eq!(shows(&act(&mut app, UiAction::OpenSettings)), (true, true));
    app
}

#[test]
fn it_is_turned_to_and_back_and_leaves_settings_either_way() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::SelectMachine("ubuntu".into()));
    act(&mut app, UiAction::SelectTab(TabId::Storage));
    for on in [true, false] {
        act(&mut app, UiAction::OpenSettings);
        app.more_menu_open = true;
        let model = act(&mut app, UiAction::ShowAllMachines(on));
        assert_eq!(shows(&model), (on, false));
        assert!(!model.more_menu_open);
        // The machine and its page are the ones that were there.
        assert_eq!(model.selected_machine.as_deref(), Some("ubuntu"));
        assert_eq!(model.shown_tab(), TabId::Storage);
    }
}

#[test]
fn settings_closed_goes_back_to_it() {
    let scratch = Scratch::new();
    let mut app = settings_over_all(&scratch);
    assert_eq!(shows(&act(&mut app, UiAction::CloseModal)), (true, false));
    // Closing a sheet leaves it, and so does Escape with nothing open.
    act(&mut app, UiAction::OpenPalette);
    assert_eq!(shows(&act(&mut app, UiAction::CloseModal)), (true, false));
    assert_eq!(shows(&act(&mut app, UiAction::CloseModal)), (true, false));
}

/// Each of these shows a machine, the chosen one too, whose page would else stay behind All Machines.
#[test]
fn whatever_shows_a_machine_leaves_it_and_settings() {
    let ask = |id: &str| Message::Asked(Asked { request: AppRequest::Settings(id.into()), token: None });
    let made = |id: &str| {
        let machine = Machine::new(id, "Made", "made.qcow2", "made.vars");
        Message::NewMachine(NewMachineMsg::Made(Ok((Box::new(machine), None))))
    };
    let shown: [(&str, Message, &str); 9] = [
        ("the chosen machine", Message::Ui(UiAction::SelectMachine("w11".into())), "w11"),
        ("another machine", Message::Ui(UiAction::SelectMachine("ubuntu".into())), "ubuntu"),
        ("a tab", Message::Ui(UiAction::SelectTab(TabId::Overview)), "w11"),
        ("its settings' key", key(Key::MachineSettings), "w11"),
        ("Delete", Message::Ui(UiAction::AskDeleteMachine("w11".into())), "w11"),
        ("a screen's settings, of the chosen machine", ask("w11"), "w11"),
        ("a screen's settings, of another", ask("ubuntu"), "ubuntu"),
        ("a machine just made", made("lab"), "lab"),
        ("a machine just made that a look found first", made("w11"), "w11"),
    ];
    for (what, message, id) in shown {
        let scratch = Scratch::new();
        let mut app = settings_over_all(&scratch);
        app.update(message);
        let model = crate::view_model::build(&app);
        assert_eq!(shows(&model), (false, false), "{what}");
        assert_eq!(model.selected_machine.as_deref(), Some(id), "{what}");
    }
}

fn key(key: Key) -> Message {
    Message::Ui(UiAction::Dialogs(DialogsAction::Key(key)))
}

#[test]
fn a_screen_asking_for_a_machine_that_is_gone_turns_no_page() {
    let scratch = Scratch::new();
    let mut app = settings_over_all(&scratch);
    app.update(Message::Asked(Asked { request: AppRequest::Settings("gone".into()), token: None }));
    assert_eq!(shows(&crate::view_model::build(&app)), (true, true));
}

#[test]
fn it_stays_when_the_chosen_machine_goes_and_shows_nothing_with_none_left() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::ShowAllMachines(true));
    app.removed("w11");
    let model = crate::view_model::build(&app);
    assert_eq!(shows(&model), (true, false));
    assert_eq!(model.selected_machine.as_deref(), Some("ubuntu"));
    app.removed("ubuntu");
    let model = crate::view_model::build(&app);
    assert_eq!(shows(&model), (false, false), "the welcome page, as with no machine there is no list");
}

/// Each card has its own machine's button, whichever is the chosen one.
#[test]
fn a_card_s_button_acts_on_its_own_machine() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::ShowAllMachines(true));
    app.entry_mut("ubuntu").unwrap().status = Status { state: State::Running, ..Status::default() };
    act(&mut app, UiAction::OpenScreen("ubuntu".into()));
    act(&mut app, UiAction::StopMachine("ubuntu".into()));
    app.entry_mut("ubuntu").unwrap().status = Status::default();
    let model = act(&mut app, UiAction::StartMachine("ubuntu".into()));
    // Whether a start asks first depends on this PC's card and driver.
    if let Some(Question::StartAnyway { id, .. }) = &app.question {
        assert_eq!(id, "ubuntu");
        act(&mut app, UiAction::ConfirmDialog);
    }
    let asked = app.jobs.whats();
    for what in ["screen ubuntu", "stop ubuntu", "start ubuntu"] {
        assert!(asked.contains(&what.to_owned()), "{what} in {asked:?}");
    }
    assert!(!asked.iter().any(|what| what.ends_with("w11")), "{asked:?}");
    assert_eq!((shows(&model), model.selected_machine.as_deref()), ((true, false), Some("w11")));
}
