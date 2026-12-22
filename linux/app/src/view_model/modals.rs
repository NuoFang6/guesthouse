//! The app's own: the command palette and the question asked, which are sheets, and the Settings page.

use crate::app::{App, Question};
use guesthouse_app_core::updates::VERSION;
use guesthouse_mcp_core::config::{bundled_mcp_binary_name, find_bundled_mcp, mcp_config_json};
use guesthouse_ui::{DialogKind, DialogVm, PaletteEntryVm, PaletteVm, SettingsVm};
use std::path::PathBuf;

pub fn palette(app: &App) -> PaletteVm {
    let Some(palette) = &app.palette else { return PaletteVm::default() };
    PaletteVm {
        open: true,
        query: palette.query.clone(),
        selected: palette.at,
        entries: app
            .palette_commands()
            .into_iter()
            .map(|command| PaletteEntryVm {
                key: command.key,
                group: command.group.to_owned(),
                title: command.title,
                subtitle: command.subtitle,
                shortcut: String::new(),
                enabled: command.enabled,
            })
            .collect(),
    }
}

pub fn settings(app: &App) -> SettingsVm {
    let updates = &app.updates;
    let update_status = if updates.updating {
        "Updating...".to_owned()
    } else if updates.looking {
        "Checking for updates...".to_owned()
    } else {
        updates.said.clone().unwrap_or_else(|| "Not checked yet".to_owned())
    };
    let mcp = find_bundled_mcp(None).unwrap_or_else(|| PathBuf::from(bundled_mcp_binary_name()));
    SettingsVm {
        open: app.settings_open,
        // The Windows app's own rows (looking by itself, what to do when one is out) stay hidden.
        installed: false,
        autostart: app.starts_at_login,
        update_status,
        update_action: updates.newer.is_some().then(|| "apply".to_owned()),
        update_busy: updates.looking || updates.updating,
        release_notes_version: updates.newer.clone(),
        mcp_config_json: mcp_config_json(&mcp),
        app_version: format!("Guesthouse {VERSION}"),
        ..SettingsVm::default()
    }
}

pub fn dialog(app: &App) -> Option<DialogVm> {
    let question = app.question.as_ref()?;
    let ask = |title: String, body: String, confirm: &str, destructive: bool| DialogVm {
        title,
        body,
        confirm_label: confirm.to_owned(),
        cancel_label: "Cancel".to_owned(),
        destructive,
        confirm_enabled: true,
        kind: DialogKind::ForceStop(String::new()),
    };
    Some(match question {
        Question::Told { title, body } => {
            DialogVm { cancel_label: "Close".to_owned(), ..ask(title.clone(), body.clone(), "OK", false) }
        }
        Question::StartAnyway { title, warning, .. } => {
            ask(title.clone(), warning.clone(), "Start Anyway", false)
        }
        Question::ForceOff(id) => {
            let name = app.entry(id).map_or(id.as_str(), |entry| entry.machine.name.as_str());
            DialogVm {
                kind: DialogKind::ForceStop(name.to_owned()),
                ..ask(
                    format!("Force {name} off?"),
                    "This cuts the power. The guest gets no chance to save anything.".to_owned(),
                    "Force Off",
                    true,
                )
            }
        }
        Question::Update { version, body } => {
            ask(format!("Update to {version}?"), body.clone(), "Update", false)
        }
    })
}
