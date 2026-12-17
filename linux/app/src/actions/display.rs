//! The Display area's actions: what its controls ask, what is typed in its fields, the files chosen
//! for it, and its jobs' answers. Its view-model is `view_model/display.rs`; the window's side is
//! `shared/ui/src/areas/display.rs`. `linux/app/README.md` says how to add to it.
//!
//! What the GTK app's `settings/display.rs` and its neighbours do, without GTK: a change to the screen
//! is saved, the display note forgotten, and a Windows that runs on the display driver told at once.

pub mod facts;
pub mod save;

use crate::app::{App, Message};
use facts::{DisplayFacts, amd_choices, android_choices};
use guesthouse_app_core::card_choice::learn_machines_card;
use guesthouse_app_core::context::Context;
use guesthouse_app_core::display::{Driver, forget_note};
use guesthouse_app_core::linux::amd::try_native_again;
use guesthouse_app_core::machine::{
    MAX_REFRESH_HZ, MIN_REFRESH_HZ, Machine, REFRESH_RATES, SCREENS, macos_rates, read_refresh,
};
use guesthouse_app_core::remote_view::stream_clocks_changed;
use guesthouse_app_core::settings::max_vram_gib_for;
use guesthouse_app_core::slots;
use guesthouse_app_core::tasks::{State, launch};
use guesthouse_ui::TabId;
use guesthouse_ui::areas::display::{DisplayAction, DisplayChoice, DisplayField, DisplaySwitch};
use guesthouse_ui::areas::placement::{CardId, shows_any, tab_of};
use save::{Saved, save_with, took_saved};
use std::path::PathBuf;

/// How many ticks the facts are kept before they are read again while a tab of the area shows.
const READ_AGAIN_TICKS: u32 = 3;

/// What the area keeps between messages, in `App::areas.display`.
#[derive(Debug, Default)]
pub struct DisplayState {
    /// What was last read for the machine shown.
    pub facts: Option<DisplayFacts>,
    reading: bool,
    /// The machine and tab the facts were last asked for, and the ticks since.
    asked_for: Option<(String, TabId)>,
    ticks: u32,
    /// The row whose longer explanation is open.
    pub explained: Option<String>,
    /// The custom rate's field is open on this machine, with what is typed in it.
    pub custom: Option<(String, String)>,
    /// Why the custom rate was refused, for this machine.
    pub refused: Option<(String, String)>,
}

/// Its jobs' answers, as `Message::Display`.
pub enum DisplayMsg {
    Facts(Box<DisplayFacts>),
    Saved(Saved),
}

/// What a chooser it opened was for (`App::choose_paths`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFor {}

/// The cards whose rows need the facts.
const NEED_FACTS: [CardId; 3] = [CardId::Screen, CardId::Gpu, CardId::GraphicsTuning];

fn answer(saved: Saved) -> Message {
    Message::Display(DisplayMsg::Saved(saved))
}

/// Each second: the facts of the machine shown are read when a tab of the area shows and they are
/// old, or the machine or tab is another. Turning to the Display tab asks about HDR again, as
/// opening the GTK app's settings did.
pub fn tick(app: &mut App) {
    let Some(machine) = app.current().map(|entry| entry.machine.clone()) else { return };
    if !shows_any(app.tab, &NEED_FACTS) || !app.window.open {
        app.areas.display.asked_for = None;
        return;
    }
    let shown = (machine.id.clone(), app.tab);
    app.areas.display.ticks += 1;
    let state = &mut app.areas.display;
    let moved = state.asked_for.as_ref() != Some(&shown);
    if moved && state.custom.as_ref().is_some_and(|(on, _)| *on != machine.id) {
        state.custom = None;
        state.refused = None;
    }
    if state.reading || !(moved || state.ticks >= READ_AGAIN_TICKS) {
        return;
    }
    state.asked_for = Some(shown);
    state.ticks = 0;
    state.reading = true;
    if moved && tab_of(CardId::Screen) == Some(app.tab) && !app.look_only {
        app.note_screen_hdr();
    }
    app.jobs.spawn(format!("display facts {}", machine.id), move |context| {
        Message::Display(DisplayMsg::Facts(Box::new(facts::read(context, &machine))))
    });
}

