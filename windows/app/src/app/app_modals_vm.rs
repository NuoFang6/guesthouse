//! View-model builders for Command Palette, Settings, Problem Report, and Confirmation Dialogs.

use guesthouse_control::report::ProblemKind;
use guesthouse_ui::{DialogKind, DialogVm, PaletteEntryVm, PaletteVm, ReportVm, SettingsVm};

use super::{Main, Page, ReportStage};
use crate::hyper_v::Feature;
use crate::palette::shuts_down_from_inside;
use crate::preferences::WhenOut;
use crate::update::{Failure, Phase};

pub(super) fn palette_vm(main: &Main) -> PaletteVm {
    let Some(pal) = &main.palette else {
        return PaletteVm::default();
    };
    let entries = main
        .palette_found()
        .into_iter()
        .map(|e| PaletteEntryVm {
            group: e.group.heading(),
            key: e.key,
            title: e.name,
            subtitle: e.hint,
            shortcut: String::new(),
            enabled: true,
        })
        .collect();
    PaletteVm { open: true, query: pal.query.clone(), selected: pal.at, entries }
}

/// What the window says over every page of a newer Guesthouse that's out.
pub(super) struct UpdateNews {
    pub words: String,
    /// What its button is called, which does the next step (`UiAction::ApplyUpdate`).
    pub button: Option<&'static str>,
    /// It can't be put aside while the installer runs.
    pub busy: bool,
}

/// `None` when no newer one is out, and once it's put aside: Settings alone says it then.
pub(super) fn update_news(main: &Main) -> Option<UpdateNews> {
    let version = &main.updates.news()?.version;
    let failed = |failure: &Failure| format!("{}. {}", failure.heading(version), failure.words());
    let (words, button) = match &main.updates.phase {
        Phase::Newer { .. } => {
            let current = guesthouse_control::WINDOWS_VERSION;
            (format!("Guesthouse {version} is out. You have {current}."), Some("Download Update"))
        }
        Phase::Downloading { got, total, .. } => {
            (format!("Downloading Guesthouse {version}{}.", percent(*got, *total)), None)
        }
        Phase::Verifying { .. } => (format!("Checking the download of Guesthouse {version}."), None),
        Phase::Ready { note: None, .. } => {
            (format!("Guesthouse {version} is ready to install."), Some("Install and Restart"))
        }
        Phase::Ready { note: Some(failure), .. } => (failed(failure), Some("Install and Restart")),
        Phase::Installing { .. } => (format!("Installing Guesthouse {version}."), None),
        Phase::Failed { failure, .. } => (failed(failure), Some("Download Update")),
        _ => return None,
    };
    Some(UpdateNews { words, button, busy: matches!(main.updates.phase, Phase::Installing { .. }) })
}

/// How far a download has got, as ` (37%)`; nothing while its size isn't known.
fn percent(got: u64, total: Option<u64>) -> String {
    total.filter(|t| *t > 0).map(|t| format!(" ({}%)", (got * 100 / t).min(100))).unwrap_or_default()
}

pub(super) fn settings_vm(main: &Main) -> SettingsVm {
    let (update_status, update_action, update_busy) = match &main.updates.phase {
        Phase::NotInstalled => ("Repo build (updates disabled)".into(), None, false),
        Phase::NotLooked => ("Not checked yet".into(), None, false),
        Phase::Looking => ("Checking for updates...".into(), None, true),
        Phase::Newest { .. } => ("You're up to date".into(), None, false),
        Phase::Newer { latest, .. } => {
            (format!("{} available", latest.version), Some("download".into()), false)
        }
        Phase::Downloading { latest, got, total } => {
            (format!("Downloading {}{}...", latest.version, percent(*got, *total)), None, true)
        }
        Phase::Verifying { .. } => ("Verifying download...".into(), None, true),
        // An installer that ended with nothing done leaves it ready, with why.
        Phase::Ready { note: Some(failure), .. } => (failure.words(), Some("apply".into()), false),
        Phase::Ready { latest, note: None, .. } => {
            (format!("{} ready to install", latest.version), Some("apply".into()), false)
        }
        Phase::Installing { latest } => (format!("Installing {}...", latest.version), None, true),
        Phase::Installed { latest } => (format!("Installed {}", latest.version), None, false),
        Phase::CantTell { why, .. } => (why.words().to_owned(), None, false),
        Phase::Failed { failure, .. } => (failure.words(), Some("download".into()), false),
    };

    let exe = guesthouse_mcp_core::config::find_bundled_mcp(None)
        .unwrap_or_else(|| std::path::PathBuf::from(guesthouse_mcp_core::config::bundled_mcp_binary_name()));
    let mcp_config_json = guesthouse_mcp_core::config::mcp_config_json(&exe);

    let look_env_disabled = super::looking_turned_off();
    SettingsVm {
        open: main.settings_open(),
        installed: main.installed,
        autostart: main.opens_at_sign_in,
        look_by_itself: main.preferences.look_by_itself && !look_env_disabled,
        look_env_disabled,
        when_out: if main.preferences.when_out == WhenOut::Tell { "tell".into() } else { "download".into() },
        when_out_options: vec![
            ("download".into(), "Download automatically".into()),
            ("tell".into(), "Tell me only".into()),
        ],
        update_status,
        update_action,
        update_busy,
        can_cancel_update: matches!(main.updates.phase, Phase::Downloading { .. } | Phase::Verifying { .. }),
        can_later_update: matches!(main.updates.phase, Phase::Newer { .. } | Phase::Ready { .. }),
        release_notes_version: main
            .updates
            .newer()
            .map(|l| l.version.clone())
            .or_else(|| Some(guesthouse_control::WINDOWS_VERSION.to_owned())),
        mcp_config_json,
        app_version: format!("Version {}", guesthouse_control::WINDOWS_VERSION),
    }
}

