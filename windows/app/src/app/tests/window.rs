//! The window's own state as the app keeps it: the machine bar, Settings as a page with sheets over
//! it, and what the window is told of the machines. The way between pages is in `pages.rs`.

use super::*;
use guesthouse_ui::machine_bar_words;
use guesthouse_ui::{AppModel, ServiceView, TabId, TextFieldId, UiAction};

pub(super) fn two() -> Vec<Machine> {
    vec![
        Machine { name: "win11".into(), state: State::Running, ..machine() },
        Machine { name: "ubuntu".into(), system: System::Linux, ..machine() },
    ]
}

/// Does `actions` as the window sends them, and says what the window is told then.
pub(super) fn after(main: &mut Main, actions: impl IntoIterator<Item = UiAction>) -> AppModel {
    for action in actions {
        main.update(Message::Ui(action));
    }
    view_model::build(main)
}

pub(super) fn said(model: &AppModel) -> Option<&str> {
    model.toast.as_ref().map(|toast| toast.message.as_str())
}

#[test]
fn hiding_the_machine_bar_is_said_and_kept() {
    let mut main = test_main(two());
    assert!(view_model::build(&main).machine_bar, "it shows until it's hidden");
    let model = after(&mut main, [UiAction::ToggleMachineBar]);
    assert!(!model.machine_bar);
    assert!(said(&model).is_some());
    assert_eq!(said(&model), machine_bar_words(false, true));
    assert!(!main.preferences.machine_bar, "it's kept with the app's other choices");
    // Back on a machine's page, where it's seen to appear, nothing is said, and what was said goes.
    let model = after(&mut main, [UiAction::ToggleMachineBar]);
    assert!(model.machine_bar);
    assert_eq!(said(&model), None);
}

#[test]
fn a_bar_that_comes_on_out_of_sight_is_said() {
    // Settings over a machine's page has the bar too, so it's seen to come.
    let mut main = test_main(two());
    after(&mut main, [UiAction::ToggleMachineBar, UiAction::OpenSettings]);
    let model = after(&mut main, [UiAction::ToggleMachineBar]);
    assert!(model.machine_bar && model.settings.open);
    assert_eq!(said(&model), None);
    // All Machines has none, nor has Settings over it.
    for over in [None, Some(UiAction::OpenSettings)] {
        let mut main = test_main(two());
        after(&mut main, [UiAction::ShowAllMachines(true)]);
        after(&mut main, over);
        for on in [false, true] {
            let model = after(&mut main, [UiAction::ToggleMachineBar]);
            assert_eq!(model.machine_bar, on);
            assert!(said(&model).is_some());
            assert_eq!(said(&model), machine_bar_words(on, false));
        }
    }
    // What was said there of a bar that's off goes too, once it's seen to come.
    let mut main = test_main(two());
    after(&mut main, [UiAction::ShowAllMachines(true), UiAction::ToggleMachineBar]);
    let model = after(&mut main, [UiAction::ShowAllMachines(false), UiAction::ToggleMachineBar]);
    assert!(model.machine_bar);
    assert_eq!(said(&model), None);
    // Another message isn't taken away by the bar.
    let mut main = test_main(two());
    main.preferences.machine_bar = false;
    main.tell("Copied.", false);
    assert_eq!(said(&after(&mut main, [UiAction::ToggleMachineBar])), Some("Copied."));
}

#[test]
fn closing_closes_the_open_sheet_and_settings_only_when_none_is_over_it() {
    for sheet in [UiAction::OpenNewMachine, UiAction::OpenReport, UiAction::OpenPalette] {
        let mut main = test_main(two());
        let model = after(&mut main, [UiAction::OpenSettings, sheet.clone()]);
        assert!(model.settings.open, "{sheet:?} opens over Settings");
        assert!(model.new_machine.open || model.report.open || model.palette.open);
        let model = after(&mut main, [UiAction::CloseModal]);
        assert!(model.settings.open, "{sheet:?} closes and leaves it");
        assert!(!model.new_machine.open && !model.report.open && !model.palette.open);
        let model = after(&mut main, [UiAction::CloseModal]);
        assert!(!model.settings.open);
        assert_eq!(main.page, Page::Machine);
        after(&mut main, [UiAction::CloseModal]);
        assert_eq!(main.page, Page::Machine, "a machine's page has nothing to close to");
    }
}

