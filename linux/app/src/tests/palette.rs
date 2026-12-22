//! The command palette: what it lists, the page each entry turns to, and what running one does.

use super::{act, app_with, machines};
use crate::app::{App, Question};
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::areas::dialogs::DialogsAction;
use guesthouse_ui::{AppModel, PaletteEntryVm, TabId, TextFieldId, UiAction};

fn entry<'a>(model: &'a AppModel, title: &str) -> &'a PaletteEntryVm {
    let found = model.palette.entries.iter().find(|entry| entry.title == title);
    found.unwrap_or_else(|| panic!("no {title} in the palette"))
}

/// Marks the entry named `title`, as the arrow keys do.
fn mark(app: &mut App, title: &str) {
    let model = crate::view_model::build(app);
    let at = model.palette.entries.iter().position(|entry| entry.title == title).expect(title);
    act(app, UiAction::PaletteMove(at as i32 - model.palette.selected as i32));
}

/// Runs the entry named `title`: marked with the arrow keys and Enter, or with a click by its key.
fn run(app: &mut App, title: &str, click: bool) -> AppModel {
    let model = act(app, UiAction::OpenPalette);
    if click {
        let key = entry(&model, title).key.clone();
        return act(app, UiAction::PaletteRunKey(key));
    }
    mark(app, title);
    act(app, UiAction::PaletteRunSelected)
}

/// An entry that opens a page turns to it from a machine's page, All Machines and Settings over
/// either, and any other leaves what shows as it is; the palette closes with both.
#[test]
fn an_entry_turns_to_its_page_from_whatever_shows() {
    // What shows after: All Machines, Settings and the chosen machine. None stays as it was.
    type After = (Option<bool>, Option<bool>, &'static str);
    let entries: [(&str, After); 7] = [
        ("Windows 11", (Some(false), Some(false), "w11")),
        ("Ubuntu", (Some(false), Some(false), "ubuntu")),
        ("All Machines", (Some(true), Some(false), "w11")),
        ("Settings", (None, Some(true), "w11")),
        ("New Machine", (None, None, "w11")),
        ("Check for Updates", (None, None, "w11")),
        ("Hide Machine Bar", (None, None, "w11")),
    ];
    for (title, (all_after, settings_after, chosen)) in entries {
        for (all, settings) in [(false, false), (true, false), (false, true), (true, true)] {
            for click in [false, true] {
                let scratch = Scratch::new();
                let mut app = app_with(&scratch, machines(&scratch));
                act(&mut app, UiAction::ShowAllMachines(all));
                if settings {
                    act(&mut app, UiAction::OpenSettings);
                }
                let model = run(&mut app, title, click);
                let from = format!("{title} from {:?}, click {click}", (all, settings));
                assert_eq!(model.all_machines, all_after.unwrap_or(all), "{from}");
                assert_eq!(model.settings.open, settings_after.unwrap_or(settings), "{from}");
                assert_eq!(model.selected_machine.as_deref(), Some(chosen), "{from}");
                assert!(!model.palette.open, "{from}");
            }
        }
    }
}

#[test]
fn a_closed_palette_runs_nothing() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::SelectMachine("ubuntu".into()));
    act(&mut app, UiAction::SelectTab(TabId::Storage));
    act(&mut app, UiAction::PaletteRunSelected);
    // Nor does one that was open: its mark goes with it.
    act(&mut app, UiAction::OpenPalette);
    act(&mut app, UiAction::CloseModal);
    let model = act(&mut app, UiAction::PaletteRunSelected);
    assert_eq!((model.selected_machine.as_deref(), model.shown_tab()), (Some("ubuntu"), TabId::Storage));
    assert!(app.jobs.whats().is_empty(), "{:?}", app.jobs.whats());
}

#[test]
fn with_no_machine_there_is_no_page_of_them_to_open() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, Vec::new());
    let model = act(&mut app, UiAction::OpenPalette);
    let titles: Vec<&str> = model.palette.entries.iter().map(|entry| entry.title.as_str()).collect();
    assert_eq!(titles, ["New Machine", "Settings", "Check for Updates"]);
    let model =
        act(&mut app, UiAction::TextChanged { field: TextFieldId::PaletteSearch, value: "sett".into() });
    assert_eq!(model.palette.entries.len(), 1);
    assert!(act(&mut app, UiAction::PaletteRunSelected).settings.open);
}

#[test]
fn the_machine_bar_is_turned_over_from_the_palette() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = run(&mut app, "Hide Machine Bar", false);
    assert!(!model.machine_bar && !model.palette.open);
    assert_eq!(model.toast.unwrap().message, "Bar hidden. Switch machines from the title bar.");
    let model = run(&mut app, "Show Machine Bar", false);
    assert!(model.machine_bar && model.toast.is_none(), "back, and no longer said to be hidden");
}

/// Unseen under the question, its first command would run with Enter.
#[test]
fn it_does_not_open_under_a_question() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let question = Some(Question::ForceOff("w11".into()));
    app.question = question.clone();
    let model = act(&mut app, UiAction::OpenPalette);
    act(&mut app, UiAction::PaletteRunSelected);
    assert!(!model.palette.open && app.question == question && app.jobs.whats().is_empty());
    act(&mut app, UiAction::CancelDialog);
    assert!(act(&mut app, UiAction::OpenPalette).palette.open);
}

#[test]
fn settings_waits_while_a_sheet_would_hide_it() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenNewMachine);
    let model = act(&mut app, UiAction::OpenPalette);
    let off: Vec<&PaletteEntryVm> = model.palette.entries.iter().filter(|entry| !entry.enabled).collect();
    assert!(off.iter().any(|entry| entry.title == "Settings"), "{off:?}");
    mark(&mut app, "Settings");
    let model = act(&mut app, UiAction::PaletteRunSelected);
    assert!(!model.settings.open && model.areas.new_machine.is_open());
    act(&mut app, UiAction::CloseModal);
    act(&mut app, UiAction::CloseModal);
    assert!(run(&mut app, "Settings", false).settings.open);
}

/// Each lies over the next, as the window draws them: Escape on the palette keeps a half filled-in New
/// Machine.
#[test]
fn one_thing_closes_at_a_time_from_the_top() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::OpenSettings);
    act(&mut app, UiAction::Dialogs(DialogsAction::OpenAbout));
    act(&mut app, UiAction::OpenNewMachine);
    act(&mut app, UiAction::OpenPalette);
    app.question = Some(Question::ForceOff("w11".into()));
    let open = |model: &AppModel| {
        [
            model.dialog.is_some(),
            model.palette.open,
            model.areas.new_machine.is_open(),
            model.areas.dialogs.open.is_some(),
            model.settings.open,
        ]
    };
    assert_eq!(open(&crate::view_model::build(&app)), [true; 5]);
    for closed in 1..=5 {
        let model = act(&mut app, UiAction::CloseModal);
        let expected: Vec<bool> = (0..5).map(|n| n >= closed).collect();
        assert_eq!(open(&model).to_vec(), expected);
    }
}
