//! A plugin's `plugin.toml`, read and checked. Everything a manifest can say is here, with the limits
//! that keep a mistake or a hostile file from reaching the user's consent, a machine or a guest as
//! anything but plain data. A key this build doesn't know is refused with its name, as is a manifest
//! made for another version of the plugin API, which is read no further.

use crate::capability::Capability;
use crate::failure::{Failure, Result};
use crate::guest::Guest;
use crate::parts::{GuestPort, PortKind, UsbMatch, check_ports, check_usb};
use crate::setting::{Setting, check_settings};
use crate::shape::{
    DESCRIPTION_LONGEST, NAME_LONGEST, Version, id_problem, path_problem, plain_line, shown, version_problem,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The plugin API this build speaks. A manifest says which it was made for, and another is refused.
pub const API_VERSION: u32 = 1;
pub const MANIFEST_FILE: &str = "plugin.toml";
/// `run` for a plugin whose program the user starts themselves, and which connects to Guesthouse.
pub const EXTERNAL: &str = "external";
pub(crate) const FILE_LONGEST: usize = 64 * 1024;

/// What runs on this PC for a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run<'a> {
    /// Nothing: Guesthouse only installs its payload in the guest.
    Nothing,
    /// A program in the plugin's folder, which Guesthouse starts with the machine and stops with it.
    Program(&'a str),
    /// A program the user runs themselves, which connects to Guesthouse as this plugin.
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub api: u32,
    /// Names the plugin's folder, its services and ports in the guest, and its line in a machine's file.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub version: String,
    /// The oldest Guesthouse it works with, when that is newer than the first to speak its API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_guesthouse: Option<String>,
    /// Guest systems the plugin supports. Omit for any guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<Vec<String>>,
    /// A path in the plugin's folder, or `external`. Left out for a plugin that only has a payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// Each a word of [`Capability`], checked, so [`Manifest::capabilities`] has them all.
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, rename = "guest_port", skip_serializing_if = "Vec::is_empty")]
    pub guest_ports: Vec<GuestPort>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usb_devices: Vec<UsbMatch>,
    #[serde(default, rename = "usb_profile", skip_serializing_if = "Vec::is_empty")]
    pub usb_profiles: Vec<crate::usb::Profile>,
    #[serde(default, rename = "setting", skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<Setting>,
    #[serde(default, skip_serializing_if = "Guest::is_empty")]
    pub guest: Guest,
}

fn guest_name(os: &str) -> Result<&'static str> {
    match os {
        "windows" => Ok("Windows"),
        "ubuntu" => Ok("Ubuntu"),
        "macos" => Ok("macOS"),
        "android" => Ok("Android"),
        "plain" => Ok("a plain guest"),
        _ => Err(Failure::new("Choose targets from windows, ubuntu, macos, android and plain.")),
    }
}

impl Manifest {
    /// Uses the same guest identifiers as the machine event.
    pub fn fits_guest(&self, os: &str) -> Result<()> {
        let Some(targets) = &self.targets else { return Ok(()) };
        if targets.iter().any(|target| target == os) {
            return Ok(());
        }
        let names = targets.iter().map(|target| guest_name(target)).collect::<Result<Vec<_>>>()?;
        Err(Failure(format!("Requires {}.", names.join(" or "))))
    }

