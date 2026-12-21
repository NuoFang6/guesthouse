// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Display & Viewer cards (`DisplayArea`) backed by `ScreenPrefs` and `driver_update`.

use guesthouse_ui::areas::display::{
    ButtonVm, CardVm, ChoiceVm, DisplayAction, DisplayArea, DisplayChoice, DisplayRow, DisplaySwitch, NoteVm,
    RateVm, ScreenSizeVm, SwitchVm,
};

use crate::app::{App, MachineEntry};
use crate::shell::prefs::{PRESET_REFRESH_RATES, PRESET_RESOLUTIONS, Prefs};

pub fn fill(app: &App, entry: &MachineEntry, area: &mut DisplayArea) {
    let m = &entry.machine;
    let sp = Prefs::machine_screen(app.shell.as_ref(), app.custom_support_dir, &m.id);
    area.explained = app.areas.display.explained.clone();

    let sizes: Vec<String> = PRESET_RESOLUTIONS.iter().map(|s| (*s).to_string()).collect();
    let size_idx = sizes.iter().position(|s| *s == sp.fixed_resolution).unwrap_or(0);
    area.screen = Some(ScreenSizeVm { sizes, chosen: size_idx, can_edit: !sp.follows_window });

    let mut labels: Vec<String> = PRESET_REFRESH_RATES.iter().map(|hz| format!("{hz} Hz")).collect();
    labels.push("Custom".to_string());
    let custom_open = app.areas.display.custom_rate.as_ref().is_some_and(|(id, _)| id == &m.id);
    let rate_idx = if custom_open {
        labels.len() - 1
    } else {
        PRESET_REFRESH_RATES.iter().position(|hz| *hz == sp.fixed_refresh_hz).unwrap_or(labels.len() - 1)
    };
    let custom_text = app
        .areas
        .display
        .custom_rate
        .as_ref()
        .filter(|(id, _)| id == &m.id)
        .map(|(_, val)| val.clone())
        .or_else(|| custom_open.then(|| sp.fixed_refresh_hz.to_string()));
    area.rate = Some(RateVm {
        labels,
        chosen: rate_idx,
        subtitle: if sp.follows_window {
            "Used for fixed resolution or initial window boot".into()
        } else {
            format!("{} @ {} Hz", sp.fixed_resolution, sp.fixed_refresh_hz)
        },
        info: "Host screen refresh rate cap sent to the guest graphics device (30–240 Hz).".into(),
        can_edit: true,
        custom: custom_text,
        note: Some("Range: 30–240 Hz".into()),
        note_is_error: false,
    });

    let mut drv_rows = Vec::new();
    if crate::app::drivers::supported(entry) {
        let cached = app.driver_cache.get(&m.id);
        let preparing = app.driver_checks.preparing.as_deref() == Some(&m.id);
        let mut subtitle = cached.map_or_else(|| "Reading driver status…".into(), |d| d.subtitle.clone());
        if preparing {
            subtitle = "Preparing the update for the next start…".into();
        } else if let Some(reason) = cached.and_then(|d| d.disabled_reason.as_ref()) {
            subtitle.push_str(if subtitle.ends_with('.') { " " } else { ". " });
            subtitle.push_str(reason);
        }
        if let Some(advice) = cached.and_then(|d| d.host_advice.as_deref()) {
            subtitle.push_str(if subtitle.ends_with('.') { " " } else { ". " });
            subtitle.push_str(advice);
        }
        if entry.install.as_ref().is_some_and(|i| app.driver_checks.failed(i.guest)) {
            subtitle.push_str(if subtitle.ends_with('.') {
                " Latest online check failed."
            } else {
                ". Latest online check failed."
            });
        }
        let buttons = cached
            .and_then(|d| {
                d.action.map(|action| ButtonVm {
                    label: if d.host_advice.is_some() {
                        format!("{} Anyway", action.title())
                    } else {
                        action.title().into()
                    },
                    action: DisplayAction::InstallDriver,
                    enabled: app.agent_connected
                        && !entry.is_busy()
                        && app.driver_checks.preparing.is_none()
                        && d.disabled_reason.is_none(),
                    destructive: false,
                })
            })
            .into_iter()
            .collect();
        drv_rows.push(DisplayRow::Note(NoteVm {
            id: "mac_driver".into(),
            title: "Guesthouse Graphics Driver".into(),
            subtitle,
            info: "The driver is prepared while the guest is off and installed at its next start.".into(),
            block: cached.and_then(|d| d.command.clone()),
            buttons,
        }));
        let tools_offer = cached.and_then(|d| d.tools_offer);
        let pending = cached.is_some_and(|d| d.tools_pending);
        let command = cached.and_then(|d| d.tools_command.clone());
        if m.kind == "windows"
            && !entry.is_installing()
            && (entry.is_running() || tools_offer.is_some() || pending || command.is_some())
        {
            let mut lines = Vec::new();
            if command.is_some() {
                lines.push(
                    "This older guest needs the command below once in an administrator PowerShell window."
                        .into(),
                );
            } else if pending {
                lines.push("Windows Tools are queued. Start or restart Windows to finish.".into());
            } else if tools_offer.is_some() {
                lines.push(if entry.is_busy() {
                    "Shut down Windows to update the guest tools.".into()
                } else {
                    "Update the guest agent and session helpers at the next start.".into()
                });
            }
            if entry.is_running() {
                lines.push(cached.and_then(|d| d.windows_tools).map_or_else(
                    || "No report yet. Sign in and reopen Display.".into(),
                    |tools| super::library::tools_summary(tools, entry.install.as_ref()),
                ));
            }
            let buttons = tools_offer
                .filter(|_| !pending)
                .map(|enabled| ButtonVm {
                    label: "Update Windows Tools".into(),
                    action: DisplayAction::UpdateWindowsTools,
                    enabled: enabled
                        && app.agent_connected
                        && !entry.is_busy()
                        && app.driver_checks.preparing.is_none(),
                    destructive: false,
                })
                .into_iter()
                .collect();
            drv_rows.push(DisplayRow::Note(NoteVm {
                id: "mac_windows_tools".into(),
                title: "Guesthouse Tools".into(),
                subtitle: lines.join("\n"),
                info: "Windows reports its state when you open Display. Registration does not test playback."
                    .into(),
                block: command,
                buttons,
            }));
        }
    }
    area.display_rows = drv_rows;

    let mut monitors = vec!["Automatic (Window Screen)".to_string()];
    monitors.extend(app.shell.screen_names());
    let mon_idx = monitors.iter().position(|n| *n == app.prefs.fullscreen_monitor).unwrap_or(0);

    area.viewer = Some(CardVm {
        title: "Viewer".into(),
        note: "Shared live with the standalone Metal screen window.".into(),
        rows: vec![
            switch_row(
                DisplaySwitch::MatchWindow,
                "Match Window Size",
                "Resize guest resolution as you drag the viewer window",
                "When off, guest uses the fixed resolution above.",
                sp.follows_window,
                true,
            ),
            switch_row(
                DisplaySwitch::SharpRetina,
                "Sharp Retina Scaling",
                "Render at native 2x Retina pixels (200% DPI)",
                "Standard (1x) uses less GPU memory if needed.",
                sp.sharp,
                true,
            ),
            switch_row(
                DisplaySwitch::Fullscreen,
                "Open Fullscreen",
                "Start this machine's screen in macOS Fullscreen",
                "Takes a full Space or chosen external display.",
                sp.opens_fullscreen,
                true,
            ),
            switch_row(
                DisplaySwitch::Overlay,
                "Show Screen Statistics",
                "Display FPS, resolution, and transport status in viewer",
                "",
                app.prefs.show_screen_statistics,
                true,
            ),
            DisplayRow::Choice(ChoiceVm {
                key: DisplayChoice::FullscreenMonitor,
                title: "Fullscreen Display".into(),
                subtitle: "Which Mac monitor fullscreen windows open on".into(),
                info: String::new(),
                labels: monitors,
                chosen: mon_idx,
                can_edit: true,
            }),
        ],
    });
}

fn switch_row(
    key: DisplaySwitch,
    title: &str,
    subtitle: &str,
    info: &str,
    on: bool,
    can_edit: bool,
) -> DisplayRow {
    DisplayRow::Switch(SwitchVm {
        key,
        title: title.to_string(),
        subtitle: subtitle.to_string(),
        info: info.to_string(),
        on,
        can_edit,
    })
}
