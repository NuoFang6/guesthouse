// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the window asks of the app for itself: the machine bar, the command palette, Settings and
//! the sheets over it, and the theme's own colors.

use std::path::Path;
use std::sync::Arc;

use guesthouse_ui::{CustomThemeColors, PaletteEntryVm, TabId, TextFieldId, ThemeFlavor, UiAction};

use super::{make_test_app, write_test_machine};
use crate::app::App;
use crate::app::message::AppMsg;
use crate::shell::native::MockShell;
use crate::shell::prefs::Prefs;

/// An app with a Windows and a Linux machine, its agent answering.
pub(super) fn two_machines(support: &Path) -> App {
    write_test_machine(support, "win", "Windows 11", "windows");
    write_test_machine(support, "work", "Work", "linux");
    let mut app = make_test_app(support, Arc::new(MockShell::new()));
    app.agent_connected = true;
    app
}

/// The app as its next start finds it.
fn started_again(support: &Path) -> App {
    make_test_app(support, Arc::new(MockShell::new()))
}

pub(super) fn send(app: &mut App, action: UiAction) {
    app.handle_message(AppMsg::Ui(action));
}

fn said(app: &App) -> Option<String> {
    app.build_model().toast.map(|toast| toast.message)
}

/// The entries of the palette opened now, with nothing typed.
fn entries(app: &mut App) -> Vec<PaletteEntryVm> {
    send(app, UiAction::OpenPalette);
    let entries = app.build_model().palette.entries;
    send(app, UiAction::CloseModal);
    entries
}

/// Opens the palette, types `query` and presses Enter on the first match, as the window sends it.
pub(super) fn enter(app: &mut App, query: &str) {
    send(app, UiAction::OpenPalette);
    send(app, UiAction::TextChanged { field: TextFieldId::PaletteSearch, value: query.into() });
    let model = app.build_model();
    let marked = &model.palette.entries[model.palette.selected];
    assert_eq!(marked.title, query);
    send(app, UiAction::PaletteRunSelected);
}

#[test]
fn the_machine_bar_is_on_until_turned_off_and_stays_off_after_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    assert!(app.build_model().machine_bar);
    send(&mut app, UiAction::ToggleMachineBar);
    assert!(!app.build_model().machine_bar);
    assert!(!started_again(tmp.path()).build_model().machine_bar);
    send(&mut app, UiAction::ToggleMachineBar);
    assert!(started_again(tmp.path()).build_model().machine_bar);
}

#[test]
fn turning_the_bar_over_says_only_what_the_window_cannot_show() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let hidden = Some("Bar hidden. Switch machines from the title bar.".to_owned());
    let on = Some("The bar is on. It shows on each machine's page.".to_owned());

    // On a machine's page the bar is seen to come back, and what was said of it goes.
    send(&mut app, UiAction::ToggleMachineBar);
    assert_eq!(said(&app), hidden);
    send(&mut app, UiAction::ToggleMachineBar);
    assert_eq!(said(&app), None);

    // Settings has the bar too.
    send(&mut app, UiAction::OpenSettings);
    send(&mut app, UiAction::ToggleMachineBar);
    assert_eq!(said(&app), hidden);
    send(&mut app, UiAction::ToggleMachineBar);
    assert_eq!(said(&app), None);

    // All Machines has none to see, and neither has what shows while the agent is away.
    let off = Some("The bar is off on each machine's page.".to_owned());
    send(&mut app, UiAction::ShowAllMachines(true));
    for connected in [true, false] {
        app.agent_connected = connected;
        app.all_machines = connected;
        send(&mut app, UiAction::ToggleMachineBar);
        assert_eq!(said(&app), off);
        send(&mut app, UiAction::ToggleMachineBar);
        assert_eq!(said(&app), on);
    }

    // What was said on All Machines goes too, once the bar is seen to come.
    app.agent_connected = true;
    send(&mut app, UiAction::ShowAllMachines(true));
    send(&mut app, UiAction::ToggleMachineBar);
    send(&mut app, UiAction::SelectMachine("win".into()));
    assert_eq!(said(&app), off);
    send(&mut app, UiAction::ToggleMachineBar);
    assert_eq!(said(&app), None);
}

#[test]
fn another_message_outlives_the_bar_coming_back() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::ToggleMachineBar);
    app.set_toast("Created machine", false);
    send(&mut app, UiAction::ToggleMachineBar);
    assert_eq!(said(&app).as_deref(), Some("Created machine"));
}

