//! Per-machine pause automation settings, stored in `pause.json` beside `machine.json` so older
//! builds can still read `machine.json` without failing on unknown fields.

use crate::actions::{CONTINUE_TASK, KEEP_WORD, PAUSE_TASK};
use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::machine::{Machine, load_all};
use crate::pause::refusal;
use crate::settings::write_json;
use crate::tasks::{State, launch, status};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::Child;
use std::time::{Duration, Instant};

const SETTINGS_FILE: &str = "pause.json";
pub const DEFAULT_IDLE_MINUTES: u32 = 30;
pub const MIN_IDLE_MINUTES: u32 = 5;
pub const MAX_IDLE_MINUTES: u32 = 1440;
/// Maximum time held on a logind `PrepareForSleep` delay lock while pausing machines.
const SLEEP_PAUSE_WAIT: Duration = Duration::from_secs(4);

/// What closing the machine's screen or quitting the app does to a running machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnClose {
    #[default]
    Default,
    Keep,
    Pause,
    Shutdown,
}

impl OnClose {
    pub const ALL: [Self; 4] = [Self::Default, Self::Keep, Self::Pause, Self::Shutdown];

    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Keep => "keep",
            Self::Pause => "pause",
            Self::Shutdown => "shutdown",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Keep => "Keep Running",
            Self::Pause => "Pause",
            Self::Shutdown => "Shut Down",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text.to_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "keep" => Ok(Self::Keep),
            "pause" => Ok(Self::Pause),
            "shutdown" | "shut-down" => Ok(Self::Shutdown),
            _ => Err(Failure::new("on-close must be default, keep, pause or shutdown.")),
        }
    }
}

/// What the detached idle watcher does once a machine has been idle for `idle_minutes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleAction {
    #[default]
    Off,
    Pause,
    Shutdown,
}

impl IdleAction {
    pub const ALL: [Self; 3] = [Self::Off, Self::Pause, Self::Shutdown];

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Pause => "pause",
            Self::Shutdown => "shutdown",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text.to_lowercase().as_str() {
            "off" | "none" => Ok(Self::Off),
            "pause" => Ok(Self::Pause),
            "shutdown" | "shut-down" => Ok(Self::Shutdown),
            _ => Err(Failure::new("idle-action must be off, pause or shutdown.")),
        }
    }
}

fn default_idle_minutes() -> u32 {
    DEFAULT_IDLE_MINUTES
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseSettings {
    #[serde(default)]
    pub on_close: OnClose,
    #[serde(default)]
    pub pause_on_sleep: bool,
    #[serde(default)]
    pub idle_action: IdleAction,
    #[serde(default = "default_idle_minutes")]
    pub idle_minutes: u32,
}

impl Default for PauseSettings {
    fn default() -> Self {
        Self {
            on_close: OnClose::Default,
            pause_on_sleep: false,
            idle_action: IdleAction::Off,
            idle_minutes: DEFAULT_IDLE_MINUTES,
        }
    }
}

fn settings_file(context: &Context, machine: &Machine) -> PathBuf {
    machine.folder(context).join(SETTINGS_FILE)
}

/// Reads this machine's pause automation settings, defaulting if no file exists or it is unreadable.
pub fn read_settings(context: &Context, machine: &Machine) -> PauseSettings {
    let Ok(bytes) = fs::read(settings_file(context, machine)) else {
        return PauseSettings::default();
    };
    let mut parsed: PauseSettings = serde_json::from_slice(&bytes).unwrap_or_default();
    parsed.idle_minutes = parsed.idle_minutes.clamp(MIN_IDLE_MINUTES, MAX_IDLE_MINUTES);
    parsed
}

/// Saves this machine's pause automation settings beside `machine.json`.
pub fn write_settings(context: &Context, machine: &Machine, settings: &PauseSettings) -> Result<()> {
    let mut clean = *settings;
    clean.idle_minutes = clean.idle_minutes.clamp(MIN_IDLE_MINUTES, MAX_IDLE_MINUTES);
    let path = settings_file(context, machine);
    if clean == PauseSettings::default() {
        match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => return Ok(()),
        }
    }
    write_json(&path, &clean)
}

/// Applies a machine's `on_close` action if it is currently running and idle (not busy/installing).
/// Returns the launched task name if an action was started.
pub fn apply_on_close(context: &Context, machine: &Machine) -> Option<&'static str> {
    if machine.installing {
        return None;
    }
    let found = status(context, machine);
    if found.state != State::Running || found.busy {
        return None;
    }
    let action = match read_settings(context, machine).on_close {
        OnClose::Default | OnClose::Keep => return None,
        OnClose::Pause => {
            if refusal(context, machine).is_some() {
                return None;
            }
            PAUSE_TASK
        }
        OnClose::Shutdown => "stop",
    };
    match launch(context, action, machine, &[], None) {
        Ok(_) => {
            let _ = crate::log::write_log(context, &format!("{}: on-close started {action}", machine.name));
            Some(action)
        }
        Err(error) => {
            let _ = crate::log::write_log(
                context,
                &format!("{}: on-close could not start {action}: {error}", machine.name),
            );
            None
        }
    }
}

