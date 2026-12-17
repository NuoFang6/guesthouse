//! What a machine has agreed to and runs: each plugin's state on it, turning one on (which asks the user
//! first when they haven't agreed to it as it is), turning one off, setting one of its settings, and
//! starting the plugins' program for a running machine. The machine's file is `guesthouse_plugins_core`'s `plugins.json`, beside
//! `machine.json`, which an import never takes and a copy doesn't keep: each machine asks for itself.

use super::payloads::take_out_now;
use super::process::{pid, start};
use super::shelf::listing;
use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::machine::{Kind, Machine};
use crate::processes::running_machine;
use crate::slots;
use guesthouse_daemon::slot::Slot;
use guesthouse_plugins_core::{
    AppPlugins, AskAgain, Capability, Entry, Listing, MachinePlugins, Manifest, Run, Scope, SettingValue,
    folder_sha256, sentences, settings_now,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// This Guesthouse's version, which a plugin may need a newer one than.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// One plugin of the shelf as it stands on a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnMachine {
    pub entry: Entry,
    /// The user turned it on for the machine.
    pub enabled: bool,
    /// Why it waits for the user to say yes before it runs here, if it does.
    pub waits: Option<AskAgain>,
    /// Why this Guesthouse can't run it, if it can't: guest, version or folder problem.
    pub unfit: Option<String>,
    /// The SHA-256 of its folder as read, which a yes to what it asks is for, or None when the folder
    /// can't be read.
    pub folder_sha256: Option<String>,
    /// Each of its settings' values on this machine, by key.
    pub settings: BTreeMap<String, SettingValue>,
}

impl OnMachine {
    /// What its row says of it on this machine, before its program says anything.
    pub fn sentence(&self) -> String {
        if let Some(unfit) = &self.unfit {
            return unfit.clone();
        }
        match (&self.waits, self.enabled) {
            (Some(AskAgain::NotAdded), _) | (None, false) => "Off for this machine.".to_owned(),
            (Some(waits), _) => waits.sentence(&self.entry.manifest.name),
            (None, true) if self.entry.manifest.run() == Run::Nothing => "On.".to_owned(),
            (None, true) => "On. It runs while the machine does.".to_owned(),
        }
    }
}

/// The same check before review, before granting access and whenever a plugin would run.
pub fn compatible(machine: &Machine, manifest: &Manifest) -> Result<()> {
    manifest.fits_guesthouse(VERSION)?;
    manifest.fits_guest(os_word(machine))?;
    if manifest.guest.windows.is_some() && machine.kind != Kind::Windows {
        return Err(Failure("This plugin requires a Windows machine.".into()));
    }
    Ok(())
}

/// Each plugin of the listing, as it stands on this machine.
pub fn on_machine(context: &Context, machine: &Machine, listing: &Listing) -> Vec<OnMachine> {
    let record = MachinePlugins::read(&machine.folder(context));
    let app = AppPlugins::read(&context.paths.plugin_settings());
    listing
        .entries
        .iter()
        .map(|entry| {
            let agreed = record.plugins.get(&entry.manifest.id);
            let mut unfit = compatible(machine, &entry.manifest).err().map(|failure| failure.0);
            let sha256 = match folder_sha256(&entry.folder) {
                Ok(sha256) => Some(sha256),
                Err(failure) => {
                    unfit = unfit.or(Some(failure.0));
                    None
                }
            };
            let waits = match (agreed, &sha256) {
                (None, _) => Some(AskAgain::NotAdded),
                (Some(_), Some(sha256)) => record.asks_again(&entry.manifest, sha256),
                (Some(_), None) => None,
            };
            OnMachine {
                entry: entry.clone(),
                enabled: agreed.is_some_and(|agreed| agreed.enabled),
                waits,
                unfit,
                folder_sha256: sha256,
                settings: settings_now(&entry.manifest, &app, &record),
            }
        })
        .collect()
}

/// A plugin a machine runs: on, agreed to as it is and made for this Guesthouse, with what it was
/// granted and its settings now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runnable {
    pub entry: Entry,
    pub granted: Vec<Capability>,
    pub settings: BTreeMap<String, SettingValue>,
    pub folder_sha256: String,
}

/// What a running machine runs here, by the files as they are: each plugin it has on with a program of
/// its own or one the user starts. One that only has a payload for the guest has nothing to run here.
pub fn runnable(context: &Context, machine: &Machine) -> Vec<Runnable> {
    let mut found = agreed_as_is(context, machine);
    found.retain(|run| run.entry.manifest.run() != Run::Nothing);
    found
}

/// Every plugin the machine has on and agreed to as it is, by the files as they are.
pub fn agreed_as_is(context: &Context, machine: &Machine) -> Vec<Runnable> {
    let record = MachinePlugins::read(&machine.folder(context));
    let app = AppPlugins::read(&context.paths.plugin_settings());
    let listing = listing(context);
    let mut found = Vec::new();
    for (id, agreed) in record.plugins.iter().filter(|(_, agreed)| agreed.enabled) {
        let Some(entry) = listing.find(id) else { continue };
        let manifest = &entry.manifest;
        if compatible(machine, manifest).is_err() {
            continue;
        }
        let Ok(sha256) = folder_sha256(&entry.folder) else { continue };
        if record.asks_again(manifest, &sha256).is_some() {
            continue;
        }
        let granted = manifest
            .capabilities()
            .into_iter()
            .filter(|wanted| agreed.granted.iter().any(|word| word == wanted.word()));
        found.push(Runnable {
            entry: entry.clone(),
            granted: granted.collect(),
            settings: settings_now(manifest, &app, &record),
            folder_sha256: sha256,
        });
    }
    found
}