#[test]
fn a_preferences_file_from_before_the_bar_is_read_and_its_sidebar_left_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let file = Prefs::file_path(tmp.path());
    std::fs::write(
        &file,
        r#"{"theme": "light", "quit_behavior": "keep_running", "sidebar_open": false, "sidebar": {"width": 240}}"#,
    )
    .unwrap();
    let shell = MockShell::new();
    let prefs = Prefs::load(tmp.path(), &shell, true);
    assert!(prefs.machine_bar);
    assert_eq!(prefs.theme, crate::shell::prefs::AppThemeMode::Light);
    assert_eq!(prefs.quit_behavior, crate::shell::prefs::QuitBehavior::KeepRunning);

    prefs.save(tmp.path(), &shell, true);
    let kept = std::fs::read_to_string(&file).unwrap();
    assert!(!kept.contains("sidebar") && kept.contains(r#""machine_bar": true"#), "{kept}");
}

#[test]
fn the_palette_lists_the_tabs_the_title_bar_has() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    for id in ["win", "work"] {
        send(&mut app, UiAction::SelectMachine(id.into()));
        let tabs: Vec<String> = app.build_model().tabs().iter().map(|tab| tab.label().to_owned()).collect();
        let listed = entries(&mut app);
        let listed: Vec<String> = listed.into_iter().filter(|e| e.group == "Tabs").map(|e| e.title).collect();
        assert_eq!(listed, tabs);
        for tab in tabs {
            send(&mut app, UiAction::PaletteRunKey(format!("tab:{tab}")));
            assert_eq!(app.tab.label(), tab);
        }
    }
}

#[test]
fn the_palette_turns_the_bar_over_under_the_name_of_what_it_does() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    enter(&mut app, "Hide Machine Bar");
    assert!(!app.prefs.machine_bar && !app.palette_open);
    enter(&mut app, "Show Machine Bar");
    assert!(app.prefs.machine_bar);
}

#[test]
fn without_a_machine_the_palette_has_no_machine_pages_and_no_bar() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = make_test_app(tmp.path(), Arc::new(MockShell::new()));
    let keys: Vec<String> = entries(&mut app).into_iter().map(|entry| entry.key).collect();
    assert!(keys.iter().all(|key| key.starts_with("cmd:")), "{keys:?}");
    assert!(!keys.contains(&"cmd:machine-bar".to_owned()) && !keys.contains(&"cmd:all-machines".to_owned()));
}

#[test]
fn a_preset_fills_in_the_custom_theme_and_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    for (preset, colors) in
        [("light", CustomThemeColors::light_preset()), ("dark", CustomThemeColors::dark_preset())]
    {
        send(&mut app, UiAction::ApplyCustomThemePreset(preset.into()));
        for model in [app.build_model(), started_again(tmp.path()).build_model()] {
            assert_eq!(model.custom_theme, colors);
            assert_eq!(model.theme, ThemeFlavor::Custom);
        }
    }
    send(&mut app, UiAction::ApplyCustomThemePreset("sepia".into()));
    assert_eq!(app.build_model().custom_theme, CustomThemeColors::dark_preset());
}

#[test]
fn a_color_is_kept_once_it_is_one_and_never_half_typed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let was = app.build_model().custom_theme;
    let kept = |app: &App| {
        let now = app.build_model().custom_theme;
        assert_eq!(started_again(tmp.path()).build_model().custom_theme, now);
        now
    };
    let mut typed = |field, value: &str| {
        send(&mut app, UiAction::TextChanged { field, value: value.into() });
        kept(&app)
    };
    for half in ["", "#", "#ff8", "#ff880", "#ff88000", "orange", "#ff88gg"] {
        assert_eq!(typed(TextFieldId::CustomAccentColor, half), was, "{half}");
    }
    assert_eq!(typed(TextFieldId::CustomAccentColor, "#ff8800").accent, "#ff8800");
    assert_eq!(typed(TextFieldId::CustomBgColor, "#101010").bg, "#101010");
    assert_eq!(typed(TextFieldId::CustomSurfaceColor, "#202020").surface, "#202020");
    assert_eq!(typed(TextFieldId::CustomTextColor, "f0f0f0").text, "f0f0f0");
    // Deleting a digit again changes nothing that is kept.
    assert_eq!(typed(TextFieldId::CustomAccentColor, "#ff880").accent, "#ff8800");
}

#[test]
fn a_half_typed_color_from_an_older_app_becomes_the_theme_s_own_and_the_rest_stay() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        Prefs::file_path(tmp.path()),
        r##"{"theme": "custom", "custom_colors": {"bg": "#12", "surface": "#223344", "text": "", "accent": "#ff8800"}}"##,
    )
    .unwrap();
    let model = started_again(tmp.path()).build_model();
    let own = CustomThemeColors::default();
    assert_eq!(model.theme, ThemeFlavor::Custom);
    let colors = CustomThemeColors { surface: "#223344".into(), accent: "#ff8800".into(), ..own };
    assert_eq!(model.custom_theme, colors);
}

#[test]
fn choosing_a_machine_or_a_tab_leaves_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    for (choice, id, tab) in [
        (UiAction::SelectMachine("work".into()), "work", TabId::Overview),
        (UiAction::SelectTab(TabId::Storage), "work", TabId::Storage),
        (UiAction::PaletteRunKey("machine:win".into()), "win", TabId::Storage),
        (UiAction::PaletteRunKey("tab:Network".into()), "win", TabId::Network),
        (UiAction::AskDeleteMachine("win".into()), "win", TabId::Advanced),
    ] {
        send(&mut app, UiAction::OpenSettings);
        assert!(app.build_model().settings.open);
        send(&mut app, choice);
        let model = app.build_model();
        assert!(!model.settings.open);
        assert_eq!((model.selected_machine.as_deref(), model.active_tab), (Some(id), tab));
    }
}

