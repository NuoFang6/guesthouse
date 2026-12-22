//! What reaches the service when a machine is shut down: one Stop asks its guest, and a second one,
//! which cuts its power, goes only as the answer to a question.

use super::window::after;
use super::*;
use crate::bridge::Status;
use guesthouse_control::client::Unreached;
use guesthouse_ui::{AppModel, DialogKind, UiAction};
use std::sync::mpsc::Receiver;

/// The app with the service there, and the jobs it's sent. No machine is a Windows one, whose devices
/// the app would start asking about.
fn live(names: &[&str]) -> (Main, Receiver<Job>) {
    let machines = names.iter().map(|name| Machine { name: (*name).into(), ..on(State::Running, "a") });
    let mut main = test_main(machines.collect());
    let (jobs, sent) = std::sync::mpsc::channel();
    main.jobs = jobs;
    main.live = true;
    (main, sent)
}

/// A machine that stands at `state`, in the run whose console's pipe is `pipe`.
fn on(state: State, pipe: &str) -> Machine {
    let console_pipe = (!pipe.is_empty()).then(|| pipe.to_owned());
    Machine { state, console_pipe, system: System::Linux, ..machine() }
}

/// The service says the machine `name` stands so now.
fn says(main: &mut Main, name: &str, state: State, pipe: &str) -> AppModel {
    let mut status: Status = main.seen.clone().expect("the service answers");
    let machine = status.machines.iter_mut().find(|machine| machine.name == name).unwrap();
    *machine = Machine { name: name.into(), ..on(state, pipe) };
    main.update(Message::Status(Ok(status)));
    view_model::build(main)
}

fn press(name: &str) -> UiAction {
    UiAction::StopMachine(name.into())
}

fn stops(sent: &Receiver<Job>) -> usize {
    sent.try_iter().filter(|job| matches!(job, Job::Stop(_))).count()
}

#[test]
fn shut_down_pressed_again_sends_nothing_more() {
    let (mut main, sent) = live(&["one"]);
    after(&mut main, [press("one"), press("one")]);
    assert_eq!(sent.try_iter().collect::<Vec<_>>(), [Job::Stop("one".into())]);
    // The palette's is the same Shut Down, and the service says the machine still runs, or runs again
    // for a moment, by an answer from before the guest was asked.
    let palette = || [UiAction::OpenPalette, UiAction::PaletteRunKey("stop:one".into())];
    main.update(Message::Answered(Job::Stop("one".into()), Ok(Answer::Ok)));
    says(&mut main, "one", State::Running, "a");
    after(&mut main, palette());
    says(&mut main, "one", State::Stopping, "a");
    says(&mut main, "one", State::Running, "a");
    let model = after(&mut main, palette().into_iter().chain([press("one")]));
    assert_eq!((stops(&sent), model.dialog), (0, None));
    // Another machine has a Shut Down of its own.
    let (mut main, sent) = live(&["one", "two"]);
    after(&mut main, [press("one"), press("two"), press("one")]);
    assert_eq!(stops(&sent), 2);
}

#[test]
fn force_stop_is_asked_about_before_it_is_sent() {
    for from in [None, Some(UiAction::ShowAllMachines(true)), Some(UiAction::OpenNewMachine)] {
        let (mut main, sent) = live(&["one", "two"]);
        after(&mut main, from);
        says(&mut main, "two", State::Stopping, "a");
        let model = after(&mut main, [press("two")]);
        let dialog = model.dialog.expect("it asks");
        assert_eq!((dialog.kind, dialog.destructive), (DialogKind::ForceStop("two".into()), true));
        // No, by its button or by Escape or a click beside it, sends nothing, and leaves the page.
        for no in [UiAction::CancelDialog, UiAction::CloseModal] {
            let left = (main.page, main.all_machines);
            let model = after(&mut main, [press("two"), no]);
            assert!(model.dialog.is_none());
            assert_eq!((main.page, main.all_machines), left);
        }
        assert_eq!(stops(&sent), 0);
        let model = after(&mut main, [press("two"), UiAction::ConfirmDialog, UiAction::ConfirmDialog]);
        assert_eq!((stops(&sent), model.dialog), (1, None));
    }
}

#[test]
fn the_question_goes_once_there_is_nothing_to_force() {
    let asks = |main: &mut Main| {
        says(main, "one", State::Stopping, "a");
        assert!(after(main, [press("one")]).dialog.is_some());
    };
    // Off, or started again, which can have come as far as stopping again since the last look.
    for (state, pipe) in [
        (State::Off, ""),
        (State::Starting, ""),
        (State::Starting, "a"),
        (State::Running, "b"),
        (State::Stopping, "b"),
    ] {
        let (mut main, sent) = live(&["one"]);
        asks(&mut main);
        assert!(says(&mut main, "one", State::StoppingStalled, "a").dialog.is_some(), "it still stops");
        assert!(says(&mut main, "one", state, pipe).dialog.is_none(), "{state:?} {pipe}");
        after(&mut main, [UiAction::ConfirmDialog]);
        assert_eq!(stops(&sent), 0, "a late yes stops nothing");
    }
    // By its own events, which come before the service's next word on every machine.
    let (mut main, sent) = live(&["one"]);
    asks(&mut main);
    main.watched(vec![Event::State(State::Off)]);
    let model = after(&mut main, [UiAction::ConfirmDialog]);
    assert_eq!((stops(&sent), model.dialog), (0, None));
    // Gone with the service.
    let (mut main, sent) = live(&["one"]);
    asks(&mut main);
    main.update(Message::Status(Err("The service can't be reached.".into())));
    assert!(view_model::build(&main).dialog.is_none());
    after(&mut main, [UiAction::ConfirmDialog]);
    assert_eq!(stops(&sent), 0);
}

