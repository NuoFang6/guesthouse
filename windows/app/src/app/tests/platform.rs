//! Turning on Windows Hypervisor Platform from the Hardware page, and New Machine's switch for Guesthouse's own VMM:
//! each state with its words, and nothing of either where the service runs no machine on it.

use super::window::after;
use super::*;
use crate::hyper_v::PLATFORM_RESTART_LINE;
use guesthouse_ui::{AppModel, NewMachineVm, PlatformVm, UiAction};

fn off() -> NativeVmm {
    stands(HyperV::Off)
}

/// What the service says where the feature stands so.
fn stands(platform: HyperV) -> NativeVmm {
    let reason = (platform != HyperV::On).then(|| "It waits for Windows.".to_owned());
    NativeVmm { available: reason.is_none(), reason, platform }
}

fn app(native_vmm: NativeVmm) -> Main {
    let mut main = test_main(vec![machine()]);
    main.seen.as_mut().unwrap().native_vmm = native_vmm;
    main
}

fn platform(model: &AppModel) -> Option<PlatformVm> {
    model.machines[0].hardware.platform.clone()
}

fn row(main: &Main) -> Option<PlatformVm> {
    platform(&view_model::build(main))
}

#[test]
fn the_page_says_where_the_feature_stands_and_what_can_be_done() {
    let failed = |log: Option<&str>| HyperV::Failed { reason: "No room.".into(), log: log.map(String::from) };
    let enable = UiAction::EnableHypervisorPlatform;
    for (platform, about, button, can_press, action) in [
        (HyperV::Off, "which is off", "Turn On…", true, enable.clone()),
        (failed(None), "It couldn't be turned on. No room.", "Try Again…", true, enable.clone()),
        (failed(Some("dism.log")), "No room. DISM's log is dism.log.", "Try Again…", true, enable.clone()),
        (HyperV::TurningOn { percent: None }, "Being turned on. No", "Turning On…", false, enable.clone()),
        (HyperV::TurningOn { percent: Some(40) }, "turned on, 40% done. No", "Turning On…", false, enable),
        (HyperV::RestartPending, "restart to finish", "Restart Windows…", true, UiAction::RestartWindows),
    ] {
        let row = row(&app(stands(platform.clone()))).unwrap_or_else(|| panic!("{platform:?}"));
        assert!(row.about.contains(about), "{platform:?}: {}", row.about);
        assert_eq!((row.button.as_str(), row.can_press, row.action), (button, can_press, action));
    }
    // There's nothing to press where it's on or that wouldn't help. The switch says why.
    let unknown = HyperV::Unknown { reason: "?".into() };
    for platform in [HyperV::On, HyperV::NotInEdition, HyperV::NoVirtualization, unknown, HyperV::Unsaid] {
        assert_eq!(row(&app(stands(platform.clone()))), None, "{platform:?}");
    }
}

#[test]
fn it_is_turned_on_once_the_person_says_so_and_then_waits_for_the_restart() {
    let mut main = app(off());
    let asked = after(&mut main, [UiAction::EnableHypervisorPlatform]).dialog.unwrap();
    assert_eq!(asked.title, "Turn on Windows Hypervisor Platform?");
    assert!(asked.body.contains("requires a restart"), "{}", asked.body);
    let kept = after(&mut main, [UiAction::CancelDialog]);
    assert!(kept.dialog.is_none());
    assert_eq!(platform(&kept).unwrap().button, "Turn On…");

    // The preview's way, which asks no service: it works at once.
    let done = after(&mut main, [UiAction::EnableHypervisorPlatform, UiAction::ConfirmDialog]);
    assert_eq!(platform(&done).unwrap().button, "Restart Windows…");
    assert_eq!(done.machines[0].needs_restart_banner.as_deref(), Some(PLATFORM_RESTART_LINE));
    assert_eq!(main.hyper_v(), HyperV::Unsaid, "that's another one");
    let restart = after(&mut main, [UiAction::RestartWindows]).dialog.unwrap();
    assert_eq!(restart.title, "Restart Windows now?");
}

#[test]
fn while_it_is_asked_for_the_button_waits_and_how_it_ended_is_said() {
    let mut main = app(off());
    main.feature_asking = Some(Feature::HypervisorPlatform);
    assert!(!row(&main).unwrap().can_press);
    let said = "win is running or being worked on.";
    main.update(Message::FeatureDone(Feature::HypervisorPlatform, Some(said.into())));
    let model = view_model::build(&main);
    let toast = model.toast.clone().unwrap();
    assert!(toast.message.contains("Windows Hypervisor Platform wasn't turned on. win is running"));
    assert!(platform(&model).unwrap().can_press);
}