#[test]
fn a_question_is_answered_with_no_and_what_is_under_it_stays() {
    let mut main = test_main(two());
    after(&mut main, [UiAction::OpenSettings]);
    main.install_ask = true;
    let model = after(&mut main, [UiAction::CloseModal]);
    assert!(model.dialog.is_none() && model.settings.open);
    // The same over New Machine, which keeps what was filled in.
    after(&mut main, [UiAction::OpenNewMachine]);
    main.deleting = Some("ubuntu".into());
    let model = after(&mut main, [UiAction::CloseModal]);
    assert!(model.dialog.is_none() && model.new_machine.open);
}

#[test]
fn a_machine_or_a_tab_closes_settings() {
    let mut main = test_main(two());
    let model = after(&mut main, [UiAction::OpenSettings, UiAction::SelectMachine("ubuntu".into())]);
    assert!(!model.settings.open);
    assert_eq!(model.selected_machine.as_deref(), Some("ubuntu"));
    let model = after(&mut main, [UiAction::OpenSettings, UiAction::SelectTab(TabId::Storage)]);
    assert!(!model.settings.open);
    assert_eq!((model.active_tab, main.page), (TabId::Storage, Page::Machine));
    // The machine's own again, and one that went in the meantime.
    for name in ["ubuntu", "gone"] {
        let model = after(&mut main, [UiAction::OpenSettings, UiAction::SelectMachine(name.into())]);
        assert!(!model.settings.open, "{name}");
        assert_eq!(model.selected_machine.as_deref(), Some("ubuntu"));
    }
}

#[test]
fn settings_closes_to_a_machine_that_came_while_it_was_open() {
    let mut main = test_main(Vec::new());
    after(&mut main, [UiAction::OpenSettings]);
    let Ok(status) = main.seen.clone() else { panic!("the service answers") };
    main.take_status(Ok(crate::bridge::Status { machines: two(), ..status }));
    assert!(view_model::build(&main).settings.open, "it isn't closed by that");
    after(&mut main, [UiAction::CloseModal]);
    assert_eq!(main.page, Page::Machine);
}

#[test]
fn settings_shows_where_a_machine_cannot() {
    // An update is what puts a service of another version right, so Settings has to be reached.
    let mut main = test_main(two());
    main.take_status(Err("The service can't be reached.".into()));
    assert!(matches!(view_model::build(&main).service, ServiceView::ServiceAway { .. }));
    let model = after(&mut main, [UiAction::OpenSettings]);
    assert!(model.settings.open);
    assert!(matches!(model.service, ServiceView::ServiceAway { .. }), "the window is told how it is");
    let model = after(&mut main, [UiAction::CloseModal]);
    assert!(!model.settings.open && matches!(model.service, ServiceView::ServiceAway { .. }));
    // A machine with no owner has a page of its own kind, and is in All Machines with the others.
    let unowned = Machine { needs_owner: true, ..machine() };
    let mut main = test_main(vec![unowned]);
    assert!(matches!(view_model::build(&main).service, ServiceView::NeedsOwner { .. }));
    let model = after(&mut main, [UiAction::ShowAllMachines(true)]);
    assert!(model.shows_all_machines() && model.service == ServiceView::Ready);
    let model = after(&mut main, [UiAction::SelectMachine("win".into())]);
    assert!(matches!(model.service, ServiceView::NeedsOwner { .. }), "and its page is there again");
}

#[test]
fn the_palette_hides_and_shows_the_bar() {
    let mut main = test_main(two());
    let title = |model: &AppModel| {
        model.palette.entries.iter().find(|entry| entry.key == "bar").map(|entry| entry.title.clone())
    };
    let model = after(&mut main, [UiAction::OpenPalette]);
    assert_eq!(title(&model).as_deref(), Some("Hide Machine Bar"));
    after(&mut main, [UiAction::PaletteRunKey("bar".into())]);
    let model = after(&mut main, [UiAction::OpenPalette]);
    assert!(!model.machine_bar);
    assert_eq!(title(&model).as_deref(), Some("Show Machine Bar"));
}

