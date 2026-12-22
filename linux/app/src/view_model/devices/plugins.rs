//! The Plugins card: a row for each plugin on this PC, with how it stands on the machine shown and how
//! it runs, Turn On or Turn Off, its log, and Remove for the user's own, with the add row first. A plugin
//! that is on but waits for a new yes, or that this Guesthouse can't run, has both, so it can always be
//! turned off. Under a plugin that is on comes a row for each of its settings: a switch, chips, or a
//! field with Set. What a plugin says of itself is its own text, shown as plain text.

use crate::actions::devices::Asked;
use crate::actions::devices::plugins::{PluginFact, PluginsState};
use guesthouse_app_core::machine::Machine;
use guesthouse_plugins_core::{Run, Scope, Setting, SettingKind, SettingValue, Source};
use guesthouse_ui::areas::devices::{
    ButtonVm, CardVm, ChoiceVm, DevicesAction, DevicesChoice, DevicesField, DevicesRow, DevicesSwitch,
    FieldVm, NoteVm, QuestionVm, SwitchVm,
};

const NOTE: &str = "Only install plugins you trust. Their programs run with your Linux account’s access.";
const ADD_NOTE: &str = "Choose a ZIP to install on this machine, or add an unpacked folder.";

fn button(label: &str, action: DevicesAction, enabled: bool, destructive: bool) -> ButtonVm<DevicesAction> {
    ButtonVm { label: label.to_owned(), action, enabled, destructive }
}

fn row(fact: &PluginFact, free: bool) -> NoteVm<DevicesAction> {
    let manifest = &fact.on.entry.manifest;
    let id = manifest.id.clone();
    let runs_here = fact.on.enabled && fact.on.waits.is_none() && fact.on.unfit.is_none();
    let subtitle = match &fact.run {
        Some(run) if runs_here => run.sentence(),
        _ => fact.on.sentence(),
    };
    let mut buttons = Vec::new();
    if !runs_here {
        buttons.push(button(
            "Turn On",
            DevicesAction::PluginOn(id.clone()),
            free && fact.on.unfit.is_none(),
            false,
        ));
    }
    if fact.on.enabled {
        buttons.push(button("Turn Off", DevicesAction::PluginOff(id.clone()), free, false));
    }
    if manifest.run() != Run::Nothing {
        buttons.push(button("Log", DevicesAction::PluginLog(id.clone()), true, false));
    }
    if fact.license.is_some() {
        buttons.push(button("License", DevicesAction::PluginLicense(id.clone()), true, false));
    }
    if fact.on.entry.source == Source::Yours {
        buttons.push(button("Remove", DevicesAction::RemovePlugin(id.clone()), free, true));
    }
    NoteVm {
        id: format!("plugin-{id}"),
        title: format!("{} {}", manifest.name, manifest.version),
        subtitle,
        info: manifest.description.clone().unwrap_or_default(),
        block: None,
        buttons,
    }
}

