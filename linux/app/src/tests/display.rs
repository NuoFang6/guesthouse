//! The Display area: its rows from the machine's file and the area's facts, and each change from the
//! window to the file again.

use super::{act, app_with, machines, run_jobs};
use crate::actions::display::facts::{DisplayFacts, WindowsCards};
use crate::app::{App, Message};
use guesthouse_app_core::card_choice::CardChoice;
use guesthouse_app_core::display::{ScreenHdr, read_state, write_state};
use guesthouse_app_core::gpu_maker::GpuMaker;
use guesthouse_app_core::machine::{Kind, Machine, load};
use guesthouse_app_core::tasks::State;
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::areas::display::{
    DisplayAction, DisplayArea, DisplayChoice, DisplayField, DisplayRow, DisplaySwitch,
};
use guesthouse_ui::{TabId, TextFieldId, UiAction};

fn area(app: &App, n: usize) -> DisplayArea {
    crate::view_model::build(app).machines[n].areas.display.clone()
}

fn switch_of(rows: &[DisplayRow], key: DisplaySwitch) -> Option<(bool, bool, String)> {
    rows.iter().find_map(|row| match row {
        DisplayRow::Switch(vm) if vm.key == key => Some((vm.on, vm.can_edit, vm.subtitle.clone())),
        _ => None,
    })
}

fn display(action: DisplayAction) -> UiAction {
    UiAction::Display(action)
}

#[test]
fn a_windows_machine_has_the_screen_size_row_with_its_size() {
    let scratch = Scratch::new();
    let app = app_with(&scratch, machines(&scratch));
    let model = crate::view_model::build(&app);
    let screen = model.machines[0].areas.display.screen.clone().expect("the row");
    assert_eq!(screen.sizes, ["1920x1080", "2560x1440", "3840x2160"]);
    assert_eq!(screen.sizes[screen.chosen], app.entry("w11").unwrap().machine.screen);
    assert!(screen.can_edit);
    assert_eq!(model.machines[1].areas.display.screen, None);
}

#[test]
fn macos_display_modes_need_a_capable_part_and_a_stopped_machine() {
    let scratch = Scratch::new();
    let mut mac = plain_linux(&scratch);
    mac.opencore = scratch.path("opencore.qcow2").display().to_string();
    let mut app = app_with(&scratch, vec![mac]);
    let mut facts = DisplayFacts::unknown("plain");
    app.areas.display.facts = Some(facts.clone());
    assert!(area(&app, 0).screen.is_none() && area(&app, 0).rate.is_none());
    act(&mut app, display(DisplayAction::ChooseRate(2)));
    act(&mut app, display(DisplayAction::ChooseScreenSize(2)));
    assert!(app.jobs.whats().is_empty());
    facts.macos_display_modes = true;
    app.areas.display.facts = Some(facts);
    let shown = area(&app, 0);
    assert!(shown.screen.unwrap().can_edit);
    assert!(shown.display_rows.is_empty());
    let rate = shown.rate.unwrap();
    assert!(rate.can_edit);
    assert_eq!(rate.chosen, 0);
    assert_eq!(rate.labels, ["60 Hz", "90 Hz", "120 Hz", "144 Hz"]);
    assert!(!rate.info.contains("Windows"));
    assert_eq!(
        area(&app, 0).screen.unwrap().sizes,
        ["1920x1080 · up to 144 Hz", "2560x1440 · up to 120 Hz", "3840x2160 · 60 Hz"]
    );
    act(&mut app, display(DisplayAction::ChooseRate(3)));
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "plain").unwrap().screen_refresh_hz(), 144);
    act(&mut app, display(DisplayAction::ChooseScreenSize(1)));
    run_jobs(&mut app);
    let rate = area(&app, 0).rate.unwrap();
    assert_eq!(rate.labels, ["60 Hz", "90 Hz", "120 Hz"]);
    assert_eq!(rate.chosen, 2);
    assert_eq!(load(&app.context, "plain").unwrap().macos_refresh_hz, Some(120));
    act(&mut app, display(DisplayAction::ChooseScreenSize(2)));
    run_jobs(&mut app);
    let rate = area(&app, 0).rate.unwrap();
    assert_eq!(rate.labels, ["60 Hz"]);
    assert_eq!(rate.chosen, 0);
    assert!(!rate.can_edit && rate.custom.is_none());
    assert_eq!(load(&app.context, "plain").unwrap().macos_refresh_hz, Some(60));
    assert!(crate::view_model::build(&app).machines[0].graphics_detail.contains("3840x2160, 60 Hz"));
    // Even a queued action from the previous size or a Windows custom field cannot bypass the list.
    act(&mut app, display(DisplayAction::ChooseRate(2)));
    act(&mut app, display(DisplayAction::ChooseRate(6)));
    app.areas.display.custom = Some(("plain".to_owned(), "100".to_owned()));
    act(&mut app, display(DisplayAction::ApplyCustomRate));
    assert!(app.jobs.whats().is_empty());
    assert!(area(&app, 0).rate.unwrap().custom.is_none());
    for (state, busy) in [(State::Running, false), (State::Off, true)] {
        let status = &mut app.entry_mut("plain").unwrap().status;
        status.state = state;
        status.busy = busy;
        assert!(!area(&app, 0).screen.unwrap().can_edit);
        assert!(!area(&app, 0).rate.unwrap().can_edit);
        act(&mut app, display(DisplayAction::ChooseRate(0)));
        act(&mut app, display(DisplayAction::ChooseScreenSize(0)));
        assert!(app.jobs.whats().is_empty());
    }
}

