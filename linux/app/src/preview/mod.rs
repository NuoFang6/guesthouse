//! Made-up machines in place of the store's, for looking at the window in each state without a VM, a
//! store or a task. Only a build with the `preview` feature has it, and only when asked:
//!
//! ```sh
//! GUESTHOUSE_APP_PREVIEW=running GUESTHOUSE_APP_THEME=light GUESTHOUSE_APP_SECTION=Display \
//!     cargo run -p guesthouse-app --features preview
//! ```
//!
//! The variables are the Windows app's: `GUESTHOUSE_APP_PREVIEW` names a stage (`STAGES`),
//! `GUESTHOUSE_APP_THEME` is `dark`, `light`, `custom` or `system`, `GUESTHOUSE_APP_SECTION` the tab
//! (`Overview`, `Hardware`, `Display`, `Storage`, `Network`, `Sharing`, `Apps`, `Advanced`), and
//! `GUESTHOUSE_APP_BACKDROP` `frosted`, `subtle` or `solid`, and `GUESTHOUSE_APP_MACHINE` the
//! machine shown (`w11`, `ubuntu`, `plain`).
//!
//! The model is the app's own: the controller's state is set up as a stage says and built by
//! `view_model::build`, and what is pressed goes to the controller as in the app. Its jobs are held
//! and never run, and it lives in a scratch folder, so nothing reads or changes the store, starts a
//! task or opens a screen. Each area adds its own stages in `preview/AREA.rs`.

mod devices;
mod dialogs;
mod display;
mod network;
mod new_machine;
mod storage;

use crate::app::{App, Message, Start};
use guesthouse_app_core::machine::{Kind, Machine};
use guesthouse_app_core::tasks::{State, Status};
use guesthouse_app_core::testing::{Scratch, scratch_context};
use guesthouse_ui::areas::placement::{CardId, tab_of};
use guesthouse_ui::{BackdropMode, TabId, ThemeFlavor, UiAction, WindowLaunch, run_window};
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

const PREVIEW: &str = "GUESTHOUSE_APP_PREVIEW";
const THEME: &str = "GUESTHOUSE_APP_THEME";
const SECTION: &str = "GUESTHOUSE_APP_SECTION";
const BACKDROP: &str = "GUESTHOUSE_APP_BACKDROP";
const MACHINE: &str = "GUESTHOUSE_APP_MACHINE";

/// The tab a card is on, for a stage that shows that card.
pub fn on(card: CardId) -> TabId {
    tab_of(card).unwrap_or_default()
}