pub(super) fn report_vm(main: &Main) -> ReportVm {
    let r = &main.report;
    let mut machines = vec!["None (general)".to_owned()];
    let reportable: Vec<String> = super::reportable(main.machines()).map(|m| m.name.clone()).collect();
    let machine_index = r
        .machine
        .as_ref()
        .and_then(|sel| reportable.iter().position(|name| name == sel))
        .map(|i| i + 1)
        .unwrap_or(0);
    machines.extend(reportable);

    let kinds: Vec<String> = ProblemKind::ALL.iter().map(|k| k.label().to_owned()).collect();
    let kind_index = ProblemKind::ALL.iter().position(|k| *k == r.kind).unwrap_or(0);

    let (stage_label, is_ready, sent_id, busy, done_message, error, logs_preview) = match &r.stage {
        ReportStage::Writing { problem } => {
            ("Write details".into(), false, None, false, None, problem.clone(), String::new())
        }
        ReportStage::Preparing => {
            ("Preparing diagnostics...".into(), false, None, true, None, None, String::new())
        }
        ReportStage::Ready(ready) => {
            let done = ready
                .id
                .as_ref()
                .map(|id| format!("Report uploaded (ID: {id}). You can open a GitHub issue referencing it."))
                .or_else(|| ready.saved.as_ref().map(|p| format!("Saved bundle to {p}")));
            (
                "Bundle ready".into(),
                true,
                ready.id.clone(),
                ready.sending,
                done,
                ready.problem.clone(),
                format!(
                    "Archive ready: {} ({} bytes)",
                    ready.prepared.archive.display(),
                    ready.prepared.bytes
                ),
            )
        }
    };

    ReportVm {
        open: main.page == Page::Report,
        machines,
        machine_index,
        kinds,
        kind_index,
        stage_label,
        note: r.what.clone(),
        contact: r.contact.clone(),
        logs_preview,
        is_ready,
        sent_id,
        busy,
        done_message,
        error,
    }
}

