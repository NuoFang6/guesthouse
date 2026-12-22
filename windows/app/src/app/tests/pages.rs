//! The way between pages: a machine's, All Machines and Settings, by the window's own buttons, by the
//! command palette, and by what the app shows by itself.

use super::window::{after, said, two};
use super::*;
use guesthouse_ui::{AppModel, TabId, UiAction};

/// Which page the window shows, of a model with no sheet open.
fn page(model: &AppModel) -> &str {
    assert!(!model.palette.open && !model.new_machine.open && !model.report.open);
    match () {
        () if model.settings.open => "Settings",
        () if model.shows_all_machines() => "All Machines",
        () => model.selected_machine.as_deref().unwrap_or("Welcome"),
    }
}

/// The app in All Machines, with `win11` the selected machine, and Settings over it if `settings`.
fn in_all_machines(settings: bool) -> Main {
    let mut main = test_main(two());
    after(&mut main, [UiAction::ShowAllMachines(true)]);
    after(&mut main, settings.then_some(UiAction::OpenSettings));
    main
}

/// `main`'s machines are now `machines`, as the service says them.
fn now_has(main: &mut Main, machines: Vec<Machine>) -> AppModel {
    let Ok(status) = main.seen.clone() else { panic!("the service answers") };
    main.take_status(Ok(crate::bridge::Status { machines, ..status }));
    view_model::build(main)
}

#[test]
fn all_machines_is_shown_and_left_by_its_button() {
    let mut main = test_main(two());
    assert_eq!(page(&view_model::build(&main)), "win11");
    assert_eq!(page(&after(&mut main, [UiAction::ShowAllMachines(true)])), "All Machines");
    assert_eq!(page(&after(&mut main, [UiAction::ShowAllMachines(false)])), "win11");
    // From Settings too, which closes either way.
    for (all, shown) in [(true, "All Machines"), (false, "win11")] {
        let model = after(&mut main, [UiAction::OpenSettings, UiAction::ShowAllMachines(all)]);
        assert_eq!(page(&model), shown);
    }
    let model = after(&mut main, [UiAction::ToggleMoreMenu, UiAction::ShowAllMachines(true)]);
    assert!(!model.more_menu_open);
}

#[test]
fn settings_over_all_machines_closes_to_it() {
    let mut main = in_all_machines(true);
    let model = view_model::build(&main);
    assert_eq!(page(&model), "Settings");
    assert!(model.all_machines, "it's still what is under Settings");
    assert_eq!(page(&after(&mut main, [UiAction::CloseModal])), "All Machines");
    // A sheet opened there closes to it as well.
    for sheet in [UiAction::OpenNewMachine, UiAction::OpenReport, UiAction::OpenPalette] {
        assert_eq!(page(&after(&mut main, [sheet, UiAction::CloseModal])), "All Machines");
    }
}

#[test]
fn a_machine_or_a_tab_leaves_all_machines_and_settings() {
    for settings in [false, true] {
        // The machine that's selected already has its page shown too.
        for name in ["win11", "ubuntu"] {
            let model = after(&mut in_all_machines(settings), [UiAction::SelectMachine(name.into())]);
            assert_eq!(page(&model), name);
            assert!(!model.all_machines);
        }
        let model = after(&mut in_all_machines(settings), [UiAction::SelectTab(TabId::Storage)]);
        assert_eq!((page(&model), model.active_tab), ("win11", TabId::Storage));
        assert!(!model.all_machines);
    }
}

#[test]
fn a_machine_just_made_is_shown_from_all_machines() {
    let made = |name: &str| Making { name: name.into(), lines: new_log(), ended: None, told: false };
    // One the list has already, and which is even the selected one.
    let mut main = in_all_machines(true);
    main.making = Some(made("win11"));
    main.update(Message::Created(None));
    assert_eq!(page(&view_model::build(&main)), "win11");
    // One the list has only after it's asked for again.
    let mut main = in_all_machines(false);
    main.making = Some(made("new"));
    main.update(Message::Created(None));
    let mut machines = two();
    machines.push(Machine { name: "new".into(), ..machine() });
    assert_eq!(page(&now_has(&mut main, machines)), "new");
}

