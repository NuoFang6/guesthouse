//! Every state of the switch for Guesthouse's own VMM on the Hardware page, with its words: by what the service says
//! of this PC, by which VMM the machine is on, and by whether it can be changed now.

use super::window::after;
use super::*;
use guesthouse_control::client::Unreached;
use guesthouse_ui::{HardwareDraftVm, UiAction};
use std::sync::mpsc::Receiver;

const PLAIN: &str = "Guesthouse's own VMM runs the machine in place of Hyper-V. It's new, and starting a machine says \
                     what it lacks. Choose before the machine's first start, as it stays with the one that ran it \
                     first.";
const NO_FEATURE: &str =
    "Guesthouse's own VMM needs Windows' feature \"Windows Hypervisor Platform\", which is off.";
const LOCKED: &str = "Turn off the machine to edit hardware.";

/// What the service can say of this PC.
fn can() -> NativeVmm {
    NativeVmm { available: true, reason: None, platform: HyperV::On }
}

fn lacks(what: &str) -> NativeVmm {
    NativeVmm { reason: Some(what.to_owned()), ..NativeVmm::default() }
}

/// It's switched off in the service, for every PC.
fn off_everywhere() -> NativeVmm {
    NativeVmm::default()
}

fn on(vmm_backend: VmmBackend) -> Machine {
    Machine { vmm_backend, ..machine() }
}

fn app(machine: Machine, native_vmm: NativeVmm) -> Main {
    let mut main = test_main(vec![machine]);
    main.seen.as_mut().unwrap().native_vmm = native_vmm;
    main
}

fn page(main: &Main) -> HardwareDraftVm {
    view_model::build(main).machines[0].hardware.clone()
}

/// The switch as it's drawn: whether it's on, and whether it can be pressed. Nothing if it isn't there.
fn switch(main: &Main) -> Option<(bool, bool)> {
    let page = page(main);
    page.show_native.then_some((page.native, page.can_change_native))
}

fn press(main: &mut Main) -> Option<(bool, bool)> {
    after(main, [UiAction::HardwareToggleNative]);
    switch(main)
}

fn save(main: &mut Main) -> Option<(bool, bool)> {
    after(main, [UiAction::SaveHardware]);
    switch(main)
}

/// The app with the service there, and what it's sent.
fn live(machine: Machine, native_vmm: NativeVmm) -> (Main, Receiver<Job>) {
    let mut main = app(machine, native_vmm);
    let (jobs, sent) = std::sync::mpsc::channel();
    main.jobs = jobs;
    main.live = true;
    (main, sent)
}

#[test]
fn there_is_no_switch_where_the_service_has_it_off_for_every_pc() {
    assert_eq!(switch(&app(machine(), off_everywhere())), None);
    // A machine that is on it from before can be taken off, and then there is none any more.
    let mut main = app(on(VmmBackend::Native), off_everywhere());
    assert_eq!(switch(&main), Some((true, true)));
    assert_eq!(press(&mut main), Some((false, true)));
    assert_eq!(save(&mut main), None);
}

#[test]
fn a_pc_that_can_run_it_has_a_switch_that_can_be_pressed_and_undone() {
    for system in [System::Windows, System::Linux] {
        let mut main = app(Machine { system, ..machine() }, can());
        assert_eq!((switch(&main), page(&main).about_native().as_str()), (Some((false, true)), PLAIN));
        assert!(!page(&main).dirty);
        assert_eq!(press(&mut main), Some((true, true)));
        assert!(page(&main).dirty && main.machine().unwrap().vmm_backend == VmmBackend::HyperV);
        after(&mut main, [UiAction::UndoMachineSettings]);
        assert_eq!((switch(&main), page(&main).dirty), (Some((false, true)), false));
        press(&mut main);
        assert_eq!(save(&mut main), Some((true, true)));
        assert_eq!((page(&main).dirty, page(&main).about_native().as_str()), (false, PLAIN));
    }
}

/// How its system starts is on the partitions, where both VMMs find it.
#[test]
fn a_machine_on_this_pcs_own_partitions_is_not_told_to_choose_before_its_first_start() {
    let drive = Some(guesthouse_control::DriveSource::numbered(1, &[1, 2]));
    for native_vmm in [can(), lacks(NO_FEATURE)] {
        let about = page(&app(Machine { drive: drive.clone(), ..machine() }, native_vmm)).about_native();
        assert!(about.contains("so it doesn't stay with the one that ran it first."), "{about}");
        assert!(!about.contains("first start"), "{about}");
    }
}

/// The card shown as chosen, and whether a line says that it changed by itself.
fn card(main: &Main) -> (String, bool) {
    let page = page(main);
    (page.gpu_mode, page.card_note.is_some())
}

#[test]
fn the_card_goes_to_none_with_the_switch_and_back_until_it_is_saved() {
    for system in [System::Windows, System::Linux] {
        let mut main = app(Machine { system, ..machine() }, can());
        assert_eq!(card(&main), ("Auto".into(), false));
        press(&mut main);
        assert_eq!(card(&main), ("None".into(), true));
        press(&mut main);
        assert_eq!((card(&main), page(&main).dirty), (("Auto".into(), false), false));
        press(&mut main);
        save(&mut main);
        assert_eq!(main.machine().unwrap().chosen_card, Card::None);
        assert_eq!(card(&main), ("None".into(), false));
        // What it had before isn't known any more, so the person chooses.
        press(&mut main);
        assert_eq!(card(&main), ("None".into(), false));
    }
}

