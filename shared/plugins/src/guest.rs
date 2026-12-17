//! A plugin's payload for a Windows guest: the files in its `guest/windows` folder, what Guesthouse
//! does with them, and each file's SHA-256. Guesthouse copies the files, checks every hash, and runs
//! its own fixed install script with this as data, so nothing here is ever put into a script as text.
//! The plugin itself never reaches the guest agent.
//!
//! In the guest, the payload's files are in a folder named for the plugin's id in [`GUEST_FOLDER`]
//! below Program Files, and what Guesthouse keeps of it in one of the same name below ProgramData: the
//! payload's [`Windows::digest`], the key of the machine's start in [`GUEST_KEY_FILE`], and
//! [`GUEST_STATE_FOLDER`], where the plugin's programs may keep files of their own. Only SYSTEM and
//! administrators may change either folder. Neither is one of Guesthouse's own, so Guesthouse's own
//! updates in the guest never touch a plugin's. Its service and its value in Windows' Run key are
//! [`guest_name`].

use crate::failure::{Failure, Result};
use crate::folder::file_sha256;
use crate::shape::{is_sha256, path_problem, plain_line, version_problem};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const FILES_MOST: usize = 256;
pub const RUN_ONCE_MOST: usize = 8;
pub const ARGS_MOST: usize = 16;
pub const ARG_LONGEST: usize = 260;
const EXE: &str = ".exe";
/// Where in a plugin's folder its Windows payload's files are.
pub const PAYLOAD_FOLDER: &str = "guest/windows";
/// The folder, below Program Files and below ProgramData, with a folder for each plugin's payload.
pub const GUEST_FOLDER: &str = "Guesthouse Plugins";
/// In the plugin's folder below ProgramData: the key of the machine's start, which the plugin's program
/// on this PC is given in its hello, written anew at each start, and readable only by SYSTEM,
/// administrators and the account the plugin's service runs as.
pub const GUEST_KEY_FILE: &str = "key.txt";
/// In the plugin's folder below ProgramData: where its programs may keep files of their own, which go
/// when the plugin is taken out of the guest. Its service's account may change them.
pub const GUEST_STATE_FOLDER: &str = "state";
const GUEST_NAME_PREFIX: &str = "GuesthousePlugin_";

/// The name of the plugin's service in the guest, and of its session program's value in the Run key.
pub fn guest_name(id: &str) -> String {
    format!("{GUEST_NAME_PREFIX}{id}")
}

/// Where a file of the payload is in the plugin's folder, by its path in the payload.
pub fn payload_file(plugin: &Path, file: &str) -> PathBuf {
    PAYLOAD_FOLDER.split('/').chain(file.split('/')).fold(plugin.to_path_buf(), |path, part| path.join(part))
}

/// The account a plugin's service runs as. SYSTEM can do anything in Windows; the other two are
/// Windows' own accounts for a service that needs less.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Account {
    #[default]
    System,
    LocalService,
    NetworkService,
}

impl Account {
    pub fn shown(self) -> &'static str {
        match self {
            Self::System => "SYSTEM, which can do anything in Windows",
            Self::LocalService => "LOCAL SERVICE",
            Self::NetworkService => "NETWORK SERVICE",
        }
    }
}

/// An installer that runs once, when the payload is installed or its version changes, such as a
/// driver's own setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunOnce {
    pub program: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// It may ask for Windows to restart. Guesthouse says so, and never restarts Windows itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_restart: bool,
}

