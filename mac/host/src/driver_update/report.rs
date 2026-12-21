// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! What the guest said about its driver, read strictly. The guest is not trusted: from all it
//! writes (Windows into `GHSTAT.TXT` on the stick, Linux on its serial port) only whole lines of
//! a few fixed shapes are taken, and from those only a version (three numbers) and a short code.
//!
//! ```text
//! guesthouse: start task 1                      the start-time task is there, at this version
//! guesthouse: graphics-driver ok 0.3.107        it went in and is the one Windows runs
//! guesthouse: graphics-driver restart 0.3.107   it went in and takes effect after a restart
//! guesthouse: graphics-driver failed 0x800b0109 0.3.103
//!                                               it did not go in; the driver in place, if any
//! guesthouse: graphics-driver version 0.3.107   the driver in place, said at a first start
//! ```
//!
//! A Linux guest installed before the start-time task could report says only what its package's
//! `install.sh` says (`guesthouse: driver installed`, `guesthouse: driver failed CODE`), which is
//! taken when `older_words` is set and nothing newer was said.
//!
//! The clipboard's two entries say lines of their own, read by `clipboard_parts::parse` from the
//! same text, so neither can speak for the driver nor the driver for them.

use super::carrier::{GRAPHICS_DRIVER, GUEST_SAYS};
use super::clipboard_parts;
use crate::install::windows::marker;
use guesthouse_update_check::is_version;

/// A line longer than this is not one of ours.
const LONGEST_LINE: usize = 120;
/// A code is a short word: `0x800b0109`, `0xnostore`, `packages`, `exit-1`.
const LONGEST_CODE: usize = 24;
/// The start task's own word for itself.
const START_TASK: &str = "start task";

/// The start of the line a first start says the driver's version in, the version following it.
pub fn version_line_start() -> String {
    format!("{} version", GRAPHICS_DRIVER.result_line())
}

/// How the last request went, as far as the guest said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// In, and the one in use. `None` when an older guest said so without a version.
    Installed { version: Option<String> },
    /// In, and in use after the next restart.
    NeedsRestart { version: String },
    /// Not in. `still` is the version the guest says is in place, when it says one.
    Failed { code: String, still: Option<String> },
}

/// Everything usable in what the guest said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Heard {
    /// The start task's version, when it said it is there.
    pub start_task: Option<u32>,
    /// The last result the graphics driver's entry said.
    pub outcome: Option<Outcome>,
    /// The driver in place, said at a first start.
    pub version: Option<String>,
    /// What the clipboard's entries said.
    pub parts: clipboard_parts::Heard,
}

impl Heard {
    /// The version the guest says is in place now, whichever line said it.
    pub fn installed_version(&self) -> Option<&str> {
        match &self.outcome {
            Some(Outcome::Installed { version: Some(version) }) => Some(version),
            Some(Outcome::Failed { still: Some(version), .. }) => Some(version),
            _ => self.version.as_deref(),
        }
    }
}

/// Reads what the guest said. Lines that are not exactly one of the shapes above are passed over.
pub fn parse(text: &str, older_words: bool) -> Heard {
    let mut heard = Heard::default();
    let mut older: Option<Outcome> = None;
    let mut older_code: Option<String> = None;
    let driver = format!("{} ", GRAPHICS_DRIVER.result_line());
    for line in our_lines(text) {
        if let Some(rest) = line.strip_prefix(GUEST_SAYS).and_then(|l| l.strip_prefix(START_TASK)) {
            if let Some(version) = rest.strip_prefix(' ').and_then(|v| v.parse::<u32>().ok()) {
                heard.start_task = Some(version);
            }
        } else if let Some(rest) = line.strip_prefix(&driver) {
            let words: Vec<&str> = rest.split(' ').collect();
            match words.as_slice() {
                ["ok", version] if is_version(version) => {
                    heard.outcome = Some(Outcome::Installed { version: Some((*version).into()) });
                }
                ["restart", version] if is_version(version) => {
                    heard.outcome = Some(Outcome::NeedsRestart { version: (*version).into() });
                }
                ["failed", code] if is_code(code) => {
                    heard.outcome = Some(Outcome::Failed { code: (*code).into(), still: None });
                }
                ["failed", code, version] if is_code(code) && is_version(version) => {
                    heard.outcome =
                        Some(Outcome::Failed { code: (*code).into(), still: Some((*version).into()) });
                }
                ["version", version] if is_version(version) => heard.version = Some((*version).into()),
                _ => {}
            }
        } else if line == marker::DRIVER_INSTALLED {
            older = Some(Outcome::Installed { version: None });
        } else if let Some(code) = line.strip_prefix(marker::DRIVER_FAILED).and_then(|c| c.strip_prefix(' '))
            && is_code(code)
        {
            older = Some(Outcome::Failed { code: code.into(), still: None });
            // The package's own code says more than the task's exit code, which follows it.
            older_code.get_or_insert_with(|| code.into());
        }
    }
    if let (Some(Outcome::Failed { code, .. }), Some(first)) = (&mut heard.outcome, older_code)
        && code.starts_with("exit-")
    {
        *code = first;
    }
    if heard.outcome.is_none() && older_words {
        heard.outcome = older;
    }
    heard.parts = clipboard_parts::parse(text);
    heard
}

/// The lines in `text` that could be one of ours: the status file's padding and Windows' line
/// ends taken off, and anything too long or not begun as the guest's scripts begin a line left out.
pub(super) fn our_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| line.trim_matches(|c: char| c == '\r' || c == '\0' || c == ' '))
        .filter(|line| line.len() <= LONGEST_LINE && line.starts_with(GUEST_SAYS))
}

/// A short code of lowercase letters, digits and dashes, which every code above is.
pub(super) fn is_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= LONGEST_CODE
        && code.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests;
