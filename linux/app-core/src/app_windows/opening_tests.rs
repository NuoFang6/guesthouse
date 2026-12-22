use super::launcher::{self, Program};
use super::message::Launch;
use super::opening::*;
use crate::machine::Machine;
use crate::testing::{Scratch, scratch_context};

fn machine() -> Machine {
    Machine::new("work", "Office PC", "/d", "/v")
}

fn states(steps: &[Step]) -> Vec<(&str, StepState)> {
    steps.iter().map(|step| (step.text.as_str(), step.state)).collect()
}

#[test]
fn a_machine_that_was_off_has_a_line_for_its_start() {
    use StepState::{Done, Later, Now};
    assert_eq!(
        states(&steps("Office PC", "Paint", Stage::Starting, Stage::Starting)),
        [("Starting Office PC", Now), ("Waiting for Windows", Later), ("Opening Paint", Later)]
    );
    assert_eq!(
        states(&steps("Office PC", "Paint", Stage::Reaching, Stage::Starting)),
        [("Office PC is running", Done), ("Waiting for Windows", Now), ("Opening Paint", Later)]
    );
    assert_eq!(
        states(&steps("Office PC", "Paint", Stage::Asking, Stage::Starting)),
        [("Office PC is running", Done), ("Windows is ready", Done), ("Opening Paint", Now)]
    );
}

#[test]
fn a_paused_machine_has_a_line_for_going_on() {
    use StepState::{Done, Later, Now};
    assert_eq!(
        states(&steps("Office PC", "Paint", Stage::Continuing, Stage::Continuing)),
        [("Continuing Office PC", Now), ("Waiting for Windows", Later), ("Opening Paint", Later)]
    );
    assert_eq!(
        states(&steps("Office PC", "Paint", Stage::Asking, Stage::Continuing)),
        [("Office PC is running", Done), ("Windows is ready", Done), ("Opening Paint", Now)]
    );
}

#[test]
fn a_machine_that_ran_already_has_no_line_about_starting() {
    use StepState::{Done, Later, Now};
    assert_eq!(
        states(&steps("Office PC", "Paint", Stage::Reaching, Stage::Reaching)),
        [("Waiting for Windows", Now), ("Opening Paint", Later)]
    );
    assert_eq!(
        states(&steps("Office PC", "Paint", Stage::Asking, Stage::Reaching)),
        [("Windows is ready", Done), ("Opening Paint", Now)]
    );
}

#[test]
fn the_name_is_the_launcher_entrys_without_the_machine() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let mut machine = machine();
    machine.name = "Win (test)".to_owned();
    let program = Program {
        name: "Paint".to_owned(),
        exe: "mspaint.exe".to_owned(),
        launch: Launch::App("Accessories/Paint".to_owned()),
        icon: None,
    };
    launcher::add(&context, &machine, &program).unwrap();
    assert_eq!(program_name(&context, &machine, "Accessories/Paint", true), "Paint");
    // The same word as a path is another program, which has no entry.
    assert_eq!(program_name(&context, &machine, "Accessories/Paint", false), "Paint");
    assert_eq!(program_name(&context, &machine, r"C:\Tools\Other.EXE", false), "Other");
}

#[test]
fn a_program_with_no_entry_is_named_from_its_word() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let machine = machine();
    let name = |program: &str, start_menu: bool| program_name(&context, &machine, program, start_menu);
    assert_eq!(name(r"C:\Windows\notepad.exe", false), "notepad");
    assert_eq!(name("notepad.exe", false), "notepad");
    assert_eq!(name("Accessories/Paint", true), "Paint");
    assert_eq!(name(r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App", false), "WindowsNotepad");
    assert_eq!(name(".exe", false), "the program");
}

fn stopped(why: Why) -> Stopped {
    Stopped::new(why, "What the command says.")
}

#[test]
fn a_switch_that_is_off_offers_to_turn_it_on_and_says_what_that_costs() {
    let off = offer(&stopped(Why::Off), "Office PC", "Paint", false);
    assert_eq!(off.heading, "App windows is off for Office PC");
    assert_eq!(off.action, Some(Action::TurnOn));
    assert_eq!(Action::TurnOn.label(), "Turn On and Open");
    let running = offer(&stopped(Why::Off), "Office PC", "Paint", true);
    assert_eq!(running.action, Some(Action::TurnOnAndRestart));
    assert!(running.body.contains("a restart closes whatever is open in it"), "{}", running.body);
    assert!(!off.log && !running.log);
}

#[test]
fn an_open_screen_offers_to_close_it() {
    let offer = offer(&stopped(Why::ScreenOpen), "Office PC", "Paint", true);
    assert_eq!(offer.heading, "The screen of Office PC is open");
    assert_eq!(offer.action.map(Action::label), Some("Close the Screen and Open"));
}

#[test]
fn what_a_button_cannot_cure_has_none() {
    let x11 = offer(&stopped(Why::NotWayland), "Office PC", "Paint", true);
    assert_eq!((x11.action, x11.body.as_str()), (None, NOT_WAYLAND));
    let plain = offer(&stopped(Why::NotWindows), "Office PC", "Paint", false);
    assert_eq!((plain.action, plain.body.as_str()), (None, "What the command says."));
    assert_eq!(plain.heading, "Paint was not opened");
}

#[test]
fn a_start_that_failed_keeps_its_own_words_and_offers_the_log() {
    let offer = offer(&stopped(Why::NotStarted), "Office PC", "Paint", false);
    assert_eq!(offer.heading, "Office PC did not start");
    assert_eq!(offer.body, "What the command says.");
    assert_eq!((offer.action, offer.log), (Some(Action::Again), true));
    let other = super::opening::offer(&stopped(Why::Other), "Office PC", "Paint", true);
    assert_eq!((other.action, other.log), (Some(Action::Again), true));
}