pub fn act(app: &mut App, action: DisplayAction) {
    let Some(entry) = app.current() else { return };
    let (machine, slot) = (entry.machine.clone(), entry.status.slot);
    let id = machine.id.clone();
    if machine.macos()
        && matches!(
            action,
            DisplayAction::ChooseScreenSize(_)
                | DisplayAction::ChooseRate(_)
                | DisplayAction::ApplyCustomRate
        )
        && (entry.status.state != State::Off
            || entry.status.busy
            || !app.areas.display.facts.as_ref().is_some_and(|f| f.machine == id && f.macos_display_modes))
    {
        return;
    }
    match action {
        DisplayAction::ChooseScreenSize(n) if machine.macos() => {
            let Some(&size) = SCREENS.get(n) else { return };
            if size != machine.screen {
                plain(app, &id, "screen size", move |machine| machine.set_macos_screen_size(size));
            }
        }
        DisplayAction::ChooseRate(n) if machine.macos() => {
            let Some(&hz) = macos_rates(&machine.screen).get(n) else { return };
            if hz != machine.screen_refresh_hz() {
                plain(app, &id, "refresh rate", move |machine| machine.macos_refresh_hz = Some(hz));
            }
        }
        DisplayAction::ApplyCustomRate if machine.macos() => {}
        DisplayAction::ChooseScreenSize(n) => {
            let Some(size) = SCREENS.get(n) else { return };
            if *size != machine.screen {
                screen_changed(app, "screen size", move |machine| machine.screen = (*size).to_owned());
            }
        }
        DisplayAction::ChooseRate(n) => match REFRESH_RATES.get(n) {
            Some(hz) => {
                app.areas.display.custom = None;
                app.areas.display.refused = None;
                set_rate(app, &machine, *hz);
            }
            None => app.areas.display.custom = Some((id, machine.refresh_hz.to_string())),
        },
        DisplayAction::ApplyCustomRate => {
            let typed = app.areas.display.custom.clone().filter(|(on, _)| *on == id).map(|(_, text)| text);
            match read_refresh(&typed.unwrap_or_default()) {
                Err(failure) => app.areas.display.refused = Some((id, failure.0)),
                Ok(hz) => {
                    app.areas.display.refused = None;
                    // A rate that has its chip is chosen there, and the field closes.
                    app.areas.display.custom = (!REFRESH_RATES.contains(&hz)).then(|| (id, hz.to_string()));
                    set_rate(app, &machine, hz);
                }
            }
        }
        DisplayAction::Toggle(switch) => toggle(app, &machine, switch),
        DisplayAction::Choose(choice, n) => choose(app, &machine, choice, n),
        DisplayAction::Explain(row) => {
            let state = &mut app.areas.display;
            state.explained = if state.explained.as_deref() == Some(&row) { None } else { Some(row) };
        }
        DisplayAction::InstallDriver => app.launch_task(&machine, "install_display", slot),
    }
}

/// The rate this machine is given, if it is another.
fn set_rate(app: &mut App, machine: &Machine, hz: u32) {
    if hz != machine.refresh_hz {
        screen_changed(app, "refresh rate", move |machine| machine.refresh_hz = hz);
    }
}

/// The custom rate's range, said while its field is open.
pub fn custom_range() -> String {
    format!("From {MIN_REFRESH_HZ} to {MAX_REFRESH_HZ} Hz. The guest may not reach a high rate.")
}

/// A change Windows can take while it runs: it is saved, what was said of the old screen forgotten,
/// and a Windows that runs on the display driver gets it at once (`apply_display`).
fn screen_changed(app: &mut App, what: &str, change: impl FnOnce(&mut Machine) + Send + 'static) {
    let Some(entry) = app.current() else { return };
    let id = entry.machine.id.clone();
    let status = &entry.status;
    let on_driver = app
        .areas
        .display
        .facts
        .as_ref()
        .filter(|facts| facts.machine == id)
        .and_then(|facts| facts.driver.running)
        .is_some_and(|screen| screen.on_driver);
    let apply = status.state == State::Running && !status.busy && on_driver;
    let slot = status.slot;
    let after = move |context: &Context, machine: &Machine| {
        forget_note(context, machine).map_err(|failure| failure.0)?;
        if apply {
            let mut child = launch(context, "apply_display", machine, &[], slot.map(slots::number))
                .map_err(|failure| failure.0)?;
            std::thread::spawn(move || child.wait());
        }
        Ok(())
    };
    save_with(app, &id, what, move |_, machine| change(machine), after, answer);
}

/// A change that is only saved.
fn plain(app: &mut App, id: &str, what: &str, change: impl FnOnce(&mut Machine) + Send + 'static) {
    app.change_machine(id, what, change);
}