#[test]
fn a_making_that_fails_is_told_wherever_the_window_is() {
    let reason = || "There isn't room for it on D:.".to_owned();
    let told = "new couldn't be made: There isn't room for it on D:.";
    let fails = |main: &mut Main| {
        main.making = Some(Making { name: "new".into(), lines: new_log(), ended: None, told: false });
        main.update(Message::Created(Some(reason())));
        view_model::build(main)
    };
    // The open sheet says it itself.
    let mut main = test_main(two());
    after(&mut main, [UiAction::OpenNewMachine]);
    let model = fails(&mut main);
    assert_eq!((said(&model), &model.new_machine.error), (None, &Some(reason())));
    // Closed, or with another sheet or page open since, it's a message, which stays until it's clicked.
    for since in [None, Some(UiAction::OpenReport), Some(UiAction::OpenSettings)] {
        let mut main = test_main(two());
        after(&mut main, [UiAction::OpenNewMachine, UiAction::CloseModal]);
        after(&mut main, since);
        let model = fails(&mut main);
        assert_eq!(said(&model), Some(told));
        assert!(model.toast.is_some_and(|toast| toast.is_error));
    }
}

#[test]
fn a_making_that_fails_under_the_palette_is_told_by_whatever_shows_next() {
    let run = |key: &str| UiAction::PaletteRunKey(key.into());
    // What's done with the palette, the message it leaves, and the reason on the sheet if that shows.
    for (next, told, on_sheet) in [
        (run("go:ubuntu"), Some("new couldn't be made: disk full"), None),
        (run("settings"), Some("new couldn't be made: disk full"), None),
        (run("new"), None, Some("disk full")),
        (UiAction::CloseModal, None, Some("disk full")),
    ] {
        let mut main = test_main(two());
        after(&mut main, [UiAction::OpenNewMachine]);
        main.making = Some(Making { name: "new".into(), lines: new_log(), ended: None, told: false });
        after(&mut main, [UiAction::OpenPalette]);
        main.update(Message::Created(Some("disk full".into())));
        assert_eq!(said(&view_model::build(&main)), None, "the palette is over it");
        let model = after(&mut main, [next]);
        let sheet = &model.new_machine;
        assert_eq!((said(&model), sheet.error.as_deref().filter(|_| sheet.open)), (told, on_sheet));
        // It's said once.
        let model = after(&mut main, [UiAction::DismissToast, UiAction::OpenNewMachine]);
        assert_eq!((said(&model), &model.new_machine.error), (None, &None));
    }
}

#[test]
fn new_machine_is_ready_to_fill_in_from_the_button_and_the_palette() {
    let palette = [UiAction::OpenPalette, UiAction::PaletteRunKey("new".into())];
    for ways in [vec![UiAction::OpenNewMachine], palette.to_vec()] {
        let mut main = test_main(two());
        // One that failed before, whose reason was read then.
        let ended = Some(Some("disk full".into()));
        main.making = Some(Making { name: "bad".into(), lines: new_log(), ended, told: true });
        let model = after(&mut main, ways);
        assert!(model.new_machine.open && !model.palette.open);
        assert_eq!(main.form.choice, Some(CHOICES[0]), "the system that looks chosen is");
        assert_eq!((model.new_machine.system_index, model.new_machine.is_linux), (0, true));
        assert!(model.new_machine.missing_lines.is_empty(), "{:?}", model.new_machine.missing_lines);
        assert_eq!(model.new_machine.error, None);
    }
}

#[test]
fn all_machines_stays_when_the_selected_machine_goes() {
    for settings in [false, true] {
        let mut main = in_all_machines(settings);
        now_has(&mut main, two());
        assert!(main.all_machines, "the same machines change nothing");
        let ubuntu = || two().into_iter().filter(|machine| machine.name == "ubuntu").collect::<Vec<_>>();
        let model = now_has(&mut main, ubuntu());
        assert_eq!(model.selected_machine.as_deref(), Some("ubuntu"));
        assert!(model.shows_all_machines());
        assert_eq!(page(&model), if settings { "Settings" } else { "All Machines" });
        // With none left there is nothing to list, and the first one to come has its own page shown.
        let model = now_has(&mut main, Vec::new());
        assert!(!model.shows_all_machines() && model.selected_machine.is_none());
        after(&mut main, settings.then_some(UiAction::CloseModal));
        assert_eq!(main.page, Page::Welcome);
        assert_eq!(page(&now_has(&mut main, ubuntu())), "ubuntu");
    }
    // On a machine's page, another machine's takes its place.
    let mut main = test_main(two());
    let left = two().into_iter().filter(|machine| machine.name == "ubuntu").collect();
    assert_eq!(page(&now_has(&mut main, left)), "ubuntu");
}