/// A stage: its name, and what it does to an app that has the three made-up machines.
pub type Stage = (&'static str, fn(&mut App));

/// The shell's stages, then each area's.
fn stages() -> Vec<Stage> {
    let mut all: Vec<Stage> = vec![
        ("home", |_| {}),
        ("running", |app| set_state(app, "w11", State::Running)),
        ("starting", |app| set_state(app, "w11", State::Starting)),
        ("failed", |app| {
            let status = &mut app.entry_mut("w11").expect("w11").status;
            status.error = "The VM stopped before Windows started: QEMU said the card is in use.".into();
        }),
        ("empty", |app| app.machines.clear()),
        ("no-bar", |app| app.machine_bar = false),
        ("all-machines", |app| app.all_machines = true),
        ("settings", |app| app.settings_open = true),
        ("settings-custom", |app| {
            app.settings_open = true;
            app.look.theme = ThemeFlavor::Custom;
        }),
        ("settings-palette", |app| {
            app.settings_open = true;
            app.palette = Some(Default::default());
        }),
        ("palette", |app| app.palette = Some(Default::default())),
        ("newer", |app| {
            app.updates.newer = Some("9.9".into());
            app.news = Some(crate::app::updates::offer("9.9"));
        }),
    ];
    all.extend_from_slice(display::STAGES);
    all.extend_from_slice(storage::STAGES);
    all.extend_from_slice(network::STAGES);
    all.extend_from_slice(devices::STAGES);
    all.extend_from_slice(new_machine::STAGES);
    all.extend_from_slice(dialogs::STAGES);
    all.push(("everything", everything));
    all.push(("everything-off", everything_off));
    all.push(("everything-all-running", |app| {
        everything(app);
        set_state(app, "ubuntu", State::Running);
        set_state(app, "plain", State::Running);
    }));
    all
}

/// Every area's made-up facts for the Windows machine, running: each tab as it would look.
fn everything(app: &mut App) {
    everything_off(app);
    for name in ["storage-running", "display-running", "devices-running", "network-card-share"] {
        run_stage(app, name);
    }
    app.areas.display.custom = None;
    app.areas.display.refused = None;
    app.areas.display.explained = None;
}

/// The same, off.
fn everything_off(app: &mut App) {
    for name in ["storage", "display", "display-gpu", "devices-overview", "network"] {
        run_stage(app, name);
    }
    app.areas.devices.explained = None;
    app.areas.display.explained = None;
}

fn run_stage(app: &mut App, name: &str) {
    let tab = app.tab;
    if let Some((_, stage)) = stages().into_iter().find(|(found, _)| *found == name) {
        stage(app);
    }
    app.tab = tab;
}

pub fn machines() -> Vec<Machine> {
    let made = |id: &str, name: &str, kind: Kind| {
        let mut machine = Machine::new(id, name, &format!("{id}.qcow2"), &format!("{id}.vars"));
        machine.kind = kind;
        machine
    };
    vec![
        made("w11", "Windows 11", Kind::Windows),
        made("ubuntu", "Ubuntu", Kind::Linux),
        made("plain", "FreeBSD", Kind::Plain),
    ]
}

fn set_state(app: &mut App, id: &str, state: State) {
    if let Some(entry) = app.entry_mut(id) {
        entry.status = Status { state, slot: Some(1), ..Status::default() };
        // Made-up figures, so Overview's card for them shows.
        entry.taking = (state == State::Running).then_some(guesthouse_app_core::machine_use::Use {
            cpu_percent: Some(37),
            memory_bytes: Some(11 << 30),
            read_per_second: Some(42_300_000),
            written_per_second: Some(6_100_000),
        });
        // And something this PC got since its start, so the notice shows.
        let then = guesthouse_app_core::started_on::StartedOn { app: "0.19.1".into(), ..Default::default() };
        let now = guesthouse_app_core::started_on::StartedOn {
            app: guesthouse_app_core::updates::VERSION.into(),
            ..Default::default()
        };
        entry.waiting = guesthouse_app_core::started_on::said(&then, &now)
            .filter(|_| state == State::Running && entry.machine.has_gpu());
    }
}

/// Runs the preview window if `GUESTHOUSE_APP_PREVIEW` is set; `None` if it isn't.
pub fn run_if_asked() -> Option<ExitCode> {
    let name = std::env::var(PREVIEW).ok()?;
    let Some((_, stage)) = stages().into_iter().find(|(stage, _)| *stage == name) else {
        let names: Vec<_> = stages().into_iter().map(|(stage, _)| stage).collect();
        eprintln!("No preview stage {name}. There are: {names:?}");
        return Some(ExitCode::from(2));
    };
    if let Err(why) = guesthouse_ui::check_window() {
        eprintln!("The window can't open here: {why}");
        return Some(ExitCode::FAILURE);
    }
    let scratch = Scratch::new();
    let context = Arc::new(scratch_context(&scratch));
    let mut app = App::new(Start {
        context,
        jobs: crate::app::Jobs::held(),
        at_login: false,
        look_only: true,
        machine: None,
        started_over: false,
        main: None,
        shown: Arc::default(),
    });
    app.update(Message::Loaded(machines(), Vec::new()));
    // Made up as the machines' own figures are, so Overview's memory card shows.
    app.ram = Some((64 << 30, 41 << 30));
    app.update(Message::WindowOpened);
    if let Some(theme) = std::env::var(THEME).ok().and_then(|theme| ThemeFlavor::from_id(&theme)) {
        app.look.theme = theme;
    }
    if let Ok(backdrop) = std::env::var(BACKDROP) {
        let all = [BackdropMode::FrostedGlass, BackdropMode::Subtle, BackdropMode::Solid];
        let named = |mode: &BackdropMode| mode.label().to_lowercase().starts_with(&backdrop);
        app.look.backdrop = all.into_iter().find(named).unwrap_or(app.look.backdrop);
    }
    if let Ok(section) = std::env::var(SECTION) {
        app.tab = crate::view_model::tabs()
            .into_iter()
            .find(|tab| tab.label() == section)
            .unwrap_or(TabId::Overview);
    }
    stage(&mut app);
    if let Ok(id) = std::env::var(MACHINE) {
        app.selected = Some(id);
    }
    let initial = crate::view_model::build(&app);
    let app = Arc::new(Mutex::new(app));
    let (models, updates) = mpsc::channel();
    let on_action = Arc::new(move |action: UiAction| {
        match &action {
            // A secret typed is never written in the log.
            UiAction::TextChanged { field, .. } if guesthouse_ui::areas::is_secret(*field) => {
                eprintln!("action: TextChanged {{ field: {field:?}, value: hidden }}")
            }
            _ => eprintln!("action: {action:?}"),
        }
        if let Ok(mut app) = app.lock() {
            app.update(Message::Ui(action));
            let _ = models.send(crate::view_model::build(&app));
        }
    });
    run_window(WindowLaunch { initial, updates, on_action, initial_window: None, on_window_bounds: None });
    drop(scratch);
    Some(ExitCode::SUCCESS)
}

/// Whether every stage builds a model: the preview's own check, run with the model tests.
#[cfg(test)]
mod tests {
    #[test]
    fn every_stage_builds() {
        for (name, stage) in super::stages() {
            let scratch = super::Scratch::new();
            let mut app = crate::tests::app_with(&scratch, crate::tests::machines(&scratch));
            stage(&mut app);
            let model = crate::view_model::build(&app);
            assert!(model.areas_only, "{name}");
        }
    }
}
