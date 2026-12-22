//! The machine bar at the bottom of a machine's page: shown or not, as Settings, the main menu and the
//! palette turn it over, and kept for the next start.

use super::App;
use crate::shell::prefs;
use guesthouse_ui::machine_bar_words;

impl App {
    /// Turns the bar over and remembers it. Said in words where the change can't be seen, or leaves
    /// something to be known: how to switch machines without it.
    pub fn toggle_machine_bar(&mut self) {
        self.machine_bar = !self.machine_bar;
        self.remember(prefs::machine_bar_fields(self.machine_bar));
        // All Machines has no bar, nor has a window with no machine to put on one.
        let seen = !self.all_machines && !self.machines.is_empty();
        if let Some(words) = machine_bar_words(self.machine_bar, seen) {
            self.toast(words);
        } else if self.toast.as_ref().is_some_and(|toast| says_the_bar_is_off(&toast.text)) {
            // It is back before the words that it went are gone.
            self.toast = None;
        }
    }
}

fn says_the_bar_is_off(text: &str) -> bool {
    [true, false].into_iter().any(|seen| machine_bar_words(false, seen) == Some(text))
}