#[test]
fn a_machines_facts_are_its_kept_settings() {
    let mut main = test_main(two());
    main.handle_ui_action(UiAction::SelectMachine("ubuntu".into()));
    // A change that isn't saved is on its own page, and not yet what the machine has.
    let model = after(&mut main, [UiAction::HardwareDeltaCpu(4), UiAction::HardwareDeltaMemory(8)]);
    let shown = model.machines.iter().find(|machine| machine.name == "ubuntu").unwrap();
    assert!(shown.hardware.dirty);
    let specs = &shown.specs;
    assert_eq!((specs.processor.as_str(), specs.memory.as_str()), ("4 cores", "8 GB"));
    assert_eq!((specs.disk.as_str(), specs.network.as_str()), ("Up to 128 GB", "Shared"));
    assert_eq!(specs.graphics, "RTX 5090");
    assert!(model.machines.iter().all(|machine| machine.memory.is_none()), "the app reads no figure of it");
}

#[test]
fn the_stop_button_is_there_until_a_machine_is_off_and_then_forces_it() {
    let shown = |state| {
        let main = test_main(vec![Machine { state, ..machine() }]);
        view_model::build(&main).machines.remove(0)
    };
    for state in [State::Starting, State::Running] {
        let shown = shown(state);
        assert_eq!((shown.can_stop, shown.stop_label.as_str()), (true, "Shut Down"), "{state:?}");
    }
    // One whose guest hangs has no other way to be turned off.
    for state in [State::Stopping, State::StoppingStalled] {
        let shown = shown(state);
        assert_eq!((shown.can_stop, shown.stop_label.as_str()), (true, "Force Stop"), "{state:?}");
    }
    // The service refuses to stop a making, so nothing offers it.
    for state in [State::Off, State::Failed, State::Installing] {
        let shown = shown(state);
        assert!(!shown.can_stop && !shown.can_cancel_install, "{state:?}");
    }
}

#[test]
fn only_a_linux_server_has_no_screen() {
    let drive = guesthouse_control::DriveSource::numbered(1, &[1, 2]);
    let linux = Machine { system: System::Linux, state: State::Running, ..machine() };
    for (made, none) in [
        (Machine { system: System::Windows, ..linux.clone() }, false),
        (Machine { desktop: Some(guesthouse_control::Desktop::Gnome), ..linux.clone() }, false),
        // A system of the person's own, which may have a desktop the app knows nothing of.
        (Machine { drive: Some(drive), ..linux.clone() }, false),
        (Machine { vmm_backend: VmmBackend::Native, ..linux.clone() }, false),
        (linux, true),
    ] {
        assert_eq!(view_model::build(&test_main(vec![made])).machines[0].no_screen, none);
    }
}

#[test]
fn remote_desktop_says_what_it_waits_for() {
    let shown = |state, address: Option<&str>| {
        let main = test_main(vec![Machine { state, address: address.map(str::to_owned), ..machine() }]);
        let shown = view_model::build(&main).machines.remove(0);
        (shown.can_rdp, shown.rdp_note)
    };
    let waits = (false, "Once it's on the network".to_owned());
    assert_eq!(shown(State::Running, None), waits);
    // The last run's address, which the service keeps, isn't one to open now.
    assert_eq!(shown(State::Off, Some("172.24.80.12")), waits);
    let (can, note) = shown(State::Running, Some("172.24.80.12"));
    assert!(can && note.starts_with("172.24.80.12"), "{note}");
}

#[test]
fn the_palette_calls_a_section_what_its_tab_says() {
    for section in Section::ALL {
        assert_eq!(section.label(), ui_actions::tab_for_section(section).label());
    }
}

#[test]
fn a_preset_and_a_picked_color_take_effect_and_are_kept() {
    let mut main = test_main(two());
    for (id, preset) in
        [("light", CustomThemeColors::light_preset()), ("dark", CustomThemeColors::dark_preset())]
    {
        let model = after(&mut main, [UiAction::ApplyCustomThemePreset(id.into())]);
        assert_eq!(model.custom_theme, preset, "{id}");
        assert_eq!(main.preferences.custom_theme, preset, "{id}");
    }
    let picked = |field, value: &str| UiAction::TextChanged { field, value: value.into() };
    let model = after(
        &mut main,
        [
            picked(TextFieldId::CustomBgColor, "#102030"),
            picked(TextFieldId::CustomSurfaceColor, "#203040"),
            picked(TextFieldId::CustomTextColor, "#f0f0f0"),
            picked(TextFieldId::CustomAccentColor, "#ff5500"),
        ],
    );
    let expected = CustomThemeColors {
        bg: "#102030".into(),
        surface: "#203040".into(),
        text: "#f0f0f0".into(),
        accent: "#ff5500".into(),
    };
    assert_eq!(model.custom_theme, expected);
    assert_eq!(main.preferences.custom_theme, expected);
}

