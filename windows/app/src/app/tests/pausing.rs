//! Pause and Continue: where the window has them, and what reaches the service.

use super::stopping::live;
use super::window::after;
use super::*;
use guesthouse_ui::areas::dialogs::{DialogsAction, MacUiAction, PowerAsk};
use guesthouse_ui::{AppModel, MachineStatus, UiAction};

/// A machine called one that can be paused, as the service tells it.
fn own(state: State) -> Machine {
    Machine {
        name: "one".into(),
        system: System::Linux,
        desktop: Some(guesthouse_control::Desktop::Gnome),
        state,
        vmm_backend: VmmBackend::Native,
        chosen_card: Card::None,
        ..machine()
    }
}

fn shows(main: &mut Main, machine: Machine) -> AppModel {
    let mut status = main.seen.clone().expect("the service answers");
    status.machines = vec![machine];
    main.update(Message::Status(Ok(status)));
    view_model::build(main)
}

fn menu(model: &AppModel) -> Vec<(&str, PowerAsk, bool)> {
    let menu = &model.machines[0].power_menu;
    menu.iter().map(|entry| (entry.label.as_str(), entry.ask, entry.enabled)).collect()
}

fn power(ask: PowerAsk) -> UiAction {
    UiAction::Dialogs(DialogsAction::Mac(MacUiAction::Power("one".into(), ask)))
}

#[test]
fn a_machine_is_paused_continued_and_shut_down_from_its_menu() {
    let (mut main, sent) = live(&["one"]);
    let shut_down = ("Shut Down", PowerAsk::ShutDown, true);
    let model = shows(&mut main, own(State::Running));
    assert_eq!(menu(&model), [("Pause", PowerAsk::Pause, true), shut_down]);
    // Continue does nothing to one that runs, wherever it comes from.
    after(&mut main, [power(PowerAsk::Pause), power(PowerAsk::Continue)]);
    // One that runs has its small picture taken too.
    let asked = sent.try_iter().filter(|job| !matches!(job, Job::CapturePreview(_)));
    assert_eq!(asked.collect::<Vec<_>>(), [Job::Pause("one".into())]);

    let model = shows(&mut main, own(State::Paused));
    assert_eq!(menu(&model), [("Continue", PowerAsk::Continue, true), shut_down]);
    let shown = &model.machines[0];
    assert_eq!(shown.status, MachineStatus::Paused);
    assert_eq!((shown.can_stop, shown.stop_label.as_str()), (true, "Shut Down"));
    assert!(shown.can_screen && !shown.can_start && !shown.can_delete && !shown.hardware.can_edit);
    after(&mut main, [power(PowerAsk::Pause), power(PowerAsk::Continue), power(PowerAsk::ShutDown)]);
    let asked = [Job::Continue("one".into()), Job::Stop("one".into())];
    assert_eq!(sent.try_iter().collect::<Vec<_>>(), asked);
    // Shut Down is sent once a run.
    after(&mut main, [power(PowerAsk::ShutDown)]);
    assert!(sent.try_iter().next().is_none());

    // Then the button is Force Stop, which asks first.
    let model = shows(&mut main, own(State::Stopping));
    assert_eq!((menu(&model), model.machines[0].stop_label.as_str()), (vec![], "Force Stop"));
}

#[test]
fn a_machine_that_cannot_be_paused_has_no_menu_or_a_grey_pause() {
    let (mut main, sent) = live(&["one"]);
    let on_hyper_v = Machine { vmm_backend: VmmBackend::HyperV, ..own(State::Running) };
    assert_eq!(menu(&shows(&mut main, on_hyper_v)), []);
    after(&mut main, [power(PowerAsk::Pause)]);
    let sets_up = Machine { set_up: false, ..own(State::Running) };
    let with_a_card = Machine { chosen_card: Card::Default, ..own(State::Running) };
    for machine in [sets_up, with_a_card] {
        assert_eq!(menu(&shows(&mut main, machine))[0], ("Pause", PowerAsk::Pause, false));
        after(&mut main, [power(PowerAsk::Pause)]);
    }
    assert!(!sent.try_iter().any(|job| matches!(job, Job::Pause(_))));
}