    /// Reads a manifest from its text and checks all of it, so that nothing past here has to.
    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > FILE_LONGEST {
            return Err(Failure(format!("A plugin's manifest is at most {} KiB.", FILE_LONGEST / 1024)));
        }
        // The API's version is read alone first: a manifest for another one may have keys this build
        // has never heard of, and saying so would hide the real reason.
        let table: toml::Table =
            toml::from_str(text).map_err(|error| Failure(plain_toml_error(text, &error)))?;
        match table.get("api").and_then(toml::Value::as_integer) {
            Some(api) if api == i64::from(API_VERSION) => {}
            Some(api) => {
                return Err(Failure(format!(
                    "The plugin is made for plugin API {api}, and this Guesthouse speaks {API_VERSION}."
                )));
            }
            None => {
                return Err(Failure(format!(
                    "The plugin's manifest has no api, the version of the plugin API it is made for. \
                     This Guesthouse speaks {API_VERSION}."
                )));
            }
        }
        let manifest: Self = toml::from_str(text).map_err(|error| Failure(plain_toml_error(text, &error)))?;
        manifest.check()?;
        Ok(manifest)
    }

    /// Checks what a manifest says. A manifest read back from a machine's agreed copy goes through this too.
    pub fn check(&self) -> Result<()> {
        if self.api != API_VERSION {
            return Err(Failure(format!(
                "The plugin is made for plugin API {}, and this Guesthouse speaks {API_VERSION}.",
                self.api
            )));
        }
        if let Some(problem) = id_problem(&self.id) {
            return Err(Failure(problem));
        }
        plain_line("name", &self.name, NAME_LONGEST)?;
        if let Some(description) = &self.description {
            plain_line("description", description, DESCRIPTION_LONGEST)?;
        }
        if let Some(targets) = &self.targets {
            if targets.is_empty() {
                return Err(Failure::new("List at least one guest in targets, or omit it for any guest."));
            }
            let mut seen = BTreeSet::new();
            for target in targets {
                guest_name(target)?;
                if !seen.insert(target) {
                    return Err(Failure(format!("The plugin lists {target} twice in targets.")));
                }
            }
        }
        let versions =
            [("version", Some(&self.version)), ("needs_guesthouse", self.needs_guesthouse.as_ref())];
        for (what, version) in versions {
            if let Some(problem) = version.and_then(|version| version_problem(what, version)) {
                return Err(Failure(problem));
            }
        }
        if let Some(run) = &self.run
            && run != EXTERNAL
            && let Some(problem) = path_problem("run", run)
        {
            return Err(Failure(problem));
        }
        let capabilities = self.check_capabilities()?;
        let declared = [
            (Capability::GuestPort, !self.guest_ports.is_empty(), "[[guest_port]]"),
            (Capability::UsbProvider, !self.usb_profiles.is_empty(), "[[usb_profile]]"),
            (Capability::UsbDevices, !self.usb_devices.is_empty(), "[[usb_devices]]"),
            (Capability::GuestInstall, self.guest.windows.is_some(), "[guest.windows]"),
        ];
        for (capability, has_list, list) in declared {
            let word = capability.word();
            match (capabilities.contains(&capability), has_list) {
                (true, false) => {
                    return Err(Failure(format!("The plugin asks for {word}, and has no {list} for it.")));
                }
                (false, true) => {
                    return Err(Failure(format!("The plugin has {list}, which is used only with {word}.")));
                }
                _ => {}
            }
        }
        check_ports(&self.guest_ports)?;
        check_usb(&self.usb_devices)?;
        crate::usb::check(&self.usb_profiles)?;
        if capabilities.contains(&Capability::UsbProvider) && capabilities.contains(&Capability::UsbDevices) {
            return Err(Failure::new(
                "A read-only USB provider cannot also request physical USB attachment.",
            ));
        }
        check_settings(&self.settings)?;
        if let Some(windows) = &self.guest.windows {
            if self.targets.as_ref().is_some_and(|targets| targets.iter().any(|os| os != "windows")) {
                return Err(Failure::new("A Windows payload can only target windows."));
            }
            let tcp: BTreeSet<&str> = self
                .guest_ports
                .iter()
                .filter(|port| port.kind == PortKind::Tcp)
                .map(|port| port.name.as_str())
                .collect();
            windows.check(&tcp)?;
        }
        for profile in &self.usb_profiles {
            if let Some(program) = &profile.driver_installer
                && !self.guest.windows.as_ref().is_some_and(|windows| {
                    windows.run_once.iter().any(|installer| &installer.program == program)
                })
            {
                return Err(Failure::new(
                    "A USB driver installer must name a run_once program in the plugin's Windows payload.",
                ));
            }
        }
        Ok(())
    }

    fn check_capabilities(&self) -> Result<BTreeSet<Capability>> {
        let mut capabilities = BTreeSet::new();
        for word in &self.capabilities {
            let Some(capability) = Capability::from_word(word) else {
                return Err(Failure(format!(
                    "\"{}\" is not a capability this Guesthouse knows. A newer Guesthouse may know it.",
                    shown(word)
                )));
            };
            if !capabilities.insert(capability) {
                return Err(Failure(format!("The plugin asks for {word} twice.")));
            }
            if capability.needs_a_program() && self.run.is_none() {
                return Err(Failure(format!(
                    "The plugin asks for {word}, which only its program can use, and it has no run."
                )));
            }
        }
        Ok(capabilities)
    }

    pub fn run(&self) -> Run<'_> {
        match self.run.as_deref() {
            None => Run::Nothing,
            Some(EXTERNAL) => Run::External,
            Some(program) => Run::Program(program),
        }
    }

    /// What it asks for, in the manifest's order. Every word was checked when it was read.
    pub fn capabilities(&self) -> Vec<Capability> {
        self.capabilities.iter().filter_map(|word| Capability::from_word(word)).collect()
    }

    pub fn setting(&self, key: &str) -> Option<&Setting> {
        self.settings.iter().find(|setting| setting.key == key)
    }

    pub fn guest_port(&self, name: &str) -> Option<&GuestPort> {
        self.guest_ports.iter().find(|port| port.name == name)
    }

    /// Whether it works with the Guesthouse whose version is `running`.
    pub fn fits_guesthouse(&self, running: &str) -> Result<()> {
        let (Some(needed), Some(running)) =
            (self.needs_guesthouse.as_deref().and_then(Version::parse), Version::parse(running))
        else {
            return Ok(());
        };
        if needed > running {
            return Err(Failure(format!(
                "{} needs Guesthouse {needed} or newer, and this is {running}.",
                self.name
            )));
        }
        Ok(())
    }
}