/// Pauses every running machine opted into `pause_on_sleep`, waiting up to [`SLEEP_PAUSE_WAIT`]
/// before returning the machine ids that were paused so wake can continue only those.
pub fn pause_for_sleep(context: &Context) -> Vec<String> {
    let (machines, _) = load_all(context);
    let mut children: Vec<(Machine, Child)> = Vec::new();
    for machine in machines {
        if machine.installing || !read_settings(context, &machine).pause_on_sleep {
            continue;
        }
        if refusal(context, &machine).is_some() {
            continue;
        }
        let found = status(context, &machine);
        if found.state != State::Running || found.busy {
            continue;
        }
        match launch(context, PAUSE_TASK, &machine, &[], None) {
            Ok(child) => {
                let _ = crate::log::write_log(
                    context,
                    &format!("{}: pausing before this PC sleeps", machine.name),
                );
                children.push((machine, child));
            }
            Err(error) => {
                let _ = crate::log::write_log(
                    context,
                    &format!("{}: could not pause before sleep: {error}", machine.name),
                );
            }
        }
    }
    let deadline = Instant::now() + SLEEP_PAUSE_WAIT;
    for (_, child) in &mut children {
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }
    children
        .into_iter()
        .filter(|(machine, _)| status(context, machine).state == State::Paused)
        .map(|(machine, _)| machine.id)
        .collect()
}

/// Continues each machine paused by [`pause_for_sleep`] that is still paused on wake.
pub fn continue_after_sleep(context: &Context, ids: &[String]) {
    let (machines, _) = load_all(context);
    for id in ids {
        let Some(machine) = machines.iter().find(|m| &m.id == id) else { continue };
        let found = status(context, machine);
        if found.state != State::Paused || found.busy {
            continue;
        }
        match launch(context, CONTINUE_TASK, machine, &[KEEP_WORD.to_owned()], None) {
            Ok(_) => {
                let _ = crate::log::write_log(
                    context,
                    &format!("{}: continuing after this PC woke", machine.name),
                );
            }
            Err(error) => {
                let _ = crate::log::write_log(
                    context,
                    &format!("{}: could not continue after wake: {error}", machine.name),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Kind;
    use crate::testing::{Scratch, scratch_context};

    fn plain_machine(context: &Context) -> Machine {
        let m = Machine { kind: Kind::Plain, ..Machine::new("lab", "Lab", "/d", "/v") };
        m.save(context).unwrap();
        m
    }

    #[test]
    fn settings_round_trip_and_clamp_minutes_and_remove_default_file() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let machine = plain_machine(&context);
        assert_eq!(read_settings(&context, &machine), PauseSettings::default());

        let custom = PauseSettings {
            on_close: OnClose::Pause,
            pause_on_sleep: true,
            idle_action: IdleAction::Pause,
            idle_minutes: 2,
        };
        write_settings(&context, &machine, &custom).unwrap();
        let read = read_settings(&context, &machine);
        assert_eq!(read.on_close, OnClose::Pause);
        assert!(read.pause_on_sleep);
        assert_eq!(read.idle_action, IdleAction::Pause);
        assert_eq!(read.idle_minutes, MIN_IDLE_MINUTES);

        write_settings(&context, &machine, &PauseSettings::default()).unwrap();
        assert!(!settings_file(&context, &machine).exists());
    }

    #[test]
    fn parses_on_close_and_idle_action_words() {
        for value in OnClose::ALL {
            assert_eq!(OnClose::parse(value.name()).unwrap(), value);
        }
        assert_eq!(OnClose::parse("shut-down").unwrap(), OnClose::Shutdown);
        assert!(OnClose::parse("bogus").is_err());

        for value in IdleAction::ALL {
            assert_eq!(IdleAction::parse(value.name()).unwrap(), value);
        }
        assert_eq!(IdleAction::parse("shut-down").unwrap(), IdleAction::Shutdown);
        assert!(IdleAction::parse("bogus").is_err());
    }

    #[test]
    fn apply_on_close_launches_pause_only_when_running_and_configured() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let machine = plain_machine(&context);
        scratch.program("program/guesthouse-task", "#!/bin/sh\nexit 0\n");

        // Off machine does nothing even with Pause configured.
        write_settings(
            &context,
            &machine,
            &PauseSettings { on_close: OnClose::Pause, ..PauseSettings::default() },
        )
        .unwrap();
        assert_eq!(apply_on_close(&context, &machine), None);

        // Running machine with Keep does nothing.
        context.make_run_folder(None).unwrap();
        let qemu = context.paths.qemu.display().to_string();
        let monitor = format!("unix:{}/qmp.sock,server=on", context.run_folder(None).display());
        let disk = format!("file={},format=qcow2", machine.disk);
        crate::processes::stand_in::fake_process(&context, 40, &[&qemu, "-qmp", &monitor, &disk], &[], "");
        write_settings(
            &context,
            &machine,
            &PauseSettings { on_close: OnClose::Keep, ..PauseSettings::default() },
        )
        .unwrap();
        assert_eq!(apply_on_close(&context, &machine), None);

        // Running machine with Pause launches pause task.
        write_settings(
            &context,
            &machine,
            &PauseSettings { on_close: OnClose::Pause, ..PauseSettings::default() },
        )
        .unwrap();
        assert_eq!(apply_on_close(&context, &machine), Some(PAUSE_TASK));
    }
}