#[test]
fn choosing_a_size_saves_it_to_the_machine_s_file() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, display(DisplayAction::ChooseScreenSize(2)));
    assert_eq!(app.jobs.whats(), ["screen size w11"]);
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "w11").unwrap().screen, "3840x2160");
    let model = crate::view_model::build(&app);
    assert_eq!(model.machines[0].areas.display.screen.as_ref().unwrap().chosen, 2);
}

#[test]
fn the_size_cannot_change_while_a_task_runs() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.entry_mut("w11").unwrap().status.busy = true;
    let model = crate::view_model::build(&app);
    assert!(!model.machines[0].areas.display.screen.as_ref().unwrap().can_edit);
}

#[test]
fn a_screen_change_forgets_what_was_said_of_the_old_screen() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let machine = app.entry("w11").unwrap().machine.clone();
    let mut state = read_state(&app.context, &machine);
    state.note = "Windows could not take 3840x2160.".into();
    write_state(&app.context, &machine, &state).unwrap();
    act(&mut app, display(DisplayAction::ChooseScreenSize(1)));
    run_jobs(&mut app);
    assert_eq!(read_state(&app.context, &machine).note, "");
}

#[test]
fn a_named_rate_is_saved_and_custom_opens_a_field_that_checks_the_rate() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let rate = area(&app, 0).rate.expect("the rate row");
    assert_eq!(rate.labels.last().map(String::as_str), Some("Custom"));
    assert_eq!(rate.custom, None);
    act(&mut app, display(DisplayAction::ChooseRate(2)));
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "w11").unwrap().refresh_hz, 120);
    let model = act(&mut app, display(DisplayAction::ChooseRate(6)));
    let rate = model.machines[0].areas.display.rate.clone().unwrap();
    assert_eq!((rate.chosen, rate.custom.as_deref()), (6, Some("120")));
    assert!(rate.note.unwrap().starts_with("From 30 to 360 Hz"));
    let typed = |value: &str| UiAction::TextChanged {
        field: TextFieldId::Display(DisplayField::CustomRate),
        value: value.into(),
    };
    act(&mut app, typed("999"));
    let model = act(&mut app, display(DisplayAction::ApplyCustomRate));
    let rate = model.machines[0].areas.display.rate.clone().unwrap();
    assert!(rate.note_is_error, "{:?}", rate.note);
    assert!(app.jobs.whats().is_empty());
    act(&mut app, typed("75"));
    act(&mut app, display(DisplayAction::ApplyCustomRate));
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "w11").unwrap().refresh_hz, 75);
    let rate = area(&app, 0).rate.unwrap();
    assert_eq!((rate.chosen, rate.custom.as_deref(), rate.note_is_error), (6, Some("75"), false));
}

