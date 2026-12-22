//! How the window looks, as Settings changes it: each choice is worn at once and saved for the next
//! start. A custom color is worn and saved only once it is one: while it is typed the last good one
//! stays, in the window (which sees to that itself), in the file, and once Settings is left.

use super::App;
use crate::shell::prefs::{self, Look};
use guesthouse_ui::{CustomThemeColors, ThemeFlavor};

impl App {
    /// Changes the look, and remembers it.
    pub fn prefer(&mut self, change: impl FnOnce(&mut Look)) {
        change(&mut self.look);
        self.good_colors = self.look.custom.or_last(&self.good_colors);
        let whole = Look { custom: self.good_colors.clone(), ..self.look.clone() };
        self.remember(prefs::fields(&whole));
    }

    /// Changes the custom theme's colors, a preset's or one typed or picked, and puts that theme on.
    pub fn recolor(&mut self, change: impl FnOnce(&mut CustomThemeColors)) {
        self.prefer(|look| {
            change(&mut look.custom);
            look.theme = ThemeFlavor::Custom;
        });
    }

    /// Leaves Settings for the page behind it, a machine's or All Machines.
    pub fn leave_settings(&mut self) {
        self.settings_open = false;
        self.drop_unfinished_colors();
    }

    /// A color left half typed goes back to the one it was. A window opened anew has no last good one
    /// of its own to wear instead.
    pub fn drop_unfinished_colors(&mut self) {
        self.look.custom = self.good_colors.clone();
    }
}