#[test]
fn a_machine_can_be_shut_down_again_once_it_was_not_or_runs_anew() {
    let job = || Job::Stop("one".into());
    let refused = || Ok(Answer::Refused { reason: "one isn't running.".into() });
    for answer in [refused(), Err(Unreached::NoService)] {
        let (mut main, sent) = live(&["one"]);
        after(&mut main, [press("one")]);
        main.update(Message::Answered(job(), answer));
        after(&mut main, [press("one")]);
        assert_eq!(stops(&sent), 2);
    }
    // Seen off, or not, as its next run has another pipe, or none yet.
    let runs: [&[(State, &str)]; 3] = [
        &[(State::Stopping, "a"), (State::Off, ""), (State::Running, "b")],
        &[(State::Stopping, "a"), (State::Running, "b")],
        &[(State::Starting, ""), (State::Starting, "")],
    ];
    for seen in runs {
        let (mut main, sent) = live(&["one"]);
        after(&mut main, [press("one")]);
        for (state, pipe) in seen {
            says(&mut main, "one", *state, pipe);
        }
        after(&mut main, [press("one"), press("one")]);
        assert_eq!(stops(&sent), 2, "{seen:?}");
    }
    // One asked while it still started has no pipe to know it by, until it has.
    let (mut main, sent) = live(&["one"]);
    says(&mut main, "one", State::Starting, "");
    after(&mut main, [press("one")]);
    says(&mut main, "one", State::Running, "a");
    after(&mut main, [press("one")]);
    assert_eq!(stops(&sent), 1, "it's the same run");
    // Starting it here is enough, when it was seen off by its own events alone.
    main.watched(vec![Event::State(State::Off)]);
    after(&mut main, [UiAction::StartMachine("one".into())]);
    main.watched(vec![Event::State(State::Starting)]);
    after(&mut main, [press("one"), press("one")]);
    main.update(Message::Answered(Job::Start("one".into()), Ok(Answer::Ok)));
    after(&mut main, [press("one")]);
    assert_eq!(stops(&sent), 1);
}

#[test]
fn a_system_that_cannot_be_asked_is_shut_down_from_inside() {
    let drive = guesthouse_control::DriveSource { drive: 1, partitions: vec![1, 2] };
    let shown = |state, drive| {
        let mut main = test_main(vec![Machine { drive, ..on(state, "a") }]);
        let model = after(&mut main, [press("win")]);
        let shown = &model.machines[0];
        let note = shown.overview_banners.first().map(|note| note.title.clone());
        (note, shown.can_screen, model.dialog.map(|dialog| dialog.body.contains("poweroff")))
    };
    let note = Some("Shut this system down from inside it".to_owned());
    assert_eq!(shown(State::Stopping, Some(drive.clone())), (note, true, Some(true)));
    assert_eq!(shown(State::Running, Some(drive)), (None, true, None));
    assert_eq!(shown(State::Stopping, None), (None, false, Some(false)), "its guest was asked");
}

#[test]
fn a_machine_that_is_off_is_sent_no_stop() {
    for state in [State::Off, State::Failed, State::Installing] {
        let (mut main, sent) = live(&["one"]);
        says(&mut main, "one", state, "");
        let model = after(&mut main, [press("one"), UiAction::CancelInstall("one".into())]);
        assert_eq!((stops(&sent), model.dialog), (0, None), "{state:?}");
    }
}

#[test]
fn a_restart_of_its_own_while_it_starts_is_the_same_run() {
    // A new Windows machine restarts once to get its card. Until that boot has a pipe of its own, the
    // service goes on saying the first one's.
    let (mut main, sent) = live(&["one"]);
    says(&mut main, "one", State::Stopping, "a");
    says(&mut main, "one", State::Starting, "a");
    after(&mut main, [press("one"), press("one")]);
    says(&mut main, "one", State::Running, "b");
    after(&mut main, [press("one")]);
    assert_eq!(stops(&sent), 1);
    // The next run is another one.
    says(&mut main, "one", State::Off, "");
    says(&mut main, "one", State::Running, "c");
    after(&mut main, [press("one")]);
    assert_eq!(stops(&sent), 1);
}

#[test]
fn a_run_heard_of_before_its_pipe_is_one_run() {
    // The log says that it runs before the next status does, which brings the new pipe.
    let (mut main, sent) = live(&["one"]);
    says(&mut main, "one", State::Starting, "a");
    main.watched(vec![Event::State(State::Running)]);
    after(&mut main, [press("one")]);
    says(&mut main, "one", State::Running, "b");
    after(&mut main, [press("one")]);
    assert_eq!(stops(&sent), 1);
}