#[test]
fn a_palette_entry_shows_its_page_from_wherever_it_is_run() {
    let entries = [
        ("go:win11", "win11"),
        ("go:ubuntu", "ubuntu"),
        ("start:ubuntu", "ubuntu"),
        ("all", "All Machines"),
        ("settings", "Settings"),
    ];
    for (key, shown) in entries {
        for settings in [false, true] {
            // By a click on it, and by Enter with it highlighted. The window sends nothing else.
            let mut main = in_all_machines(settings);
            let model = after(&mut main, [UiAction::OpenPalette, UiAction::PaletteRunKey(key.into())]);
            assert_eq!((page(&model), said(&model)), (shown, None), "{key}");

            let mut main = in_all_machines(settings);
            after(&mut main, [UiAction::OpenPalette]);
            let at = main.palette_found().iter().position(|entry| entry.key == key).unwrap();
            after(&mut main, (0..at).map(|_| UiAction::PaletteMove(1)));
            let model = after(&mut main, [UiAction::PaletteRunSelected]);
            assert_eq!((page(&model), said(&model)), (shown, None), "{key}");
        }
    }
    // One that opens no page leaves the one under the palette.
    for (settings, shown) in [(false, "All Machines"), (true, "Settings")] {
        let mut main = in_all_machines(settings);
        let model = after(&mut main, [UiAction::OpenPalette, UiAction::PaletteRunKey("bar".into())]);
        assert_eq!(page(&model), shown);
        assert!(model.all_machines && !model.machine_bar);
    }
    // Settings from All Machines closes to it again.
    let mut main = in_all_machines(false);
    after(&mut main, [UiAction::OpenPalette, UiAction::PaletteRunKey("settings".into())]);
    assert_eq!(page(&after(&mut main, [UiAction::CloseModal])), "All Machines");
}

#[test]
fn an_entry_runs_once_and_only_with_the_palette_open() {
    let mut main = test_main(two());
    let run = |key: &str| UiAction::PaletteRunKey(key.into());
    after(&mut main, [UiAction::OpenPalette, run("bar")]);
    // The second press of a double click, and Enter with the palette closed.
    for again in [run("bar"), run("all"), run("settings"), UiAction::PaletteRunSelected] {
        let model = after(&mut main, [again]);
        assert!(!model.machine_bar);
        assert_eq!(page(&model), "win11");
    }
    // Closed over Settings, whatever was highlighted in it isn't run.
    after(&mut main, [UiAction::OpenSettings, UiAction::OpenPalette]);
    let at = main.palette_found().iter().position(|entry| entry.key == "bar").unwrap();
    main.palette.as_mut().unwrap().at = at;
    let model = after(&mut main, [UiAction::CloseModal, UiAction::PaletteRunSelected]);
    assert_eq!(page(&model), "Settings");
    assert!(!model.machine_bar);
}

#[test]
fn the_palette_is_given_all_that_it_finds() {
    let machines: Vec<Machine> =
        (0..20).map(|n| Machine { name: format!("machine-{n}"), ..machine() }).collect();
    let mut main = test_main(machines);
    let model = after(&mut main, [UiAction::OpenPalette]);
    assert_eq!(model.palette.entries.len(), main.palette_entries().len());
    assert!(model.palette.entries.len() > 20);
    // The highlight goes to the last of them, and no further.
    let last = model.palette.entries.len() - 1;
    let model = after(&mut main, (0..last + 5).map(|_| UiAction::PaletteMove(1)));
    assert_eq!(model.palette.selected, last);
}
