//! Settings, a page with sheets over it, and what it changes of the window: the machine bar
//! and the custom theme.

use super::{act, app_with, machines};
use crate::app::{App, Message};
use crate::shell::prefs::{Look, look};
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::areas::dialogs::{DialogsAction, Key};
use guesthouse_ui::{AppModel, CustomThemeColors, TabId, TextFieldId, ThemeFlavor, UiAction};

#[test]
fn a_machine_or_a_tab_chosen_leaves_settings() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenSettings);
    let model = act(&mut app, UiAction::SelectMachine("ubuntu".into()));
    assert!(!model.settings.open);
    act(&mut app, UiAction::OpenSettings);
    let model = act(&mut app, UiAction::SelectTab(TabId::Storage));
    assert!(!model.settings.open);
    assert_eq!(model.shown_tab(), TabId::Storage);
}

/// Every sheet and question opens over Settings, and closing it leaves Settings to be closed next.
#[test]
fn a_sheet_over_settings_closes_first() {
    let scratch = Scratch::new();
    let over: [(&str, UiAction); 5] = [
        ("the palette", UiAction::OpenPalette),
        ("New Machine", UiAction::OpenNewMachine),
        ("Send Report", UiAction::OpenReport),
        ("About", UiAction::Dialogs(DialogsAction::OpenAbout)),
        ("the shortcuts", UiAction::Dialogs(DialogsAction::Key(Key::Shortcuts))),
    ];
    for (sheet, open) in over {
        let mut app = app_with(&scratch, machines(&scratch));
        act(&mut app, UiAction::OpenSettings);
        let shows = |model: &AppModel| {
            model.palette.open || model.areas.dialogs.open.is_some() || model.areas.new_machine.is_open()
        };
        let model = act(&mut app, open);
        assert!(shows(&model) && model.settings.open, "{sheet} opens over Settings");
        let model = act(&mut app, UiAction::CloseModal);
        assert!(!shows(&model) && model.settings.open, "{sheet} closes, and Settings stays");
        let model = act(&mut app, UiAction::CloseModal);
        assert!(!model.settings.open, "then Settings closes");
    }
}

#[test]
fn a_question_over_settings_closes_first() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenSettings);
    app.question = Some(crate::app::Question::ForceOff("w11".into()));
    let model = act(&mut app, UiAction::CloseModal);
    assert!(model.dialog.is_none() && model.settings.open);
    assert!(!act(&mut app, UiAction::CloseModal).settings.open);
}

/// The ··· menu's Delete, asked in the Machine card, which is on a machine's page.
#[test]
fn delete_asked_leaves_settings_for_the_card_that_asks() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenSettings);
    let model = act(&mut app, UiAction::AskDeleteMachine("w11".into()));
    assert!(!model.settings.open);
    assert_eq!(model.shown_tab(), TabId::Advanced);
}

#[test]
fn the_machine_bar_is_turned_over_and_remembered() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    assert!(crate::view_model::build(&app).machine_bar, "on until it is turned off");
    let model = act(&mut app, UiAction::ToggleMachineBar);
    assert!(!model.machine_bar);
    let said = model.toast.expect("what to do without it");
    assert_eq!(said.message, "Bar hidden. Switch machines from the title bar.");
    assert!(!said.is_error);
    // The next start has it as it was left.
    let mut again = app_with(&scratch, machines(&scratch));
    assert!(!crate::view_model::build(&again).machine_bar);
    // It comes back under the machine's page, where it is seen: nothing is said.
    let model = act(&mut again, UiAction::ToggleMachineBar);
    assert!(model.machine_bar && model.toast.is_none());
    assert!(crate::view_model::build(&app_with(&scratch, machines(&scratch))).machine_bar);
}

/// The bar comes and goes under Settings as under a machine's page; All Machines has none, so there
/// what was done to it is said.
#[test]
fn the_machine_bar_turned_over_where_it_is_not_seen_says_so() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let turn = |app: &mut App| {
        app.toast = None;
        let model = act(app, UiAction::ToggleMachineBar);
        (model.machine_bar, model.toast.map(|toast| toast.message))
    };
    let said = |words: &str| Some(words.to_owned());
    act(&mut app, UiAction::OpenSettings);
    assert_eq!(turn(&mut app), (false, said("Bar hidden. Switch machines from the title bar.")));
    assert_eq!(turn(&mut app), (true, None));
    act(&mut app, UiAction::ShowAllMachines(true));
    assert_eq!(turn(&mut app), (false, said("The bar is off on each machine's page.")));
    assert_eq!(turn(&mut app), (true, said("The bar is on. It shows on each machine's page.")));
    // With no machine there is no page the bar could be seen on.
    let none = Scratch::new();
    let mut empty = app_with(&none, Vec::new());
    act(&mut empty, UiAction::OpenSettings);
    assert_eq!(turn(&mut empty), (false, said("The bar is off on each machine's page.")));
    assert_eq!(turn(&mut empty), (true, said("The bar is on. It shows on each machine's page.")));
}

