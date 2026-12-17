//! Ctrl+K: the command palette. Each machine to go to, and what can be done to the one shown.

use super::App;
use guesthouse_app_core::tasks::State;
use guesthouse_ui::areas::dialogs::PowerAsk;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Palette {
    pub query: String,
    /// Which of the shown commands is marked.
    pub at: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub key: String,
    pub group: &'static str,
    pub title: String,
    pub subtitle: String,
    pub enabled: bool,
}

const MACHINE: &str = "machine:";

impl App {
    /// The commands the query matches, in the order shown.
    pub fn palette_commands(&self) -> Vec<Command> {
        let query = self.palette.as_ref().map(|palette| palette.query.to_lowercase()).unwrap_or_default();
        let mut all: Vec<Command> = self
            .machines
            .iter()
            .map(|entry| Command {
                key: format!("{MACHINE}{}", entry.machine.id),
                group: "Machines",
                title: entry.machine.name.clone(),
                subtitle: entry.status.state.name().to_owned(),
                enabled: true,
            })
            .collect();
        if let Some(entry) = self.current() {
            let (state, busy, name) = (entry.status.state, entry.status.busy, &entry.machine.name);
            let action = |key: &str, title: &str, enabled: bool| Command {
                key: key.to_owned(),
                group: "Machine",
                title: title.to_owned(),
                subtitle: name.clone(),
                enabled,
            };
            all.push(action("start", "Start", state == State::Off && !busy && !self.vm_running));
            all.push(action("stop", "Shut Down", matches!(state, State::Running | State::Paused) && !busy));
            if state == State::Paused {
                all.push(action("continue", "Continue", !busy));
            } else {
                all.push(action("pause", "Pause", state == State::Running && !busy));
            }
            all.push(action(
                "screen",
                "Show Screen",
                matches!(state, State::Starting | State::Installing | State::Running | State::Paused),
            ));
        }
        let app = |key: &str, title: &str| Command {
            key: key.to_owned(),
            group: "Guesthouse",
            title: title.to_owned(),
            subtitle: String::new(),
            enabled: true,
        };
        all.push(app("new", "New Machine"));
        all.push(app("settings", "Settings"));
        all.push(app("updates", "Check for Updates"));
        all.retain(|command| query.is_empty() || command.title.to_lowercase().contains(&query));
        all
    }

    pub fn palette_move(&mut self, by: i32) {
        let count = self.palette_commands().len();
        if let Some(palette) = self.palette.as_mut()
            && count > 0
        {
            palette.at = (palette.at as i64 + i64::from(by)).rem_euclid(count as i64) as usize;
        }
    }

    pub fn palette_run_selected(&mut self) {
        let at = self.palette.as_ref().map_or(0, |palette| palette.at);
        if let Some(command) = self.palette_commands().get(at).filter(|command| command.enabled) {
            let key = command.key.clone();
            self.palette_run(&key);
        }
    }

    pub fn palette_run(&mut self, key: &str) {
        self.palette = None;
        let current = self.current().map(|entry| entry.machine.id.clone());
        if let Some(id) = key.strip_prefix(MACHINE) {
            self.selected = Some(id.to_owned());
            crate::view_model::keep_to_offered_tabs(self);
            return;
        }
        match (key, current) {
            ("start", Some(id)) => self.start_machine(&id),
            ("stop", Some(id)) => self.stop_machine(&id),
            ("pause", Some(id)) => self.power_machine(&id, PowerAsk::Pause),
            ("continue", Some(id)) => self.power_machine(&id, PowerAsk::Continue),
            ("screen", Some(id)) => self.open_screen(&id),
            ("new", _) => crate::actions::new_machine::open(self),
            ("settings", _) => self.settings_open = true,
            ("updates", _) => self.check_for_updates(true),
            _ => {}
        }
    }
}
