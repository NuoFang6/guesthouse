//! What a machine keeps of its plugins, in `plugins.json` beside `machine.json`, as `recipe.json` and
//! `remote-access.json` sit, so an older build still reads the machine. For each plugin: whether it is
//! on, the capabilities the user granted, and the SHA-256 of the plugin's folder when they said yes, so
//! a plugin changed since is never run unseen. Settings scoped to the app are kept once, in a file of
//! the app's. Where that file is, and how a folder's SHA-256 is taken, is the host's.

use crate::capability::Capability;
use crate::consent::and_list;
use crate::failure::Result;
use crate::manifest::Manifest;
use crate::setting::{Scope, SettingValue};
use guesthouse_basics::json_file::write_json;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const MACHINE_FILE: &str = "plugins.json";
pub const APP_FILE: &str = "plugin-settings.json";

/// One plugin on one machine, as the user agreed to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreed {
    pub enabled: bool,
    pub version: String,
    pub folder_sha256: String,
    /// Words, so a capability a newer build granted is kept as it is, and grants nothing here.
    pub granted: Vec<String>,
    /// The machine's own values, by key. A value its row no longer takes is passed over for the default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, SettingValue>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachinePlugins {
    /// By plugin id.
    #[serde(default)]
    pub plugins: BTreeMap<String, Agreed>,
    /// Plugins taken off the machine whose payload is still in its guest, by id. Guesthouse removes
    /// each from the guest at the machine's next start, then drops it from here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_from_guest: Vec<String>,
}

/// The values of settings scoped to the app, by plugin id and then by key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPlugins {
    #[serde(default)]
    pub settings: BTreeMap<String, BTreeMap<String, SettingValue>>,
}

/// Why a plugin waits for the user to say yes before it runs on a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskAgain {
    NotAdded,
    /// It asks for more than the user granted.
    AsksForMore(Vec<Capability>),
    /// Its folder is not the one the user said yes to.
    Changed,
}

impl AskAgain {
    pub fn sentence(&self, name: &str) -> String {
        match self {
            Self::NotAdded => format!("{name} hasn't been added to this machine."),
            Self::AsksForMore(more) => {
                let words: Vec<String> = more.iter().map(|capability| capability.word().to_owned()).collect();
                format!(
                    "{name} now asks for {} as well, so it waits for you to say yes again.",
                    and_list(&words)
                )
            }
            Self::Changed => {
                format!("{name} has changed since you said yes to it, so it waits for you to say yes again.")
            }
        }
    }
}

impl Agreed {
    /// Keep removal tied to the original grant even if a package update
    /// drops the guest component before the old version has been removed.
    pub fn had_payload(&self) -> bool {
        self.granted.iter().any(|word| word == Capability::GuestInstall.word())
    }
}

impl MachinePlugins {
    pub fn read(folder: &Path) -> Self {
        read_or_default(&folder.join(MACHINE_FILE))
    }

    /// Report only enabled IDs and the versions consented to on this machine.
    pub fn enabled_versions(&self) -> impl Iterator<Item = (&str, String)> {
        self.plugins.iter().filter(|(_, record)| record.enabled).map(|(id, record)| {
            let id = if crate::shape::id_problem(id).is_none() { id } else { "(invalid ID)" };
            let version = crate::shape::Version::parse(&record.version)
                .map_or_else(|| "(unknown version)".to_owned(), |v| v.to_string());
            (id, version)
        })
    }

    pub fn write(&self, folder: &Path) -> Result<()> {
        Ok(write_json(&folder.join(MACHINE_FILE), self)?)
    }

    /// Why the plugin can't run on this machine as it is, or `None` when the user agreed to all of it.
    pub fn asks_again(&self, manifest: &Manifest, folder_sha256: &str) -> Option<AskAgain> {
        let Some(agreed) = self.plugins.get(&manifest.id) else { return Some(AskAgain::NotAdded) };
        let more: Vec<Capability> = manifest
            .capabilities()
            .into_iter()
            .filter(|capability| !agreed.granted.iter().any(|word| word == capability.word()))
            .collect();
        if !more.is_empty() {
            return Some(AskAgain::AsksForMore(more));
        }
        (agreed.folder_sha256 != folder_sha256).then_some(AskAgain::Changed)
    }

    /// The user said yes to the plugin as it is: it is on, with what it asks for, and keeps its values.
    pub fn agree(&mut self, manifest: &Manifest, folder_sha256: &str) {
        let previous = self.plugins.remove(&manifest.id);
        if previous.as_ref().is_some_and(Agreed::had_payload) && manifest.guest.windows.is_none() {
            self.queue_removal(&manifest.id);
        }
        let settings = previous.map(|agreed| agreed.settings).unwrap_or_default();
        let agreed = Agreed {
            enabled: true,
            version: manifest.version.clone(),
            folder_sha256: folder_sha256.to_owned(),
            granted: manifest.capabilities().iter().map(|capability| capability.word().to_owned()).collect(),
            settings,
        };
        self.plugins.insert(manifest.id.clone(), agreed);
        if manifest.guest.windows.is_some() {
            self.remove_from_guest.retain(|id| *id != manifest.id);
        }
    }

    /// Takes the plugin off the machine. A plugin that installed a payload leaves it to be removed from
    /// the guest at the next start, or now, by the host, if the machine is running.
    pub fn take_off(&mut self, manifest: &Manifest) {
        if self.plugins.remove(&manifest.id).is_some_and(|previous| previous.had_payload()) {
            self.queue_removal(&manifest.id);
        }
    }

    fn queue_removal(&mut self, id: &str) {
        if !self.remove_from_guest.iter().any(|kept| kept == id) {
            self.remove_from_guest.push(id.to_owned());
        }
    }
}

impl AppPlugins {
    pub fn read(file: &Path) -> Self {
        read_or_default(file)
    }

    pub fn write(&self, file: &Path) -> Result<()> {
        Ok(write_json(file, self)?)
    }
}

/// A file that can't be read is no file: a machine whose plugin file is broken runs no plugins until
/// the user adds them again, which is the safe way to be wrong.
fn read_or_default<T: Default + serde::de::DeserializeOwned>(file: &Path) -> T {
    let text = fs::read_to_string(file).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// Each of the plugin's settings as it is now on this machine: the value kept for its scope if its row
/// still takes it, else the row's default.
pub fn settings_now(
    manifest: &Manifest,
    app: &AppPlugins,
    machine: &MachinePlugins,
) -> BTreeMap<String, SettingValue> {
    let app_values = app.settings.get(&manifest.id);
    let machine_values = machine.plugins.get(&manifest.id).map(|agreed| &agreed.settings);
    manifest
        .settings
        .iter()
        .map(|setting| {
            let kept = match setting.scope {
                Scope::App => app_values,
                Scope::Machine => machine_values,
            };
            let value = kept
                .and_then(|values| values.get(&setting.key))
                .filter(|value| setting.fits(value))
                .unwrap_or(&setting.default);
            (setting.key.clone(), value.clone())
        })
        .collect()
}