/// Off on All Machines, then on again on a machine's page before the words that it is off have gone.
#[test]
fn the_machine_bar_back_in_sight_takes_back_that_it_is_off() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::ShowAllMachines(true));
    act(&mut app, UiAction::ToggleMachineBar);
    assert!(act(&mut app, UiAction::SelectMachine("w11".into())).toast.is_some());
    assert_eq!(act(&mut app, UiAction::ToggleMachineBar).toast, None);
    // Words about something else stay.
    act(&mut app, UiAction::ToggleMachineBar);
    app.toast("Copied.");
    let model = act(&mut app, UiAction::ToggleMachineBar);
    assert_eq!(model.toast.map(|toast| toast.message).as_deref(), Some("Copied."));
}

/// The file keeps what it held, and an old sidebar's choice is not taken for the bar's.
#[test]
fn an_older_preferences_file_has_the_bar_on() {
    let scratch = Scratch::new();
    let app = app_with(&scratch, machines(&scratch));
    let older = serde_json::json!({ "sidebar": false, "tray": true });
    app.remember(older.as_object().cloned().unwrap());
    let mut next = app_with(&scratch, machines(&scratch));
    assert!(crate::view_model::build(&next).machine_bar);
    act(&mut next, UiAction::ToggleMachineBar);
    assert_eq!(next.prefs().get("tray"), Some(&true.into()));
    assert_eq!(next.prefs().get("machine_bar"), Some(&false.into()));
}

/// The look the next start would have.
fn saved(app: &App) -> Look {
    look(&app.prefs())
}

fn type_background(app: &mut App, value: &str) -> AppModel {
    act(app, UiAction::TextChanged { field: TextFieldId::CustomBgColor, value: value.to_owned() })
}

#[test]
fn a_preset_is_worn_and_remembered() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    for (id, colors) in
        [("light", CustomThemeColors::light_preset()), ("dark", CustomThemeColors::dark_preset())]
    {
        let model = act(&mut app, UiAction::ApplyCustomThemePreset(id.into()));
        assert_eq!((model.theme, &model.custom_theme), (ThemeFlavor::Custom, &colors), "{id}");
        assert_eq!((saved(&app).theme, saved(&app).custom), (ThemeFlavor::Custom, colors), "{id}");
    }
}

#[test]
fn a_color_is_worn_and_remembered_once_it_is_one() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::ApplyCustomThemePreset("light".into()));
    let model = type_background(&mut app, "#102030");
    assert_eq!((model.theme, model.custom_theme.bg.as_str()), (ThemeFlavor::Custom, "#102030"));
    assert_eq!(saved(&app).custom.bg, "#102030");
    // Half typed, the field keeps what is in it and the file what was good.
    let model = type_background(&mut app, "#1020");
    assert_eq!(model.custom_theme.bg, "#1020");
    let read = serde_json::to_string(&app.prefs()).unwrap();
    assert!(read.contains("#102030") && !read.contains("\"#1020\""), "{read}");
    // Another choice made meanwhile saves no half of it either.
    act(&mut app, UiAction::SetAccent(guesthouse_ui::AccentColor::Mauve));
    let accent = "#ff8800".to_owned();
    act(&mut app, UiAction::TextChanged { field: TextFieldId::CustomAccentColor, value: accent.clone() });
    let kept = CustomThemeColors { bg: "#102030".into(), accent, ..CustomThemeColors::light_preset() };
    assert_eq!(saved(&app).custom, kept);
    // The next start wears the last good ones.
    assert_eq!(crate::view_model::build(&app_with(&scratch, machines(&scratch))).custom_theme, kept);
}

/// The window draws the last good color itself while one is typed; a window opened later never saw it.
#[test]
fn a_color_left_half_typed_goes_back_to_what_it_was() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenSettings);
    act(&mut app, UiAction::ApplyCustomThemePreset("light".into()));
    let bg = CustomThemeColors::light_preset().bg;
    type_background(&mut app, "#e");
    let model = act(&mut app, UiAction::CloseModal);
    assert!(!model.settings.open);
    assert_eq!(model.custom_theme.bg, bg);
    type_background(&mut app, "#e");
    app.update(Message::WindowClosed);
    assert_eq!(crate::view_model::build(&app).custom_theme.bg, bg);
}
