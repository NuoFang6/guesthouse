// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Shared Settings, About, Report, Shortcuts, App Log, and Mac Settings extras mapping.

use guesthouse_ui::areas::dialogs::{
    AboutVm, DialogsArea, DialogsSheet, LogVm, MacSettingsVm, ReportSheetVm, ShortcutsVm,
};

use crate::actions::dialogs::DialogsState;
use crate::app::App;
use crate::shell::prefs::QuitBehavior;

pub fn fill(app: &App, area: &mut DialogsArea) {
    let st: &DialogsState = &app.areas.dialogs;
    let bundle = app.shell.bundle_info();

    area.menu = true;
    area.hide_run_setup = true;
    area.keys = true;

    area.open = match st.open {
        Some(OpenSheet::About) => Some(DialogsSheet::About(AboutVm {
            version: format!("Version {} ({})", bundle.version, bundle.build),
            icon_svg: None,
        })),
        Some(OpenSheet::Log) => Some(DialogsSheet::Log(LogVm {
            path: guesthouse_core::agent_log::path(&app.support_dir).to_string_lossy().into_owned(),
            text: Some(app.logs.join("\n")),
            read: st.log_read,
        })),
        Some(OpenSheet::Shortcuts) => Some(DialogsSheet::Shortcuts(ShortcutsVm {
            groups: vec![
                (
                    "Window & Navigation".into(),
                    vec![
                        ("Cmd+K".into(), "Command Palette".into()),
                        ("Cmd+N".into(), "New Machine".into()),
                        ("Cmd+,".into(), "Settings".into()),
                        ("Cmd+?".into(), "Keyboard Shortcuts".into()),
                        ("Cmd+1..7".into(), "Switch Machine Tab".into()),
                    ],
                ),
                (
                    "Machine".into(),
                    vec![
                        ("Cmd+Return".into(), "Start Selected Machine".into()),
                        ("Cmd+Shift+O".into(), "Open Screen Viewer".into()),
                    ],
                ),
            ],
        })),
        Some(OpenSheet::Report) => Some(DialogsSheet::Report(build_report_sheet(app, st))),
        None => None,
    };

    let quit_idx = match app.prefs.quit_behavior {
        QuitBehavior::Ask => 0,
        QuitBehavior::KeepRunning => 1,
        QuitBehavior::ShutDownAll => 2,
    };
    let qemu_found = app.resolved_qemu().unwrap_or_else(|| "Not found".to_string());
    let agent_line = if app.agent_needs_approval {
        "Needs Login Items approval".to_string()
    } else if app.agent_connected {
        format!("Connected ({:?})", app.agent.transport())
    } else {
        app.agent_error.clone().unwrap_or_else(|| "Connecting…".to_string())
    };

    area.mac_settings = Some(MacSettingsVm {
        menu_bar_item: app.prefs.show_in_menu_bar,
        quit_behavior: quit_idx,
        notifications: true,
        shortcuts_to_guest: app.prefs.shortcuts_on_focus,
        nightly_updates: app.nightly_updates,
        machines_folder: app.support_dir.to_string_lossy().into_owned(),
        qemu_path: app.prefs.qemu_path_override.clone(),
        qemu_status: format!("Resolved: {qemu_found}"),
        agent_route: agent_line,
        guesthouse_vm_path: Some(bundle.exe_path),
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenSheet {
    About,
    Log,
    Shortcuts,
    Report,
}

fn build_report_sheet(app: &App, st: &DialogsState) -> ReportSheetVm {
    let mut machines: Vec<String> = app.machines.iter().map(|m| m.machine.name.clone()).collect();
    machines.push("No specific machine".into());
    ReportSheetVm {
        machines,
        machine: st.report_machine.min(app.machines.len()),
        kinds: vec![
            "Won't start".into(),
            "Crashed".into(),
            "Picture / Graphics".into(),
            "Slow".into(),
            "Install failed".into(),
            "Other".into(),
        ],
        kind: st.report_kind,
        guest_serial: st.report_serial,
        guest_logs: st.report_guest_logs,
        thin: None,
        description: st.report_description.clone(),
        contact: st.report_contact.clone(),
        contents: if st.report_busy {
            "Gathering logs…".into()
        } else {
            "Includes scrubbed app/agent logs and hardware summary.".into()
        },
        ready: !st.report_busy,
        saved: st.report_saved.clone(),
        send: None,
    }
}