/// The row of a plugin's setting, the card's `n`th, with its value on this machine, or what is typed in
/// its field.
fn setting_row(
    machine: &Machine,
    fact: &PluginFact,
    setting: &Setting,
    n: u16,
    state: &PluginsState,
    free: bool,
) -> DevicesRow {
    let title = setting.label.clone();
    let subtitle = match setting.scope {
        Scope::Machine => "For this machine".to_owned(),
        Scope::App => "For every machine".to_owned(),
    };
    let value = fact.on.settings.get(&setting.key).unwrap_or(&setting.default);
    match (setting.kind, value) {
        (SettingKind::Toggle, value) => DevicesRow::Switch(SwitchVm {
            key: DevicesSwitch::PluginSetting(n),
            title,
            subtitle,
            info: String::new(),
            on: *value == SettingValue::Toggle(true),
            can_edit: free,
        }),
        (SettingKind::Choice, value) => DevicesRow::Choice(ChoiceVm {
            key: DevicesChoice::PluginSetting(n),
            title,
            subtitle,
            info: String::new(),
            labels: setting.choices.clone(),
            chosen: setting
                .choices
                .iter()
                .position(|choice| SettingValue::Text(choice.clone()) == *value)
                .unwrap_or(0),
            can_edit: free,
        }),
        (SettingKind::Number | SettingKind::Text, value) => {
            let field = DevicesField::PluginSetting(n);
            let typed = state.typed.as_ref().filter(|typed| {
                typed.machine == machine.id
                    && typed.plugin == fact.on.entry.manifest.id
                    && typed.key == setting.key
            });
            let saved = match value {
                SettingValue::Number(number) => number.to_string(),
                SettingValue::Text(text) => guesthouse_basics::text::shown(text, false),
                SettingValue::Toggle(_) => String::new(),
            };
            DevicesRow::Field(FieldVm {
                field,
                title,
                subtitle,
                info: String::new(),
                value: typed.map_or(saved, |typed| typed.text.clone()),
                placeholder: String::new(),
                button: button("Set", DevicesAction::Take(field), free, false),
                error: None,
            })
        }
    }
}

fn question(machine: &Machine, asked: &Asked) -> Option<QuestionVm> {
    match asked {
        Asked::InstallZip { name, sentences, .. } => Some(QuestionVm {
            id: "plugin-zip-consent".to_owned(),
            title: format!("Install {name} for {}?", machine.name),
            body: sentences.join("\n"),
            block: None,
            confirm: Some(("Install and Turn On".to_owned(), false)),
        }),
        Asked::PluginConsent { name, sentences, .. } => Some(QuestionVm {
            id: "plugin-consent".to_owned(),
            title: format!("Turn On {name} for {}?", machine.name),
            body: sentences.join("\n"),
            block: None,
            confirm: Some(("Turn On".to_owned(), false)),
        }),
        Asked::RemovePlugin { name, .. } => Some(QuestionVm {
            id: "plugin-remove".to_owned(),
            title: format!("Remove {name}?"),
            body: "It goes from every machine, and your copy of it is deleted.".to_owned(),
            block: None,
            confirm: Some(("Remove".to_owned(), true)),
        }),
        _ => None,
    }
}