#[test]
fn hdr_says_why_windows_stays_in_sdr_on_this_desktop() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let (on, _, said) = switch_of(&area(&app, 0).display_rows, DisplaySwitch::Hdr).unwrap();
    assert!(!on);
    assert_eq!(said, "At the next start, or at once if it's running");
    let mut facts = DisplayFacts::unknown("w11");
    facts.hdr = ScreenHdr::Cannot;
    app.areas.display.facts = Some(facts);
    let (_, _, said) = switch_of(&area(&app, 0).display_rows, DisplaySwitch::Hdr).unwrap();
    assert_eq!(said, "This screen can't show HDR, so Windows stays in SDR.");
    act(&mut app, display(DisplayAction::Toggle(DisplaySwitch::Hdr)));
    run_jobs(&mut app);
    assert!(load(&app.context, "w11").unwrap().hdr);
}

#[test]
fn the_display_tab_reads_the_facts_and_asks_about_hdr() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::SelectTab(TabId::Storage));
    app.update(Message::Tick);
    assert!(!app.jobs.whats().iter().any(|what| what.starts_with("display facts")));
    app.jobs.take();
    act(&mut app, UiAction::SelectTab(TabId::Display));
    app.update(Message::Tick);
    let whats = app.jobs.whats();
    assert!(whats.contains(&"display facts w11".to_owned()), "{whats:?}");
    assert!(whats.contains(&"probe hdr".to_owned()), "{whats:?}");
    run_jobs(&mut app);
    // A build from source has no driver to put in Windows.
    let driver = area(&app, 0).display_rows.into_iter().find_map(|row| match row {
        DisplayRow::Note(vm) if vm.id == "display-driver" => Some(vm),
        _ => None,
    });
    let driver = driver.expect("the driver row once the facts are read");
    assert_eq!(driver.subtitle, "Not in this build, so Windows stays on its basic display");
    assert!(driver.buttons.is_empty());
}

#[test]
fn the_viewer_switches_save_and_say_the_screen_s_keys() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let viewer = area(&app, 1).viewer.expect("every machine has the viewer card");
    let hides = app.entry("w11").unwrap().machine.bar_hides();
    let (_, _, said) = switch_of(&viewer.rows, DisplaySwitch::Overlay).unwrap();
    assert_eq!(said, "Ctrl+Alt+P turns it on and off");
    let (_, _, said) = switch_of(&viewer.rows, DisplaySwitch::Fullscreen).unwrap();
    assert_eq!(said, "Ctrl+Alt+Return leaves it");
    act(&mut app, display(DisplayAction::Toggle(DisplaySwitch::Overlay)));
    act(&mut app, display(DisplayAction::Toggle(DisplaySwitch::HideBar)));
    run_jobs(&mut app);
    let machine = load(&app.context, "w11").unwrap();
    assert!(machine.overlay);
    assert_eq!(machine.bar_hides(), !hides);
}

#[test]
fn an_nvidia_windows_machine_has_dlss_and_the_memory_clock_on_advanced() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let graphics = area(&app, 0).graphics.unwrap();
    assert!(switch_of(&graphics.rows, DisplaySwitch::Dlss).is_some());
    assert!(switch_of(&graphics.rows, DisplaySwitch::WindowSpeed).is_some());
    let ubuntu = area(&app, 1).graphics.unwrap();
    assert!(switch_of(&ubuntu.rows, DisplaySwitch::Dlss).is_none());
    assert!(switch_of(&ubuntu.rows, DisplaySwitch::DirectFrames).is_some());
    act(&mut app, display(DisplayAction::Toggle(DisplaySwitch::Dlss)));
    act(&mut app, display(DisplayAction::Toggle(DisplaySwitch::StreamClocks)));
    run_jobs(&mut app);
    let machine = load(&app.context, "w11").unwrap();
    assert!(!machine.nvapi_wrapper());
    assert!(!machine.stream_clocks());
}