/// The reason, for a person, and the line it is on. serde's words for a key or a word it doesn't
/// know are said again in Guesthouse's. They hold the manifest's own text, which is shown with each
/// hidden character as its code, as a terminal prints the reason as it is.
fn plain_toml_error(text: &str, error: &toml::de::Error) -> String {
    let said = guesthouse_basics::text::shown(&plainly(error.message().trim()), false);
    match error.span() {
        Some(span) => {
            let before = &text.as_bytes()[..span.start.min(text.len())];
            let line = before.iter().filter(|byte| **byte == b'\n').count() + 1;
            format!("The plugin's manifest could not be read, on line {line}: {said}")
        }
        None => format!("The plugin's manifest could not be read: {said}"),
    }
}

fn plainly(said: &str) -> String {
    let quoted = |rest: &str| rest.split_once('`').map(|(word, tail)| (word.to_owned(), tail.to_owned()));
    if let Some((key, _)) = said.strip_prefix("unknown field `").and_then(quoted) {
        return format!("it has {key}, which is not a key this Guesthouse knows there.");
    }
    if let Some((key, _)) = said.strip_prefix("missing field `").and_then(quoted) {
        return format!("it has no {key}, which it needs.");
    }
    if let Some((word, tail)) = said.strip_prefix("unknown variant `").and_then(quoted) {
        let expected =
            tail.split_once("expected ").map(|(_, words)| words.replace('`', "")).unwrap_or_default();
        return format!("\"{word}\" is not a word it takes there, which is {expected}.");
    }
    if said.starts_with("data did not match any variant of untagged enum SettingValue") {
        return "a setting's value is true or false, a whole number, or text in quotes.".to_owned();
    }
    said.to_owned()
}