fn toggle(app: &mut App, machine: &Machine, switch: DisplaySwitch) {
    let id = &machine.id;
    match switch {
        DisplaySwitch::Hdr => {
            let on = !machine.hdr;
            screen_changed(app, "hdr", move |machine| machine.hdr = on);
        }
        DisplaySwitch::WindowSpeed => {
            let off = machine.window_speed();
            plain(app, id, "faster programs in a window", move |machine| machine.window_speed_off = off);
        }
        DisplaySwitch::Overlay => {
            let on = !machine.overlay;
            plain(app, id, "performance overlay", move |machine| machine.overlay = on);
        }
        DisplaySwitch::DirectFrames => {
            let off = machine.direct_frames();
            plain(app, id, "direct frames", move |machine| machine.direct_frames_off = off);
        }
        DisplaySwitch::HideBar => {
            let stays = machine.bar_hides();
            plain(app, id, "hide the bar", move |machine| machine.bar_stays = stays);
        }
        DisplaySwitch::Fullscreen => {
            let on = !machine.opens_fullscreen;
            plain(app, id, "open in fullscreen", move |machine| machine.opens_fullscreen = on);
        }
        DisplaySwitch::MatchWindow => {
            let off = machine.sizes_to_window();
            plain(app, id, "match the window", move |machine| machine.window_size_off = off);
        }
        DisplaySwitch::GpuPreview => {
            let on = !machine.gpu_preview;
            plain(app, id, "gpu preview", move |machine| machine.gpu_preview = on);
        }
        DisplaySwitch::LinuxGpu => {
            let on = !machine.linux_gpu;
            plain(app, id, "linux gpu", move |machine| machine.linux_gpu = on);
        }
        DisplaySwitch::Dlss => {
            let off = machine.nvapi_wrapper();
            plain(app, id, "dlss", move |machine| machine.nvapi_wrapper_off = off);
        }
        DisplaySwitch::StreamClocks => {
            let off = machine.stream_clocks();
            // A running machine's remote view holds the clock up or lets it go at once.
            let after = |context: &Context, machine: &Machine| {
                stream_clocks_changed(context, machine);
                Ok(())
            };
            save_with(
                app,
                id,
                "stream clocks",
                move |_, machine| machine.stream_clocks_off = off,
                after,
                answer,
            );
        }
        DisplaySwitch::AndroidPlay => {
            let on = !machine.android_play;
            plain(app, id, "play services", move |machine| machine.android_play = on);
        }
        DisplaySwitch::SharpRetina => {}
    }
}

fn choose(app: &mut App, machine: &Machine, choice: DisplayChoice, n: usize) {
    let Some(facts) = app.areas.display.facts.clone().filter(|facts| facts.machine == machine.id) else {
        return;
    };
    let id = &machine.id;
    match choice {
        DisplayChoice::WindowsCard => {
            let Some(card) = facts.windows.and_then(|cards| cards.choices.get(n).cloned()) else { return };
            if card.is_machines(machine) {
                return;
            }
            // Another card can allow another video memory cap; a lower one moves the cap down.
            let change = move |context: &Context, machine: &mut Machine| {
                machine.use_windows_card(card.maker, &card.pci);
                learn_machines_card(context, machine);
                machine.vram_gib = machine.vram_gib.min(max_vram_gib_for(context, machine));
            };
            save_with(app, id, "windows card", change, |_, _| Ok(()), answer);
        }
        DisplayChoice::AmdCard => {
            let nvidia = if machine.macos() { facts::MACOS_NVIDIA } else { facts::LINUX_NVIDIA };
            let Some((pci, _)) = amd_choices(&facts, &machine.amd_gpu, nvidia).get(n).cloned() else {
                return;
            };
            // Another card is a new start for native context, whatever the last one did.
            let change = move |context: &Context, machine: &mut Machine| {
                try_native_again(context, machine);
                machine.amd_gpu = pci;
            };
            save_with(app, id, "amd card", change, |_, _| Ok(()), answer);
        }
        DisplayChoice::AndroidCard => {
            let Some((pci, _)) = android_choices(&facts, &machine.android_gpu).get(n).cloned() else {
                return;
            };
            plain(app, id, "android card", move |machine| machine.android_gpu = pci);
        }
        DisplayChoice::FullscreenMonitor => {}
    }
}

pub fn typed(app: &mut App, field: DisplayField, value: String) {
    match field {
        DisplayField::CustomRate => {
            if let Some(id) = app.current().map(|entry| entry.machine.id.clone()) {
                app.areas.display.custom = Some((id, value));
                app.areas.display.refused = None;
            }
        }
    }
}

pub fn chosen(_app: &mut App, what: PathFor, _paths: Vec<PathBuf>) {
    match what {}
}

pub fn took(app: &mut App, msg: DisplayMsg) {
    match msg {
        DisplayMsg::Facts(facts) => {
            let state = &mut app.areas.display;
            state.reading = false;
            state.facts = Some(*facts);
        }
        DisplayMsg::Saved(saved) => {
            took_saved(app, saved);
            // What a change moves, such as the card, is read again at the next tick.
            app.areas.display.ticks = READ_AGAIN_TICKS;
        }
    }
}

/// What the driver row says, as the GTK app's `driver_note`.
pub fn driver_note(facts: &DisplayFacts) -> String {
    match facts.driver.driver {
        Driver::Installed => "In Windows".to_owned(),
        Driver::Failed => facts.driver.reason.clone(),
        Driver::Absent if facts.package => "Goes into Windows at the next start".to_owned(),
        Driver::Absent => "Not in this build, so Windows stays on its basic display".to_owned(),
    }
}