#[test]
fn a_sheet_opens_over_settings_and_closes_before_it() {
    use guesthouse_ui::areas::dialogs::DialogsAction;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let run = |key: &str| UiAction::PaletteRunKey(key.into());
    for open in [
        UiAction::OpenPalette,
        UiAction::OpenNewMachine,
        UiAction::OpenReport,
        UiAction::Dialogs(DialogsAction::OpenAbout),
        UiAction::Dialogs(DialogsAction::OpenLog),
        UiAction::Dialogs(DialogsAction::OpenShortcuts),
        run("cmd:new"),
        run("cmd:about"),
    ] {
        send(&mut app, UiAction::OpenSettings);
        send(&mut app, open.clone());
        let over = |app: &App| {
            let model = app.build_model();
            model.palette.open
                || model.areas.new_machine.dialog.is_some()
                || model.areas.dialogs.open.is_some()
        };
        assert!(over(&app) && app.build_model().settings.open, "{open:?}");
        send(&mut app, UiAction::CloseModal);
        assert!(!over(&app) && app.build_model().settings.open, "{open:?}");
        send(&mut app, UiAction::CloseModal);
        assert!(!app.build_model().settings.open, "{open:?}");
    }
}

#[test]
fn a_machine_being_made_keeps_its_sheet_and_settings_under_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::OpenSettings);
    send(&mut app, UiAction::OpenNewMachine);
    app.areas.new_machine.creating = true;
    send(&mut app, UiAction::CloseModal);
    assert!(app.areas.new_machine.open && app.settings_open);
}

#[test]
fn enter_pressed_twice_runs_a_command_once() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    enter(&mut app, "App Log");
    let read = app.areas.dialogs.log_read;
    send(&mut app, UiAction::PaletteRunSelected);
    assert_eq!((read, app.areas.dialogs.log_read), (1, 1));
}

#[test]
fn the_keys_open_what_they_say_and_throw_nothing_away() {
    use guesthouse_ui::areas::dialogs::{DialogsAction, Key};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    let press = |app: &mut App| send(app, UiAction::Dialogs(DialogsAction::Key(Key::NewMachine)));
    send(&mut app, UiAction::OpenPalette);
    press(&mut app);
    assert!(app.areas.new_machine.open && !app.palette_open);
    app.areas.new_machine.name = "Half done".into();
    press(&mut app);
    assert_eq!(app.areas.new_machine.name, "Half done");

    send(&mut app, UiAction::CloseModal);
    send(&mut app, UiAction::OpenPalette);
    send(&mut app, UiAction::Dialogs(DialogsAction::Key(Key::MachineSettings)));
    assert!(app.settings_open && !app.palette_open);
}

#[test]
fn import_licenses_and_release_notes_are_answered() {
    use crate::app::updates::UpdateOffer;
    use guesthouse_ui::areas::dialogs::DialogsAction;
    let tmp = tempfile::tempdir().unwrap();
    let shell = Arc::new(MockShell::new());
    let mut app = make_test_app(tmp.path(), shell.clone());
    send(&mut app, UiAction::Dialogs(DialogsAction::Import));
    let asked = app.build_model().path_request.unwrap();
    assert_eq!(asked.title.as_deref(), Some("Import Machine (.guesthouse)"));

    send(&mut app, UiAction::OpenLicences);
    let page = "https://github.com/ruxnlabs/guesthouse/releases/tag/mac-v0.2.0";
    for notes in [None, Some("file:///Applications"), Some(page)] {
        let notes = notes.map(str::to_owned);
        let (version, url) = ("0.2.0".to_owned(), String::new());
        app.updates.available = Some(UpdateOffer { available: true, version, url, notes, sha256: None });
        send(&mut app, UiAction::OpenReleaseNotes);
    }
    let opened = shell.urls.lock().unwrap();
    assert_eq!(*opened, ["https://github.com/ruxnlabs/guesthouse/blob/main/THIRD-PARTY.md", page]);
}

#[test]
fn the_palette_s_mark_stops_at_both_ends_and_comes_straight_back() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = two_machines(tmp.path());
    send(&mut app, UiAction::OpenPalette);
    let marked = |app: &App| app.build_model().palette.selected;
    send(&mut app, UiAction::PaletteMove(-1));
    assert_eq!(marked(&app), 0);
    let last = app.build_model().palette.entries.len() - 1;
    for _ in 0..last + 5 {
        send(&mut app, UiAction::PaletteMove(1));
    }
    assert_eq!(marked(&app), last);
    send(&mut app, UiAction::PaletteMove(-1));
    assert_eq!(marked(&app), last - 1);
}