#[test]
fn a_half_typed_color_is_shown_and_not_kept() {
    let mut main = test_main(two());
    let dark = CustomThemeColors::dark_preset();
    after(&mut main, [UiAction::OpenSettings, UiAction::ApplyCustomThemePreset("dark".into())]);
    let typed =
        |value: &str| UiAction::TextChanged { field: TextFieldId::CustomBgColor, value: value.into() };
    let model = after(&mut main, [typed("#10")]);
    assert_eq!(model.custom_theme.bg, "#10", "the field has what's typed");
    assert_eq!(main.preferences.custom_theme, dark, "and the next start the last color it was");
    // Another color is kept, and takes nothing half typed with it.
    let accent = UiAction::TextChanged { field: TextFieldId::CustomAccentColor, value: "#ff5500".into() };
    after(&mut main, [accent]);
    let kept = CustomThemeColors { accent: "#ff5500".into(), ..dark.clone() };
    assert_eq!(main.preferences.custom_theme, kept);
    // The preset it already was puts the field right too, and so does coming back to Settings.
    let model = after(&mut main, [typed("#10"), UiAction::ApplyCustomThemePreset("dark".into())]);
    assert_eq!(model.custom_theme, dark);
    let model = after(&mut main, [typed(""), UiAction::CloseModal, UiAction::OpenSettings]);
    assert_eq!(model.custom_theme, dark);
}

#[test]
fn a_message_goes_by_itself_and_takes_no_later_one_with_it() {
    let mut main = test_main(two());
    main.tell("win11 is deleted.", false);
    let model = view_model::build(&main);
    assert_eq!(said(&model), Some("win11 is deleted."));
    assert_eq!(model.news, None, "it's said once, and not over the page as well");
    let first = main.news_id;
    main.tell("Copied.", false);
    main.update(Message::NewsDone(first));
    assert_eq!(said(&view_model::build(&main)), Some("Copied."), "the first one's time isn't this one's");
    main.update(Message::NewsDone(main.news_id));
    assert_eq!(said(&view_model::build(&main)), None);
}

#[test]
fn a_bad_message_stays_until_it_is_clicked_whatever_good_one_comes() {
    let bad = "new couldn't be made: disk full";
    let now = |main: &Main| said(&view_model::build(main)).map(str::to_owned);
    let mut main = test_main(two());
    main.tell(bad, true);
    main.tell("Copied.", false);
    main.tell("Copied.", false);
    assert_eq!(now(&main).as_deref(), Some("Copied."), "the last thing done is answered");
    main.update(Message::NewsDone(main.news_id));
    assert_eq!(now(&main).as_deref(), Some(bad));
    // Clicked away before its time is up, the good one takes nothing with it when that comes.
    main.tell("Copied.", false);
    let copied = main.news_id;
    after(&mut main, [UiAction::DismissToast]);
    main.update(Message::NewsDone(copied));
    assert_eq!(now(&main).as_deref(), Some(bad));
    after(&mut main, [UiAction::DismissToast]);
    assert_eq!(now(&main), None);
    // A later bad one is what there is to read.
    main.tell("first", true);
    main.tell("Copied.", false);
    main.tell("second", true);
    let model = after(&mut main, [UiAction::DismissToast]);
    assert_eq!(said(&model), None);
}

#[test]
fn what_went_wrong_is_old_news_once_the_same_goes_well() {
    let refused = || Ok(Answer::Refused { reason: "It can't grow. Delete the snapshots first.".into() });
    let now = |main: &Main| said(&view_model::build(main)).map(str::to_owned);
    let grow = |name: &str| Job::Grow(name.into(), 256);
    let mut main = test_main(two());
    main.update(Message::Answered(grow("win11"), refused()));
    // Another machine's, or another job on this one, says nothing about it.
    for other in [grow("ubuntu"), Job::Snapshot("win11".into(), "Before".into())] {
        main.update(Message::Answered(other, Ok(Answer::Ok)));
        main.update(Message::NewsDone(main.news_id));
        assert!(now(&main).is_some_and(|words| words.starts_with("It can't grow")));
    }
    main.tell("Copied.", false);
    main.update(Message::Answered(grow("win11"), Ok(Answer::Ok)));
    main.update(Message::NewsDone(main.news_id));
    assert_eq!(now(&main), None);
}