/// The Network page's button for Hyper-V: its words, and whether it can be pressed.
fn hyper_v_button(main: &Main) -> (String, bool) {
    let network = view_model::build(main).machines[0].network.clone();
    assert!(network.hyper_v_needed);
    (network.hyper_v_note.unwrap_or_default(), !network.hyper_v_busy && !network.hyper_v_waits)
}

#[test]
fn each_features_button_waits_while_the_other_is_turned_on_and_says_so() {
    let mut main = app(off());
    let hyper_v = |main: &mut Main, stands: HyperV| {
        main.seen.as_mut().unwrap().bridging.hyper_v = stands;
    };
    hyper_v(&mut main, HyperV::Off);
    assert!(row(&main).unwrap().can_press && hyper_v_button(&main).1);

    main.feature_asking = Some(Feature::HyperV);
    let waits = row(&main).unwrap();
    assert_eq!((waits.button.as_str(), waits.can_press), ("Turn On…", false));
    assert!(waits.about.starts_with("Hyper-V is being turned on now."), "{}", waits.about);

    main.feature_asking = Some(Feature::HypervisorPlatform);
    let (note, can_press) = hyper_v_button(&main);
    assert!(!can_press && note.starts_with("Windows Hypervisor Platform is being turned on now."), "{note}");

    // The same where another window asked for it.
    main.feature_asking = None;
    main.seen.as_mut().unwrap().native_vmm = stands(HyperV::TurningOn { percent: Some(40) });
    assert!(!hyper_v_button(&main).1);
    main.seen.as_mut().unwrap().native_vmm = off();
    hyper_v(&mut main, HyperV::TurningOn { percent: Some(40) });
    assert!(!row(&main).unwrap().can_press);
}

fn new_machine(main: &mut Main, choice: Choice) -> NewMachineVm {
    main.page = Page::New;
    main.form.choose::<&str>(choice, &[]);
    view_model::build(main).new_machine
}

fn native_switch(vm: &NewMachineVm) -> Option<(bool, bool)> {
    vm.show_native.then_some((vm.native, vm.can_change_native))
}

#[test]
fn a_new_machine_is_made_for_the_vmm_that_is_chosen() {
    let mut main = app(stands(HyperV::On));
    let ubuntu = Choice::Distro(guesthouse_control::Distro::Ubuntu);
    assert_eq!(native_switch(&new_machine(&mut main, ubuntu)), Some((false, true)));
    assert_eq!(main.form.machine().unwrap().vmm_backend, VmmBackend::HyperV);
    let on = after(&mut main, [UiAction::ToggleNewNative]).new_machine;
    assert_eq!((native_switch(&on), on.native_refused), (Some((true, true)), None));
    assert_eq!(main.form.machine().unwrap().vmm_backend, VmmBackend::Native);

    // One that starts from this PC's own partitions is made for Hyper-V, whatever was chosen before.
    assert_eq!(native_switch(&new_machine(&mut main, Choice::Drive)), None);
    main.form.partitions = vec![1];
    main.form.drive = Some(1);
    assert_eq!(main.form.machine().unwrap().vmm_backend, VmmBackend::HyperV);
}

#[test]
fn windows_does_not_restart_while_the_other_feature_is_turned_on() {
    let mut main = app(stands(HyperV::RestartPending));
    main.feature_asking = Some(Feature::HyperV);
    let waits = row(&main).unwrap();
    assert_eq!((waits.button.as_str(), waits.can_press), ("Restart Windows…", false));
    assert!(waits.about.ends_with("once Hyper-V is turned on too."), "{}", waits.about);
    main.feature_asking = None;
    assert!(row(&main).unwrap().can_press);

    let mut main = app(off());
    main.seen.as_mut().unwrap().bridging.hyper_v = HyperV::RestartPending;
    let network = |main: &Main| view_model::build(main).machines[0].network.clone();
    assert!(network(&main).restart_pending && !network(&main).hyper_v_waits);
    main.feature_asking = Some(Feature::HypervisorPlatform);
    let waits = network(&main);
    let note = waits.hyper_v_note.unwrap();
    assert!(waits.hyper_v_waits && note.starts_with("Hyper-V is turned on."), "{note}");
}

/// The card shown as chosen, whether a line says that it changed by itself, and the card that is asked for.
fn card(main: &Main) -> (String, bool, Card) {
    let vm = view_model::build(main).new_machine;
    let asked = main.form.machine().unwrap().card.expect("an older service needs one");
    let says_it_changed = vm.card_note.is_some_and(|note| note.starts_with("Changed to None"));
    (vm.cards[vm.card_index].clone(), says_it_changed, asked)
}

fn auto() -> (String, bool, Card) {
    ("Auto (Default)".into(), false, Card::Default)
}