/// Whether the machine's daemon serves a mirror for a plugin: a Windows machine that runs a plugin
/// granted `watch-screen`. It counts from the machine's next start.
pub fn wants_mirror(context: &Context, machine: &Machine) -> bool {
    machine.kind == Kind::Windows
        && runnable(context, machine).iter().any(|run| run.granted.contains(&Capability::WatchScreen))
}

/// What turning a plugin on did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enabling {
    /// It is on.
    Done,
    /// The user hasn't agreed to it as it is: what it asks, in sentences, why it asks now, and the
    /// SHA-256 of the folder the sentences were made from, which a yes to them names. Nothing changed.
    Asks { why: AskAgain, sentences: Vec<String>, sha256: String },
}

/// Turns the plugin on for the machine. When the user hasn't agreed to it as it is, this changes nothing
/// and says what it asks, unless `agreed` is the SHA-256 of the folder whose sentences the user has just
/// said yes to and the folder is still that one: a plugin that changed while they were asked asks
/// again, with what it asks now. A running machine starts it at once.
pub fn enable(context: &Context, machine: &Machine, id: &str, agreed: Option<&str>) -> Result<Enabling> {
    let listing = listing(context);
    let Some(entry) = listing.find(id) else {
        return Err(Failure(format!("There is no plugin called {id}.")));
    };
    compatible(machine, &entry.manifest)?;
    let sha256 = folder_sha256(&entry.folder)?;
    let folder = machine.folder(context);
    let mut record = MachinePlugins::read(&folder);
    match record.asks_again(&entry.manifest, &sha256) {
        None => {
            if let Some(kept) = record.plugins.get_mut(id) {
                kept.enabled = true;
            }
        }
        Some(_) if agreed == Some(sha256.as_str()) => record.agree(&entry.manifest, &sha256),
        Some(why) => return Ok(Enabling::Asks { why, sentences: sentences(&entry.manifest), sha256 }),
    }
    record.write(&folder)?;
    if let Some((number, _)) = running_machine(context, machine) {
        apply(context, machine, slots::number(number))?;
    }
    Ok(Enabling::Done)
}

/// Turns the plugin off for the machine, keeping what the user agreed to. A running machine ends it,
/// and its payload is taken out of the guest at once; one that is off has it taken out at its next start.
pub fn disable(context: &Context, machine: &Machine, id: &str) -> Result<()> {
    let folder = machine.folder(context);
    let mut record = MachinePlugins::read(&folder);
    match record.plugins.get_mut(id) {
        Some(agreed) if agreed.enabled => agreed.enabled = false,
        _ => return Err(Failure(format!("{id} is not on for {}.", machine.name))),
    }
    record.write(&folder)?;
    take_out_now(context, machine, id);
    Ok(())
}

/// Sets one of the plugin's settings from what a person typed, once its row takes it: for this machine
/// in its `plugins.json`, or for every machine in the app's file, as the row's scope says. A running
/// machine's plugin is told its settings again at once. Says the value, and whose it is.
pub fn set_setting(
    context: &Context,
    machine: &Machine,
    id: &str,
    key: &str,
    text: &str,
) -> Result<(SettingValue, Scope)> {
    let listing = listing(context);
    let Some(entry) = listing.find(id) else {
        return Err(Failure(format!("There is no plugin called {id}.")));
    };
    compatible(machine, &entry.manifest)?;
    let name = &entry.manifest.name;
    let Some(setting) = entry.manifest.setting(key) else {
        let key = guesthouse_basics::text::shown(key, false);
        return Err(Failure(format!("{name} has no setting called {key}.")));
    };
    let value = setting.value_from_text(text)?;
    match setting.scope {
        Scope::Machine => {
            let folder = machine.folder(context);
            let mut record = MachinePlugins::read(&folder);
            let Some(agreed) = record.plugins.get_mut(id) else {
                return Err(Failure(format!(
                    "{name} hasn't been added to {}, so it keeps nothing for it yet.",
                    machine.name
                )));
            };
            agreed.settings.insert(key.to_owned(), value.clone());
            record.write(&folder)?;
        }
        Scope::App => {
            let file = context.paths.plugin_settings();
            let mut app = AppPlugins::read(&file);
            app.settings.entry(id.to_owned()).or_default().insert(key.to_owned(), value.clone());
            app.write(&file)?;
        }
    }
    Ok((value, setting.scope))
}

/// Starts the plugins' program for a machine running in `slot` that has a plugin with something to run,
/// unless it runs already. Whether each plugin is agreed to as it is, the program finds out itself.
/// True when it runs for the machine.
pub fn apply(context: &Context, machine: &Machine, slot: Slot) -> Result<bool> {
    let record = MachinePlugins::read(&machine.folder(context));
    let listing = listing(context);
    let any = record.plugins.iter().any(|(id, agreed)| {
        agreed.enabled
            && listing.find(id).is_some_and(|entry| {
                entry.manifest.run() != Run::Nothing && compatible(machine, &entry.manifest).is_ok()
            })
    });
    if !any {
        return Ok(false);
    }
    if pid(context, Some(slot)).is_none() {
        start(context, slot, &machine.id)?;
    }
    Ok(true)
}

/// What a plugin's program wrote on this machine, the newest run's.
pub fn log_file(context: &Context, machine: &str, plugin: &str) -> PathBuf {
    context.paths.plugin_logs(machine).join(format!("{plugin}.log"))
}

/// The machine's system as a plugin is told it.
pub fn os_word(machine: &Machine) -> &'static str {
    match machine.kind {
        Kind::Windows => "windows",
        Kind::Linux => "ubuntu",
        Kind::Plain if machine.macos() => "macos",
        Kind::Plain if machine.android() => "android",
        Kind::Plain => "plain",
    }
}