#[test]
fn a_making_or_hyper_v_that_works_the_second_time_leaves_no_word_of_the_first() {
    let now = |main: &Main| said(&view_model::build(main)).map(str::to_owned);
    let mut main = test_main(two());
    main.update(Message::FeatureDone(Feature::HyperV, Some("DISM failed.".into())));
    assert!(now(&main).is_some_and(|words| words.contains("DISM failed.")));
    main.update(Message::FeatureDone(Feature::HyperV, None));
    main.update(Message::NewsDone(main.news_id));
    assert_eq!(now(&main), None);

    let making = || Some(Making { name: "ubuntu".into(), lines: new_log(), ended: None, told: false });
    main.making = making();
    main.update(Message::Created(Some("disk full".into())));
    assert_eq!(now(&main).as_deref(), Some("ubuntu couldn't be made: disk full"));
    main.making = making();
    main.update(Message::Created(None));
    assert_eq!(now(&main), None);
}

#[test]
fn putting_a_message_away_leaves_the_restart_line() {
    let mut main = test_main(two());
    if let Ok(status) = &mut main.seen {
        status.bridging.hyper_v = HyperV::RestartPending;
    }
    main.tell("Copied.", false);
    let model = after(&mut main, [UiAction::DismissToast]);
    assert_eq!(said(&model), None);
    assert!(model.machines.iter().all(|machine| machine.needs_restart_banner.is_some()));
}

#[test]
fn a_machines_own_button_is_about_that_machine() {
    // All Machines has a button on each card, whichever machine is selected. Neither machine is a
    // Windows one, whose devices the app would start asking the service about.
    let running = Machine { system: System::Linux, state: State::Running, ..machine() };
    let machines = ["one", "two"].map(|name| Machine { name: name.into(), ..running.clone() });
    let mut main = test_main(machines.into());
    let (jobs, asked) = std::sync::mpsc::channel();
    main.jobs = jobs;
    main.live = true;
    assert_eq!(main.selected.as_deref(), Some("one"));
    let two = || "two".to_owned();
    after(
        &mut main,
        [UiAction::StartMachine(two()), UiAction::OpenScreen(two()), UiAction::StopMachine(two())],
    );
    let asked: Vec<Job> = asked.try_iter().collect();
    assert_eq!(asked, [Job::Start(two()), Job::View(two()), Job::Stop(two())]);
    assert_eq!(main.selected.as_deref(), Some("one"), "it stays where it is");
}

#[test]
fn only_a_machine_on_hyper_v_has_its_console() {
    for (vmm_backend, has) in [(VmmBackend::HyperV, true), (VmmBackend::Native, false)] {
        let main = test_main(vec![Machine { vmm_backend, ..machine() }]);
        assert_eq!(view_model::build(&main).machines[0].console.is_some(), has, "{vmm_backend:?}");
    }
}

#[test]
fn a_guest_on_the_own_vmm_is_reached_by_its_forwards_alone() {
    let on_it = Machine {
        state: State::Running,
        vmm_backend: VmmBackend::Native,
        address: Some("10.0.2.15".to_owned()),
        ..machine()
    };
    let shown = |machine| {
        let shown = view_model::build(&test_main(vec![machine])).machines.remove(0);
        (shown.can_rdp, shown.rdp_note)
    };
    assert_eq!(shown(on_it.clone()), (false, "Needs a forward to 3389".to_owned()));
    let forwards = vec![Forward { host_port: 13389, guest_port: 3389 }];
    let with = Machine { forwards, ..on_it.clone() };
    assert_eq!(shown(with.clone()), (true, "127.0.0.1:13389, needs Pro".to_owned()));
    // With no network there are no forwards either.
    let waits = (false, "Once it's on the network".to_owned());
    assert_eq!(shown(Machine { network: false, address: None, ..with }), waits);

    let linux = Machine { system: System::Linux, ssh_port: Some(2222), ..on_it };
    let ways = |machine: &Machine| ssh_lines(machine, "me").iter().map(|(way, _)| *way).collect::<Vec<_>>();
    assert_eq!(ways(&linux), ["SSH"]);
    let checked_address = Some("172.24.80.12".to_owned());
    let on_hyper_v = Machine { vmm_backend: VmmBackend::HyperV, checked_address, ..linux };
    assert_eq!(ways(&on_hyper_v), ["SSH", "SSH by IP"]);
}