/// The card, once what is on the shelf has been read for this machine.
pub fn card(machine: &Machine, state: &PluginsState, asked: Option<&Asked>) -> Option<CardVm<DevicesRow>> {
    // The host discovers plugins on demand. Keep the tab reachable on the
    // first visit, before the first read for this machine has finished.
    let Some(facts) = state.facts.as_ref().filter(|facts| facts.machine == machine.id) else {
        return Some(CardVm {
            title: "Plugins".to_owned(),
            note: "Looking for plugins…".to_owned(),
            rows: Vec::new(),
        });
    };
    let free = !state.changing && asked.is_none();
    let mut rows: Vec<DevicesRow> = Vec::new();
    let add = DevicesRow::Note(NoteVm {
        id: "plugin-add".to_owned(),
        title: "Add a Plugin".to_owned(),
        subtitle: ADD_NOTE.to_owned(),
        info: String::new(),
        block: None,
        buttons: vec![
            button("Choose ZIP", DevicesAction::AddPluginZip, free, false),
            button("Choose Folder", DevicesAction::AddPlugin, free, false),
        ],
    });
    match (asked, asked.and_then(|asked| question(machine, asked))) {
        (Some(Asked::InstallZip { license, permissions, trust, .. }), Some(question)) => {
            rows.push(DevicesRow::PluginReview {
                trust: *trust,
                question,
                license: license.as_ref().map(|_| DevicesAction::PluginZipLicense),
                permissions: permissions.iter().map(|p| p.title).collect(),
            });
        }
        (Some(Asked::PluginConsent { id, permissions, trust, .. }), Some(question)) => {
            let licensed = facts.plugins.iter().any(|p| p.on.entry.manifest.id == *id && p.license.is_some());
            rows.push(DevicesRow::PluginReview {
                trust: *trust,
                question,
                license: licensed.then(|| DevicesAction::PluginLicense(id.clone())),
                permissions: permissions.iter().map(|p| p.title).collect(),
            });
        }
        (_, question) => {
            rows.push(add);
            rows.extend(question.map(DevicesRow::Question));
        }
    }
    let mut n: u16 = 0;
    // In the order of `setting_rows`, which finds a row again by its index.
    for fact in &facts.plugins {
        let manifest = &fact.on.entry.manifest;
        let id = manifest.id.clone();
        let expandable = fact.on.enabled && fact.on.unfit.is_none() && !manifest.settings.is_empty();
        let expanded = state.expanded.contains(&(machine.id.clone(), id.clone()));
        let note = row(fact, free);
        if expandable {
            rows.push(DevicesRow::PluginHeader { note, id, expanded });
            if !expanded {
                // Row actions use indices into the full settings list, including
                // collapsed groups. Keep subsequent plugins at their own indices.
                n += manifest.settings.len() as u16;
                continue;
            }
        } else {
            rows.push(DevicesRow::Note(note));
        }
        for setting in
            fact.on.entry.manifest.settings.iter().filter(|_| fact.on.enabled && fact.on.unfit.is_none())
        {
            rows.push(setting_row(machine, fact, setting, n, state, free));
            n += 1;
        }
        if fact.remembered || (fact.on.enabled && fact.on.unfit.is_none()) {
            rows.push(DevicesRow::PluginTrust {
                id: fact.on.entry.manifest.id.clone(),
                trusted: fact.remembered,
                editable: free,
            });
        }
    }
    for (n, problem) in facts.problems.iter().enumerate() {
        let shown = guesthouse_basics::text::shown(problem, false);
        rows.push(DevicesRow::Note(NoteVm {
            id: format!("plugin-problem-{n}"),
            title: "Not a plugin".to_owned(),
            subtitle: shown,
            info: String::new(),
            block: None,
            buttons: Vec::new(),
        }));
    }
    Some(CardVm { title: "Plugins".to_owned(), note: NOTE.to_owned(), rows })
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_app_core::plugins::OnMachine;
    use guesthouse_plugins_core::{AskAgain, Entry, Manifest};

    fn buttons(enabled: bool, waits: Option<AskAgain>, unfit: Option<&str>) -> Vec<(String, bool)> {
        let text = "api = 1\nid = \"watcher\"\nname = \"Watcher\"\nversion = \"1.0.0\"\nrun = \"external\"\n";
        let manifest = Manifest::parse(text).unwrap();
        let entry = Entry { source: Source::App, folder: "/p/watcher".into(), manifest };
        let on = OnMachine {
            entry,
            enabled,
            waits,
            unfit: unfit.map(str::to_owned),
            folder_sha256: Some("0".repeat(64)),
            settings: Default::default(),
        };
        let row = row(&PluginFact { remembered: false, on, run: None, license: None }, true);
        row.buttons
            .into_iter()
            .filter(|button| button.label.starts_with("Turn"))
            .map(|button| (button.label, button.enabled))
            .collect()
    }

    #[test]
    fn a_plugin_that_is_on_can_always_be_turned_off() {
        let turn = |label: &str, enabled: bool| (label.to_owned(), enabled);
        assert_eq!(buttons(false, None, None), [turn("Turn On", true)]);
        assert_eq!(buttons(false, Some(AskAgain::NotAdded), None), [turn("Turn On", true)]);
        assert_eq!(buttons(true, None, None), [turn("Turn Off", true)]);
        assert_eq!(
            buttons(true, Some(AskAgain::Changed), None),
            [turn("Turn On", true), turn("Turn Off", true)],
            "one that waits for a new yes asks it, or goes off"
        );
        assert_eq!(
            buttons(true, None, Some("Watcher needs Guesthouse 9.0 or newer, and this is 0.20.1.")),
            [turn("Turn On", false), turn("Turn Off", true)],
            "one this Guesthouse can't run still goes off"
        );
    }
}
