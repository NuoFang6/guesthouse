//! The plugins' program's note of how each plugin runs, which the app, `guesthouse-vm plugins` and
//! [`super::end`] read: a small JSON file in the slot's plugins folder, written in one step whenever
//! something changes, and gone once the program has ended.

use super::FOLDER;
use guesthouse_basics::json_file::write_json;
use guesthouse_plugins_core::link::Level;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const STATE_FILE: &str = "state.json";
const SOCKET_EXTENSION: &str = "sock";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunState {
    /// Its program runs.
    Running,
    /// Its program stopped, and starts again after a wait.
    Restarting,
    /// Its program stopped too often, and stays off until the machine starts again.
    Crashed,
    /// Its program ended by itself, saying nothing went wrong.
    Ended,
    /// A program the user starts: none has connected yet.
    Waiting,
    /// Its socket could not be made, or its program could not be started at all.
    Failed,
}

/// A process, by its pid and its start time in the kernel's ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    pub started: u64,
}

/// What the plugin's program last said for its row, as plain text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Said {
    pub level: Level,
    pub text: String,
}

/// One plugin as the program runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRun {
    pub state: RunState,
    /// A program is connected to its socket and has said who it is.
    pub connected: bool,
    /// Why, in words, when it isn't running.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<Said>,
    /// Its program while it runs, which leads a process group of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<Process>,
}

impl PluginRun {
    pub fn new(state: RunState) -> Self {
        Self { state, connected: false, reason: String::new(), said: None, program: None }
    }

    /// How it runs, for its row.
    pub fn sentence(&self) -> String {
        let how = match (self.state, self.connected) {
            (RunState::Running, true) | (RunState::Waiting, true) => "Running.".to_owned(),
            (RunState::Running, false) => "Running, and not connected yet.".to_owned(),
            (RunState::Waiting, false) => "Waiting for its program to connect.".to_owned(),
            (RunState::Restarting, _) => format!("Starting again: {}", self.reason),
            (RunState::Crashed | RunState::Failed, _) => format!("Stopped: {}", self.reason),
            (RunState::Ended, _) => "Its program ended.".to_owned(),
        };
        match &self.said {
            Some(said) if !said.text.is_empty() => {
                format!("{how} {}", guesthouse_basics::text::shown(&said.text, false))
            }
            _ => how,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostState {
    /// By plugin id.
    pub plugins: BTreeMap<String, PluginRun>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub usb: BTreeMap<String, super::provider::Offer>,
}

/// The note in a slot's notes folder. A note that can't be read is no note.
pub fn read_state(notes: &Path) -> HostState {
    let text = fs::read_to_string(notes.join(FOLDER).join(STATE_FILE)).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

pub(super) fn write_state(notes: &Path, state: &HostState) -> std::io::Result<()> {
    write_json(&notes.join(FOLDER).join(STATE_FILE), state)
}

pub(super) fn clear_state(notes: &Path) {
    let _ = fs::remove_file(notes.join(FOLDER).join(STATE_FILE));
}

/// Where a plugin's program connects, in a slot's notes folder.
pub fn socket_path(notes: &Path, plugin: &str) -> PathBuf {
    notes.join(FOLDER).join(format!("{plugin}.{SOCKET_EXTENSION}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    #[test]
    fn the_note_is_read_back_and_a_broken_one_is_none() {
        let scratch = Scratch::new();
        let notes = scratch.path("notes");
        let mut state = HostState::default();
        let mut run = PluginRun::new(RunState::Running);
        run.program = Some(Process { pid: 7, started: 9 });
        run.said = Some(Said { level: Level::Warn, text: "No pad\u{1b}[2J found".into() });
        state.plugins.insert("echo".into(), run.clone());
        write_state(&notes, &state).unwrap();
        assert_eq!(read_state(&notes), state);
        assert_eq!(run.sentence(), "Running, and not connected yet. No pad<1b>[2J found");
        fs::write(notes.join(FOLDER).join(STATE_FILE), "{").unwrap();
        assert_eq!(read_state(&notes), HostState::default());
        clear_state(&notes);
        assert_eq!(socket_path(&notes, "echo"), notes.join("plugins/echo.sock"));
    }
}