#[test]
fn a_card_that_was_chosen_stays_whatever_the_switch_says() {
    let named = "NVIDIA GeForce RTX 5090";
    // The machine's own, and one chosen on the page before the switch or after it.
    let chosen = Machine { chosen_card: Card::Named(named.into()), ..machine() };
    let mut main = app(chosen, can());
    press(&mut main);
    assert_eq!(card(&main), (named.into(), false));
    for mode in ["Auto", "None", named] {
        let choose = || UiAction::HardwareSelectGpuMode(mode.into());
        for actions in
            [[choose(), UiAction::HardwareToggleNative], [UiAction::HardwareToggleNative, choose()]]
        {
            let mut main = app(machine(), can());
            main.seen.as_mut().unwrap().cards = cards();
            after(&mut main, actions);
            assert_eq!(card(&main), (mode.into(), false));
            press(&mut main);
            assert_eq!(card(&main), (mode.into(), false));
        }
    }
}

#[test]
fn a_pc_that_lacks_something_says_what_and_has_a_switch_that_cannot_be_pressed() {
    let part = "Guesthouse's own VMM isn't all installed: there is no guesthouse-tpm.exe. Installing Guesthouse again \
                puts it back, if this version has it.";
    for what in [part, NO_FEATURE] {
        let main = app(machine(), lacks(what));
        assert_eq!(switch(&main), Some((false, false)));
        assert_eq!(page(&main).about_native(), format!("{PLAIN} It can't be used now. {what}"));
        assert_eq!(page(&main).apply_hint, None, "the rest of the page can be changed");
    }
}

#[test]
fn a_machine_on_it_can_be_taken_off_where_the_pc_cannot_run_it_any_more() {
    let mut main = app(on(VmmBackend::Native), lacks(NO_FEATURE));
    assert_eq!(switch(&main), Some((true, true)));
    assert!(page(&main).about_native().ends_with(NO_FEATURE));
    assert_eq!(press(&mut main), Some((false, true)), "and on again, as nothing is saved yet");
    assert_eq!(press(&mut main), Some((true, true)));
    assert!(!page(&main).dirty);
    press(&mut main);
    assert_eq!(save(&mut main), Some((false, false)), "but not once it's saved");
}

#[test]
fn a_switch_that_is_turned_on_as_the_pc_stops_being_able_to_can_be_turned_off() {
    let mut main = app(machine(), can());
    press(&mut main);
    main.seen.as_mut().unwrap().native_vmm = lacks(NO_FEATURE);
    assert_eq!(switch(&main), Some((true, true)));
    assert_eq!(press(&mut main), Some((false, false)));
}

#[test]
fn a_machine_that_runs_or_has_no_owner_keeps_its_vmm() {
    let states = [State::Starting, State::Running, State::Stopping, State::Installing];
    let mut held: Vec<Machine> = states.map(|state| Machine { state, ..machine() }).into();
    held.push(Machine { needs_owner: true, ..machine() });
    for machine in held {
        for (backend, is_on) in [(VmmBackend::HyperV, false), (VmmBackend::Native, true)] {
            for pc in [can(), lacks(NO_FEATURE)] {
                let main = app(Machine { vmm_backend: backend, ..machine.clone() }, pc);
                assert_eq!(switch(&main), Some((is_on, false)), "{:?}", machine.state);
                assert_eq!(page(&main).apply_hint.as_deref(), Some(LOCKED));
            }
        }
    }
}

#[test]
fn what_the_service_answers_is_said_and_the_choice_stays_to_be_changed() {
    let (mut main, sent) = live(machine(), can());
    press(&mut main);
    save(&mut main);
    let asked: Vec<Job> = sent.try_iter().filter(|job| matches!(job, Job::Change(..))).collect();
    let [Job::Change(name, settings)] = &asked[..] else { panic!("{asked:?}") };
    assert_eq!((name.as_str(), settings.vmm_backend), ("win", VmmBackend::Native));
    // A press while the service hasn't answered changes nothing.
    assert!(page(&main).saving);
    assert!(press(&mut main).is_some_and(|(is_on, _)| is_on));

    // As for a machine that Hyper-V has run.
    let reason = "This machine has run on Hyper-V, so it stays on Hyper-V.".to_owned();
    main.answered(asked[0].clone(), Ok(Answer::Refused { reason: reason.clone() }));
    let refused = page(&main);
    assert_eq!((refused.apply_hint, refused.dirty, refused.saving), (Some(reason), true, false));
    assert_eq!(press(&mut main), Some((false, true)));
    assert_eq!((page(&main).apply_hint, page(&main).dirty), (None, false));
}

#[test]
fn there_is_no_page_with_the_switch_without_the_service() {
    let mut main = app(machine(), can());
    main.seen = Err(Unreached::NoService.words().to_owned());
    assert!(view_model::build(&main).machines.is_empty());
}