#[test]
fn the_card_goes_with_the_vmm_until_the_person_chooses_one() {
    let mut main = app(stands(HyperV::On));
    new_machine(&mut main, Choice::Distro(guesthouse_control::Distro::Ubuntu));
    assert_eq!(card(&main), auto());
    let on = after(&mut main, [UiAction::ToggleNewNative]).new_machine;
    assert_eq!(card(&main), ("None (CPU only)".into(), true, Card::None));
    assert!(on.card_note.unwrap().contains("goes back to Auto when Native Backend is turned off"));
    assert!(!on.plan_lines.iter().any(|line| line.contains("has its card")), "{:?}", on.plan_lines);
    let off = after(&mut main, [UiAction::ToggleNewNative]).new_machine;
    assert_eq!(card(&main), auto());
    assert!(off.plan_lines.iter().any(|line| line.contains("has its card")), "{:?}", off.plan_lines);
}

#[test]
fn a_card_that_the_person_chose_stays_whatever_runs_the_machine() {
    for (index, chosen) in [(0, Card::Default), (1, Card::None)] {
        // Chosen before the switch is turned on, and after.
        for actions in [
            [UiAction::SelectNewCard(index), UiAction::ToggleNewNative],
            [UiAction::ToggleNewNative, UiAction::SelectNewCard(index)],
        ] {
            let mut main = app(stands(HyperV::On));
            new_machine(&mut main, Choice::Distro(guesthouse_control::Distro::Ubuntu));
            after(&mut main, actions);
            let (_, says_it_changed, asked) = card(&main);
            assert_eq!((says_it_changed, asked), (false, chosen.clone()), "it's theirs");
            after(&mut main, [UiAction::ToggleNewNative]);
            assert_eq!(card(&main).2, chosen);
        }
    }
}

#[test]
fn a_linux_machine_without_a_card_is_told_that_it_stays_so_where_the_pc_has_none() {
    let stays = |main: &Main| {
        let note = view_model::build(main).new_machine.card_note;
        note.is_some_and(|note| note.ends_with("can't be given one later."))
    };
    for (choice, linux) in [
        (Choice::Distro(guesthouse_control::Distro::Ubuntu), true),
        (Choice::LinuxIso, true),
        (Choice::Windows, false),
    ] {
        let mut main = app(stands(HyperV::On));
        new_machine(&mut main, choice);
        assert!(!stays(&main), "it has a card");
        after(&mut main, [UiAction::ToggleNewNative]);
        assert_eq!(stays(&main), linux, "{choice:?}");
        // Chosen on Hyper-V, it's the same.
        after(&mut main, [UiAction::ToggleNewNative, UiAction::SelectNewCard(1)]);
        assert_eq!((main.form.given_card(), stays(&main)), (Card::None, linux), "{choice:?}");
        // A PC with a card leaves room for it.
        main.seen.as_mut().unwrap().cards = cards();
        assert!(!stays(&main), "{choice:?}");
    }
}

#[test]
fn a_machine_that_starts_from_a_drive_keeps_its_card_as_hyper_v_runs_it() {
    let mut main = app(stands(HyperV::On));
    new_machine(&mut main, Choice::Distro(guesthouse_control::Distro::Ubuntu));
    after(&mut main, [UiAction::ToggleNewNative]);
    new_machine(&mut main, Choice::Drive);
    (main.form.drive, main.form.partitions) = (Some(1), vec![1]);
    assert_eq!(card(&main), auto());
}

#[test]
fn new_machine_says_why_the_vmm_cannot_be_chosen() {
    let ubuntu = Choice::Distro(guesthouse_control::Distro::Ubuntu);
    let mut main = app(off());
    let vm = new_machine(&mut main, ubuntu);
    assert_eq!((native_switch(&vm), vm.native_refused), (Some((false, false)), off().reason));
    after(&mut main, [UiAction::ToggleNewNative]);
    assert!(!main.form.native);
    // Chosen before the PC stopped being able to: it can be turned off, and stays off.
    main.form.native = true;
    assert_eq!(native_switch(&new_machine(&mut main, ubuntu)), Some((true, true)));
    assert_eq!(
        native_switch(&after(&mut main, [UiAction::ToggleNewNative]).new_machine),
        Some((false, false))
    );
}

#[test]
fn nothing_of_either_shows_where_the_service_has_it_off_for_every_pc() {
    let mut main = app(NativeVmm::default());
    assert_eq!(row(&main), None);
    let vm = new_machine(&mut main, Choice::Distro(guesthouse_control::Distro::Ubuntu));
    assert_eq!((native_switch(&vm), vm.native_refused), (None, None));
    after(&mut main, [UiAction::ToggleNewNative]);
    assert_eq!(main.form.machine().unwrap().vmm_backend, VmmBackend::HyperV);
}
