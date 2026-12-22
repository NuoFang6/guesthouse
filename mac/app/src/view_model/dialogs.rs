// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Shared Settings, About, Report, Shortcuts, App Log, and Mac Settings extras mapping.

use std::sync::LazyLock;

use guesthouse_ui::areas::dialogs::{
    AboutVm, DialogsArea, DialogsSheet, LogVm, MacSettingsVm, ReportSheetVm, ShortcutsVm,
};

use crate::actions::dialogs::DialogsState;
use crate::app::App;
use crate::app::palette::tab_keys;
use crate::shell::prefs::QuitBehavior;

/// The app's icon, for About. Its file is made for 1024 pixels, and shrunk from that it looks rough,
/// so this one asks to be drawn at about the size it shows at.
static APP_ICON: LazyLock<Vec<u8>> = LazyLock::new(|| {
    include_str!("../../../Icon/AppIcon.svg")
        .replacen(r#"width="1024" height="1024""#, r#"width="128" height="128""#, 1)
        .into_bytes()
});

pub fn fill(app: &App, area: &mut DialogsArea) {
    let st: &DialogsState = &app.areas.dialogs;
    let bundle = app.shell.bundle_info();

    area.menu = true;
    area.hide_run_setup = true;
    area.keys = true;

    area.open = match st.open {
        Some(OpenSheet::About) => Some(DialogsSheet::About(AboutVm {
            version: format!("Version {} ({})", bundle.version, bundle.build),
            icon_svg: Some(APP_ICON.as_slice()),
        })),
        Some(OpenSheet::Log) => Some(DialogsSheet::Log(LogVm {
            path: guesthouse_core::agent_log::path(&app.support_dir).to_string_lossy().into_owned(),
            text: Some(app.logs.join("\n")),
            read: st.log_read,
        })),
        Some(OpenSheet::Shortcuts) => Some(DialogsSheet::Shortcuts(shortcuts(app))),
        Some(OpenSheet::Report) => Some(DialogsSheet::Report(build_report_sheet(app, st))),
        None => None,
    };

    let quit_idx = match app.prefs.quit_behavior {
        QuitBehavior::Ask => 0,
        QuitBehavior::KeepRunning => 1,
        QuitBehavior::ShutDownAll => 2,
    };
    let vmm_found = app.resolved_vmm().unwrap_or_else(|| "Not found".to_string());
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
        vmm_status: format!("Resolved: {vmm_found}"),
        agent_route: agent_line,
        guesthouse_vm_path: Some(bundle.exe_path),
    });
}

/// The keys the window takes (`shared/ui/src/view/keys.rs`): each what it does, then the keys. The
/// machine's are left out while there is none for them to act on.
fn shortcuts(app: &App) -> ShortcutsVm {
    let group = |title: &str, rows: &[(&str, &str)]| {
        let rows = rows.iter().map(|(title, keys)| ((*title).to_owned(), (*keys).to_owned())).collect();
        (title.to_owned(), rows)
    };
    let window = [
        ("Command Palette", "Cmd+K"),
        ("New Machine", "Cmd+N"),
        ("Settings", "Cmd+,"),
        ("Keyboard Shortcuts", "Cmd+?"),
    ];
    let mut groups = vec![group("Window & Navigation", &window)];
    if app.current().is_some() {
        let tabs = format!("{} to {}", tab_keys(0), tab_keys(super::tabs(app).len() - 1));
        let machine = [
            ("Start Selected Machine", "Cmd+Return"),
            ("Open Screen Viewer", "Cmd+Shift+O"),
            ("Switch Machine Tab", tabs.as_str()),
        ];
        groups.push(group("Machine", &machine));
    }
    ShortcutsVm { groups }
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
