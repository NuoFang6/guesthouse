// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Which of Install, Update and Reinstall Driver a machine's page offers, and why one is off. Facts
//! in, offers out, so the rules are tested here and the app only draws them. Install Clipboard
//! Support is offered by `clipboard_parts::offer`, from the same facts.

use crate::install::plan::Guest;
use guesthouse_update_check::newer;
use serde::{Deserialize, Serialize};

/// What the person can ask for. Each puts the newest published package in; they differ in when
/// they make sense, and Reinstall asks a Linux guest to install a version it already has.
/// Clipboard puts no driver in, only the clipboard's parts (`clipboard_parts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Install,
    Update,
    Reinstall,
    Clipboard,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Update => "update",
            Action::Reinstall => "reinstall",
            Action::Clipboard => "clipboard",
        }
    }

    pub fn from_name(name: &str) -> Option<Action> {
        [Action::Install, Action::Update, Action::Reinstall, Action::Clipboard]
            .into_iter()
            .find(|a| a.name() == name)
    }

    /// The button's title.
    pub fn title(self) -> &'static str {
        match self {
            Action::Install => "Install Driver",
            Action::Update => "Update Driver",
            Action::Reinstall => "Reinstall Driver",
            Action::Clipboard => "Install Clipboard Support",
        }
    }
}

/// Why a button is off, in the words the app shows under it.
pub const NOT_INSTALLED_HERE: &str =
    "Guesthouse did not install this machine, so it cannot put a driver in it.";
pub const INSTALL_NOT_FINISHED: &str = "The machine's install has not finished.";
pub const NEWER_IN_GUEST: &str = "The installed driver is newer than the published package.";
pub const WAITING: &str = "A driver is waiting for the machine's next start.";
pub const CLIPBOARD_WAITING: &str = "The clipboard's parts are waiting for the machine's next start.";
pub const RUNNING: &str = "Shut the machine down first: the driver goes in at its next start.";
pub const SAME_VERSION_ON_OLDER_LINUX: &str =
    "This machine was installed before Guesthouse could put the same version in again.";

/// What the rules look at.
#[derive(Debug, Clone, Default)]
pub struct Facts<'a> {
    /// The guest, when Guesthouse installed the machine; `None` for one it did not.
    pub guest: Option<Guest>,
    pub install_finished: bool,
    /// Whether the install put the driver in: `Some(false)` when it failed or was left out.
    pub install_put_driver_in: Option<bool>,
    /// The machine is running or on its way up or down.
    pub running: bool,
    /// A request is on the stick, waiting for or in the middle of a start.
    pub pending: bool,
    /// That request is for the clipboard's parts alone.
    pub pending_clipboard: bool,
    /// The version the guest last reported.
    pub installed: Option<&'a str>,
    /// The newest version published (or kept, when the site was not asked).
    pub published: Option<&'a str>,
    /// The guest reported its start-time task, which every request needs on Windows and a Linux
    /// guest needs to reinstall a version it already has.
    pub start_task: bool,
}

/// One button: its action, and the reason it is off, if it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub action: Action,
    pub off_because: Option<&'static str>,
}

/// The buttons a machine's page shows, in order.
pub fn offers(facts: &Facts) -> Vec<Offer> {
    let actions: Vec<Action> = match (facts.installed, facts.install_put_driver_in) {
        (Some(installed), _) => {
            let newer_out = facts.published.is_some_and(|published| newer(published, installed));
            if newer_out { vec![Action::Update, Action::Reinstall] } else { vec![Action::Reinstall] }
        }
        (None, Some(false)) => vec![Action::Install],
        // Put in, by an install that did not report a version: Reinstall puts the newest in.
        (None, _) => vec![Action::Reinstall],
    };
    actions.into_iter().map(|action| Offer { action, off_because: off_because(facts, action) }).collect()
}

fn off_because(facts: &Facts, action: Action) -> Option<&'static str> {
    let Some(guest) = facts.guest else {
        return Some(NOT_INSTALLED_HERE);
    };
    let off = if !facts.install_finished {
        INSTALL_NOT_FINISHED
    } else if facts.pending && facts.pending_clipboard {
        CLIPBOARD_WAITING
    } else if facts.pending {
        WAITING
    } else if facts.running {
        RUNNING
    } else if facts
        .installed
        .zip(facts.published)
        .is_some_and(|(installed, published)| newer(installed, published))
    {
        NEWER_IN_GUEST
    } else if guest.is_linux()
        && !facts.start_task
        && action == Action::Reinstall
        && facts.installed.is_some_and(|installed| facts.published.is_none_or(|p| !newer(p, installed)))
    {
        // An older Linux guest's service installs each version once.
        SAME_VERSION_ON_OLDER_LINUX
    } else {
        return None;
    };
    Some(off)
}

/// Whether the person must run the one-time command in the guest: a Windows machine installed
/// before the start-time task, which has not reported one since.
pub fn needs_one_time_command(facts: &Facts) -> bool {
    facts.guest == Some(Guest::Windows) && facts.install_finished && !facts.start_task
}

#[cfg(test)]
mod tests;