#[test]
fn a_forward_is_added_as_it_is_typed_and_is_tcp() {
    let mut main = test_main(vec![machine()]);
    let typed = |field, value: &str| UiAction::TextChanged { field, value: value.to_owned() };
    let shown = after(
        &mut main,
        [
            typed(TextFieldId::PortForwardHost, "8080"),
            typed(TextFieldId::PortForwardGuest, "80"),
            UiAction::AddPortForward,
        ],
    );
    let forwards = &shown.machines[0].network.forwards;
    let shown: Vec<_> =
        forwards.iter().map(|it| [&it.protocol, &it.host_port, &it.guest_port].map(String::as_str)).collect();
    assert_eq!(shown, [["tcp", "8080", "80"]]);
    assert_eq!(
        main.draft.as_ref().unwrap().settings().unwrap().forwards,
        [Forward { host_port: 8080, guest_port: 80 }]
    );
}

#[test]
fn remote_desktop_is_asked_of_the_service_which_knows_where_it_is() {
    let mut main = test_main(vec![machine()]);
    let (jobs, asked) = std::sync::mpsc::channel();
    main.jobs = jobs;
    main.live = true;
    let name = main.selected.clone().unwrap();
    after(&mut main, [UiAction::OpenRemoteDesktop]);
    let asked: Vec<Job> = asked.try_iter().collect();
    assert_eq!(asked, [Job::RemoteDesktop(name.clone()), Job::Account(name)]);
}

#[test]
fn a_report_starts_about_the_machine_whose_page_shows() {
    let mut main = test_main(two());
    let model = after(&mut main, [UiAction::OpenReport]);
    assert_eq!(model.report.machines[model.report.machine_index], "win11");
    // From All Machines or Settings it's about none, until one is chosen.
    for from in [UiAction::ShowAllMachines(true), UiAction::OpenSettings] {
        let mut main = test_main(two());
        after(&mut main, [from]);
        assert_eq!(after(&mut main, [UiAction::OpenReport]).report.machine_index, 0);
    }
}

#[test]
fn the_ports_forwarded_are_said_in_words() {
    for (count, words) in [(0, "0 port forwards"), (1, "1 port forward"), (2, "2 port forwards")] {
        let forwards = vec![Forward { host_port: 8080, guest_port: 80 }; count];
        let main = test_main(vec![Machine { forwards, ..machine() }]);
        let detail = view_model::build(&main).machines[0].network_detail.clone();
        assert_eq!(detail, format!("No IP yet · {words}"));
    }
}

#[test]
fn snapshots_are_the_newest_first_and_each_is_asked_about_as_itself() {
    let snapshot = |id, label: &str| SnapshotInfo {
        id,
        label: label.to_owned(),
        taken: 1_795_000_000 + id,
        current: false,
    };
    // As the service lists them, the oldest first. A label can be used again.
    let snapshots = vec![snapshot(1, "clean"), snapshot(2, "drivers"), snapshot(5, "clean")];
    let mut main = test_main(vec![Machine { snapshots, ..machine() }]);
    let model = view_model::build(&main);
    let names: Vec<&str> = model.machines[0].storage.snapshots.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["clean (ID 5)", "drivers", "clean (ID 1)"]);
    for (name, id) in names.into_iter().zip([5, 2, 1]) {
        let name = name.to_owned();
        for (action, revert) in
            [(UiAction::RestoreSnapshot(name.clone()), true), (UiAction::DeleteSnapshot(name.clone()), false)]
        {
            let model = after(&mut main, [action]);
            assert!(model.dialog.is_some_and(|dialog| dialog.title.contains(&name)), "{name}");
            let ask = main.snapshot_ask.take().unwrap();
            assert_eq!((ask.id, ask.revert), (id, revert), "{name}");
        }
    }
    after(&mut main, [UiAction::DeleteSnapshot("gone".into())]);
    assert!(main.snapshot_ask.is_none());
}