fn plain_linux(scratch: &Scratch) -> Machine {
    let file = |name: &str| scratch.path(name).to_string_lossy().into_owned();
    let mut machine = Machine::new("plain", "Fedora", &file("disks/plain.qcow2"), &file("disks/plain.vars"));
    machine.kind = Kind::Plain;
    machine
}

#[test]
fn a_plain_machine_s_gpu_is_off_limits_while_it_runs_and_says_how_to_set_up_the_guest() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, vec![plain_linux(&scratch)]);
    let gpu = area(&app, 0).gpu.unwrap();
    assert_eq!(gpu.note, "");
    assert_eq!(switch_of(&gpu.rows, DisplaySwitch::LinuxGpu).map(|(_, edit, _)| edit), Some(true));
    let setup = gpu.rows.iter().find_map(|row| match row {
        DisplayRow::Note(vm) if vm.id == "linux-gpu-setup" => Some(vm.clone()),
        _ => None,
    });
    assert!(setup.unwrap().block.unwrap().contains("setup-own.sh"));
    app.entry_mut("plain").unwrap().status.state = State::Running;
    let gpu = area(&app, 0).gpu.unwrap();
    assert_eq!(gpu.note, "The VM must be off to change this.");
    assert_eq!(switch_of(&gpu.rows, DisplaySwitch::LinuxGpu).map(|(_, edit, _)| edit), Some(false));
}

#[test]
fn an_amd_card_is_offered_to_a_linux_guest_once_the_facts_say_there_is_one() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, UiAction::SelectMachine("ubuntu".into()));
    let gpu = area(&app, 1).gpu.unwrap();
    assert_eq!(gpu.rows.len(), 1, "the GPU switch, and no card to choose");
    let mut facts = DisplayFacts::unknown("ubuntu");
    facts.amd_cards = vec![("0000:0c:00.0".into(), "R9700 at 0000:0c:00.0".into())];
    app.areas.display.facts = Some(facts);
    let gpu = area(&app, 1).gpu.unwrap();
    let card = gpu.rows.iter().find_map(|row| match row {
        DisplayRow::Choice(vm) if vm.key == DisplayChoice::AmdCard => Some(vm.clone()),
        _ => None,
    });
    assert_eq!(card.unwrap().labels, ["NVIDIA, forwarded", "R9700 at 0000:0c:00.0"]);
    act(&mut app, display(DisplayAction::Choose(DisplayChoice::AmdCard, 1)));
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "ubuntu").unwrap().amd_gpu, "0000:0c:00.0");
}

#[test]
fn a_windows_machine_moves_to_another_card_of_its_maker_while_it_is_off() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    assert!(area(&app, 0).gpu.is_none(), "no card row until the facts are read");
    let card = |pci: &str, label: &str| CardChoice {
        maker: GpuMaker::Nvidia,
        pci: pci.into(),
        address: pci.into(),
        label: label.into(),
        device: 0,
    };
    let mut facts = DisplayFacts::unknown("w11");
    facts.windows = Some(WindowsCards {
        choices: vec![card("", "RTX 5090"), card("0000:02:00.0", "RTX 3080 Ti")],
        offered: 2,
        own_card_here: true,
    });
    app.areas.display.facts = Some(facts);
    act(&mut app, display(DisplayAction::Choose(DisplayChoice::WindowsCard, 1)));
    assert_eq!(app.jobs.whats(), ["windows card w11"]);
    run_jobs(&mut app);
    let machine = load(&app.context, "w11").unwrap();
    assert_eq!(machine.amd_gpu, "0000:02:00.0");
    assert_eq!(machine.windows_maker(), Some(GpuMaker::Nvidia));
}

#[test]
fn a_note_goes_after_six_seconds_and_a_problem_after_ten() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.toast("Done");
    (0..5).for_each(|_| app.update(Message::Tick));
    assert!(app.toast.is_some());
    app.update(Message::Tick);
    assert_eq!(app.toast, None);
    app.problem("It failed");
    (0..9).for_each(|_| app.update(Message::Tick));
    assert!(app.toast.is_some());
    app.update(Message::Tick);
    assert_eq!(app.toast, None);
}
