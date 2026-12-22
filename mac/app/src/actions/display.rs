// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Display & Viewer action handlers writing `ScreenPrefs` and `driver_update`.

use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use guesthouse_core::driver_update;
use guesthouse_core::install::{fetch::CurlTransport, stick};
use guesthouse_core::store;
use guesthouse_ui::areas::display::{DisplayAction, DisplayChoice, DisplayField, DisplaySwitch};

use crate::app::App;
use crate::app::message::AppMsg;
use crate::shell::prefs::{PRESET_REFRESH_RATES, PRESET_RESOLUTIONS, Prefs};

#[derive(Default)]
pub struct DisplayState {
    pub explained: Option<String>,
    pub custom_rate: Option<(String, String)>,
}

pub fn act(app: &mut App, action: DisplayAction) {
    let Some(entry) = app.current().cloned() else {
        return;
    };
    let id = entry.machine.id.clone();

    match action {
        DisplayAction::Explain(row) => {
            app.areas.display.explained =
                if app.areas.display.explained.as_deref() == Some(&row) { None } else { Some(row) };
        }
        DisplayAction::ChooseScreenSize(idx) => {
            if let Some(res) = PRESET_RESOLUTIONS.get(idx) {
                let mut sp = Prefs::machine_screen(app.shell.as_ref(), app.custom_support_dir, &id);
                sp.fixed_resolution = (*res).to_string();
                Prefs::set_machine_screen(app.shell.as_ref(), app.custom_support_dir, &id, &sp);
            }
        }
        DisplayAction::ChooseRate(idx) => {
            if let Some(&hz) = PRESET_REFRESH_RATES.get(idx) {
                app.areas.display.custom_rate = None;
                let mut sp = Prefs::machine_screen(app.shell.as_ref(), app.custom_support_dir, &id);
                sp.fixed_refresh_hz = hz;
                Prefs::set_machine_screen(app.shell.as_ref(), app.custom_support_dir, &id, &sp);
            } else {
                let cur =
                    Prefs::machine_screen(app.shell.as_ref(), app.custom_support_dir, &id).fixed_refresh_hz;
                app.areas.display.custom_rate = Some((id, cur.to_string()));
            }
        }
        DisplayAction::ApplyCustomRate => {
            let typed =
                app.areas.display.custom_rate.as_ref().filter(|(m, _)| m == &id).map(|(_, s)| s.clone());
            if let Some(val) = typed {
                match val.trim().parse::<i64>() {
                    Ok(hz) if (30..=240).contains(&hz) => {
                        let mut sp = Prefs::machine_screen(app.shell.as_ref(), app.custom_support_dir, &id);
                        sp.fixed_refresh_hz = hz;
                        Prefs::set_machine_screen(app.shell.as_ref(), app.custom_support_dir, &id, &sp);
                        app.areas.display.custom_rate = None;
                    }
                    _ => app.set_toast("Refresh rate must be between 30 and 240 Hz", true),
                }
            }
        }
        DisplayAction::Toggle(sw) => toggle(app, &id, sw),
        DisplayAction::Choose(choice, idx) => choose(app, choice, idx),
        DisplayAction::InstallDriver | DisplayAction::UpdateWindowsTools => {
            let Some(info) = app.driver_cache.get(&id) else { return };
            let tools = action == DisplayAction::UpdateWindowsTools;
            let action = if tools {
                if entry.machine.kind != "windows" || info.tools_offer != Some(true) || entry.is_installing()
                {
                    return;
                }
                driver_update::offer::Action::Clipboard
            } else {
                let Some(action) = info.action else { return };
                action
            };
            if entry.is_busy()
                || !app.agent_connected
                || app.driver_checks.preparing.is_some()
                || (!tools && info.disabled_reason.is_some())
            {
                return;
            }
            let displayed_advice = info.host_advice.clone();
            let host = app.shell.bundle_info().version;
            app.driver_checks.preparing = Some(id.clone());
            let support = app.support_dir.clone();
            let run_dir = store::run_folder(&app.machines_dir(), &id);
            let folder = std::path::PathBuf::from(&entry.machine.folder);
            let tx = app.tx.clone();
            thread::spawn(move || {
                let dm = driver_update::Machine { support: &support, folder: &folder, run_folder: &run_dir };
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
                let result = driver_update::ask_on_mac(
                    &dm,
                    action,
                    driver_update::MacHost { version: &host, displayed_advice: displayed_advice.as_deref() },
                    &mut CurlTransport,
                    now,
                    &mut stick::make,
                )
                .map(|p| {
                    Some(if tools {
                        "Windows Tools queued for next start".into()
                    } else {
                        format!("Driver {} queued for next start", p.version)
                    })
                });
                let _ = tx.send(AppMsg::JobFinished {
                    label: "Driver Update".into(),
                    machine: None,
                    install_info: None,
                    result,
                });
            });
        }
    }
}

pub fn set_field(app: &mut App, field: DisplayField, value: String) {
    if field == DisplayField::CustomRate
        && let Some(id) = app.current_id()
    {
        app.areas.display.custom_rate = Some((id, value));
    }
}

fn toggle(app: &mut App, id: &str, sw: DisplaySwitch) {
    if sw == DisplaySwitch::Overlay {
        app.prefs.show_screen_statistics = !app.prefs.show_screen_statistics;
        app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
        return;
    }
    let mut sp = Prefs::machine_screen(app.shell.as_ref(), app.custom_support_dir, id);
    match sw {
        DisplaySwitch::MatchWindow => sp.follows_window = !sp.follows_window,
        DisplaySwitch::SharpRetina => sp.sharp = !sp.sharp,
        DisplaySwitch::Fullscreen => sp.opens_fullscreen = !sp.opens_fullscreen,
        _ => return,
    }
    Prefs::set_machine_screen(app.shell.as_ref(), app.custom_support_dir, id, &sp);
}

fn choose(app: &mut App, choice: DisplayChoice, idx: usize) {
    if choice == DisplayChoice::FullscreenMonitor {
        let mut names = vec![String::new()];
        names.extend(app.shell.screen_names());
        if let Some(name) = names.get(idx) {
            app.prefs.fullscreen_monitor = name.clone();
            app.prefs.save(&app.support_dir, app.shell.as_ref(), app.custom_support_dir);
        }
    }
}