impl RunOnce {
    pub fn described(&self) -> String {
        let mut line = self.program.clone();
        for arg in &self.args {
            line.push(' ');
            line.push_str(arg);
        }
        line
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Windows {
    /// The payload's own version. Guesthouse asks the guest which it has at each start, and installs
    /// again when it differs, so a snapshot from before an update is brought up to date.
    pub version: String,
    /// A program that runs as a Windows service, started with Windows and restarted when it stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// A program that runs as whoever signs in, for as long as they are signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// TCP guest ports Windows' firewall lets this PC reach, by name. Only from this PC's side of
    /// QEMU's network, as with Guesthouse's own helpers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firewall: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_once: Vec<RunOnce>,
    /// Every file of the payload, by its path in `guest/windows`, and its SHA-256 in lowercase hex.
    pub sha256: BTreeMap<String, String>,
}

impl Windows {
    pub fn account(&self) -> Account {
        self.account.unwrap_or_default()
    }

    /// The SHA-256 of everything the payload says, in lowercase hex. The guest keeps it with what it
    /// installed, and installs again when it differs, so a new version or a changed file, or a snapshot
    /// from before either, is put right at the next start.
    pub fn digest(&self) -> String {
        let said = serde_json::to_string(self).unwrap_or_default();
        Sha256::digest(said.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// Checks each file the payload lists against the plugin's folder in `plugin`: it is there, a plain
    /// file, and its SHA-256 is the one listed. A plugin is added only once this passes, and the guest
    /// checks every file again once it has it.
    pub fn check_files(&self, plugin: &Path) -> Result<()> {
        for (file, wanted) in &self.sha256 {
            let path = payload_file(plugin, file);
            if !fs::symlink_metadata(&path).is_ok_and(|found| found.is_file()) {
                return Err(Failure(format!(
                    "The plugin's Windows payload has no file {file} in its {PAYLOAD_FOLDER} folder."
                )));
            }
            if file_sha256(&path)? != *wanted {
                return Err(Failure(format!(
                    "The SHA-256 of {file} in the plugin's {PAYLOAD_FOLDER} folder is not the one its manifest \
                     gives."
                )));
            }
        }
        Ok(())
    }

    /// Checks the payload against the manifest's TCP guest ports, by name.
    pub(crate) fn check(&self, tcp_ports: &BTreeSet<&str>) -> Result<()> {
        if let Some(problem) = version_problem("payload's version", &self.version) {
            return Err(Failure(problem));
        }
        if self.service.is_none() && self.session.is_none() && self.run_once.is_empty() {
            return Err(Failure::new(
                "The plugin's Windows payload has nothing to run: it needs a service, a session program or \
                 an installer to run once.",
            ));
        }
        if self.account.is_some() && self.service.is_none() {
            return Err(Failure::new(
                "The plugin's Windows payload has an account, which only a service has.",
            ));
        }
        if self.sha256.is_empty() || self.sha256.len() > FILES_MOST {
            return Err(Failure(format!(
                "The plugin's Windows payload lists 1 to {FILES_MOST} files, each with its SHA-256."
            )));
        }
        for (file, hash) in &self.sha256 {
            if let Some(problem) = path_problem("payload file", file) {
                return Err(Failure(problem));
            }
            if !is_sha256(hash) {
                return Err(Failure(format!("The SHA-256 of {file} is not 64 lowercase hex digits.")));
            }
        }
        let programs = [("service", &self.service), ("session program", &self.session)];
        for (what, program) in programs {
            if let Some(program) = program {
                self.check_program(what, program)?;
            }
        }
        if self.run_once.len() > RUN_ONCE_MOST {
            return Err(Failure(format!(
                "The plugin's Windows payload runs at most {RUN_ONCE_MOST} installers."
            )));
        }
        for once in &self.run_once {
            self.check_program("installer", &once.program)?;
            if once.args.len() > ARGS_MOST {
                return Err(Failure(format!("{} is given at most {ARGS_MOST} arguments.", once.program)));
            }
            for arg in &once.args {
                plain_line(&format!("argument for {}", once.program), arg, ARG_LONGEST)?;
            }
        }
        let mut firewall = BTreeSet::new();
        for name in &self.firewall {
            if !tcp_ports.contains(name.as_str()) {
                return Err(Failure(format!(
                    "The plugin's firewall names {}, which is not one of its TCP guest ports.",
                    crate::shape::shown(name)
                )));
            }
            if !firewall.insert(name) {
                return Err(Failure(format!("The plugin's firewall names {name} twice.")));
            }
        }
        Ok(())
    }

    fn check_program(&self, what: &str, program: &str) -> Result<()> {
        if let Some(problem) = path_problem(what, program) {
            return Err(Failure(problem));
        }
        if !program.to_ascii_lowercase().ends_with(EXE) {
            return Err(Failure(format!("The plugin's {what}, {program}, is not an .exe file.")));
        }
        if !self.sha256.contains_key(program) {
            return Err(Failure(format!("The plugin's {what}, {program}, has no SHA-256 in sha256.")));
        }
        Ok(())
    }
}

/// The payloads a plugin carries for its guests. Only Windows has one today.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Windows>,
}

impl Guest {
    pub fn is_empty(&self) -> bool {
        self.windows.is_none()
    }
}