pub(super) fn dialog_vm(main: &Main) -> Option<DialogVm> {
    if let Some(name) = &main.deleting {
        return Some(DialogVm {
            title: format!("Delete {name}?"),
            body: format!("This permanently deletes {name} and its virtual disk."),
            confirm_label: "Delete Machine".into(),
            cancel_label: "Cancel".into(),
            destructive: true,
            confirm_enabled: true,
            kind: DialogKind::DeleteMachine(name.clone()),
        });
    }
    if let Some(run) = &main.force_ask {
        let from_inside = main
            .machines()
            .iter()
            .any(|machine| machine.name == run.machine && shuts_down_from_inside(machine));
        return Some(force_stop_dialog(&run.machine, from_inside));
    }
    if let Some(ask) = &main.snapshot_ask {
        return Some(DialogVm {
            title: if ask.revert {
                format!("Restore {}?", ask.label)
            } else {
                format!("Delete {}?", ask.label)
            },
            body: if ask.revert {
                format!(
                    "Revert {} back to snapshot {}? Later disk changes will be lost.",
                    ask.machine, ask.label
                )
            } else {
                format!("Permanently delete snapshot {} of {}?", ask.label, ask.machine)
            },
            confirm_label: if ask.revert { "Restore" } else { "Delete" }.into(),
            cancel_label: "Cancel".into(),
            destructive: true,
            confirm_enabled: true,
            kind: DialogKind::RollbackSnapshot { machine: ask.machine.clone(), snapshot: ask.label.clone() },
        });
    }
    if let Some(feature) = main.feature_ask {
        return Some(DialogVm {
            title: format!("Turn on {}?", feature.name()),
            body: feature.ask_words().into(),
            confirm_label: match feature {
                Feature::HyperV => "Turn On Hyper-V",
                Feature::HypervisorPlatform => "Turn On",
            }
            .into(),
            cancel_label: "Cancel".into(),
            destructive: false,
            confirm_enabled: true,
            kind: DialogKind::RestartComputer,
        });
    }
    if main.restart_ask {
        return Some(DialogVm {
            title: "Restart Windows now?".into(),
            body: "Close your open work first. Any unsaved files will be lost.".into(),
            confirm_label: "Restart Now".into(),
            cancel_label: "Cancel".into(),
            destructive: true,
            confirm_enabled: true,
            kind: DialogKind::RestartComputer,
        });
    }
    if main.install_ask {
        return Some(DialogVm {
            title: "Install update and stop running machines?".into(),
            body: "Installing the update stops the Guesthouse service and shuts down running machines."
                .into(),
            confirm_label: "Install Update".into(),
            cancel_label: "Cancel".into(),
            destructive: false,
            confirm_enabled: true,
            kind: DialogKind::RestartComputer,
        });
    }
    if let Some(ask) = &main.drive_confirm {
        let body = match &ask.found {
            None => "Looking at this PC's drives...".into(),
            Some(Err(why)) => why.clone(),
            Some(Ok(shown)) => format!(
                "{}\n{} reads and writes these partitions. Confirm only if they hold its system. If they don't, \
                 cancel: it won't start, and nothing on them changes.",
                shown.lines.join("\n"),
                ask.name
            ),
        };
        return Some(DialogVm {
            title: format!("Is this {}'s drive?", ask.name),
            body,
            confirm_label: "Confirm Drive".into(),
            cancel_label: "Cancel".into(),
            destructive: false,
            confirm_enabled: matches!(ask.found, Some(Ok(_))),
            kind: DialogKind::ConfirmDrive(ask.name.clone()),
        });
    }
    if let Some(ask) = &main.drive_ask {
        let ready = matches!(ask.plan, Some(Ok(_)));
        let body = match &ask.plan {
            None => "Asking the service what it would change...".into(),
            Some(Err(why)) => why.clone(),
            Some(Ok(plan)) => {
                let mut lines = vec![plan.check.line()];
                if !plan.boot_changes.is_empty() {
                    lines.push("Boot changes (EFI partition read-only):".into());
                    for item in &plan.boot_changes {
                        lines.push(format!("• {item}"));
                    }
                }
                if !plan.system_changes.is_empty() {
                    lines.push(if plan.remove {
                        "In the system (last change first):".into()
                    } else {
                        "In the system:".into()
                    });
                    for item in &plan.system_changes {
                        lines.push(format!("• {item}"));
                    }
                }
                lines.join("\n")
            }
        };
        return Some(DialogVm {
            title: if ask.remove {
                format!("Take Guesthouse out of {}'s system?", ask.name)
            } else {
                format!("Set up {}'s system for Guesthouse?", ask.name)
            },
            body,
            confirm_label: if ask.remove { "Remove it" } else { "Set it up" }.into(),
            cancel_label: "Cancel".into(),
            destructive: false,
            confirm_enabled: ready,
            kind: DialogKind::DriveSetup { name: ask.name.clone(), take_out: ask.remove },
        });
    }
    if main.bridge_ask {
        return Some(DialogVm {
            title: "Switch to bridged networking?".into(),
            body: "Binding the bridge switch to your network adapter can briefly interrupt host networking."
                .into(),
            confirm_label: "Save & Bridge".into(),
            cancel_label: "Cancel".into(),
            destructive: false,
            confirm_enabled: true,
            kind: DialogKind::RestartComputer,
        });
    }
    if let Some((_, dev_name)) = main.viewing.as_ref().and_then(|v| v.removing.as_ref()) {
        return Some(DialogVm {
            title: format!("Unpair {dev_name}?"),
            body: "This device will need a new PIN to connect again.".into(),
            confirm_label: "Unpair".into(),
            cancel_label: "Cancel".into(),
            destructive: true,
            confirm_enabled: true,
            kind: DialogKind::UnpairRemoteView(dev_name.clone()),
        });
    }
    None
}

fn force_stop_dialog(name: &str, from_inside: bool) -> DialogVm {
    let mut body = "This cuts the power. The guest gets no chance to save anything.".to_owned();
    if from_inside {
        body.push_str(" To shut it down safely, use its own menu or poweroff.");
    }
    DialogVm {
        title: format!("Force Stop {name}?"),
        body,
        confirm_label: "Force Stop".into(),
        cancel_label: "Cancel".into(),
        destructive: true,
        confirm_enabled: true,
        kind: DialogKind::ForceStop(name.to_owned()),
    }
}
