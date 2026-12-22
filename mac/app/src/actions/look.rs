// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How the window looks: its theme and colors, the backdrop and the machine bar. Each choice goes
//! into the preferences file as it is made.

use guesthouse_ui::machine_bar_words;
use guesthouse_ui::theme::parse_hex_rgb;
use guesthouse_ui::{AccentColor, BackdropMode, CustomThemeColors, TextFieldId, ThemeFlavor};

use crate::app::App;
use crate::shell::prefs::{AppSurface, AppThemeMode, Prefs};

impl App {
    /// Changes the preferences, and keeps them for the next start.
    pub(crate) fn prefer(&mut self, change: impl FnOnce(&mut Prefs)) {
        change(&mut self.prefs);
        self.prefs.save(&self.support_dir, self.shell.as_ref(), self.custom_support_dir);
    }
}

pub fn set_theme(app: &mut App, flavor: ThemeFlavor) {
    app.prefer(|prefs| {
        prefs.theme = match flavor {
            ThemeFlavor::System => AppThemeMode::System,
            ThemeFlavor::Light => AppThemeMode::Light,
            ThemeFlavor::Dark => AppThemeMode::Dark,
            ThemeFlavor::Custom => AppThemeMode::Custom,
        };
    });
}

pub fn set_accent(app: &mut App, accent: AccentColor) {
    app.prefer(|prefs| prefs.accent = accent);
}

pub fn set_backdrop(app: &mut App, mode: BackdropMode) {
    app.prefer(|prefs| {
        prefs.surface = match mode {
            BackdropMode::FrostedGlass => AppSurface::Frosted,
            BackdropMode::Subtle => AppSurface::Subtle,
            BackdropMode::Solid => AppSurface::Solid,
        };
    });
}

/// Fills in the custom theme's four colors from the theme of that name, and shows that theme: the
/// colors belong to no other.
pub fn start_from(app: &mut App, preset: &str) {
    let colors = match preset {
        "dark" => CustomThemeColors::dark_preset(),
        "light" => CustomThemeColors::light_preset(),
        _ => return,
    };
    app.prefer(|prefs| {
        prefs.custom_colors = colors;
        prefs.theme = AppThemeMode::Custom;
    });
}

/// One of the custom theme's colors, typed or picked. What is no color yet, as while it is typed,
/// is left in the window's field: kept, the next start would have no such color to draw with.
pub fn set_color(app: &mut App, field: TextFieldId, value: String) {
    if parse_hex_rgb(&value).is_none() {
        return;
    }
    app.prefer(|prefs| {
        let colors = &mut prefs.custom_colors;
        match field {
            TextFieldId::CustomBgColor => colors.bg = value,
            TextFieldId::CustomSurfaceColor => colors.surface = value,
            TextFieldId::CustomTextColor => colors.text = value,
            TextFieldId::CustomAccentColor => colors.accent = value,
            _ => {}
        }
    });
}

/// Turns the machine bar over, and says what came of it where the window can't show it.
pub fn toggle_machine_bar(app: &mut App) {
    app.prefer(|prefs| prefs.machine_bar = !prefs.machine_bar);
    if let Some(words) = machine_bar_words(app.prefs.machine_bar, shows_the_bar(app)) {
        app.set_toast(words, false);
    } else if app.toast.as_ref().is_some_and(|(said, ..)| says_the_bar_is_off(said)) {
        // Turned off and on again: the bar is there to see, so the message is no longer true.
        app.toast = None;
    }
}

/// Whether the page that shows has the bar while it is on: a machine's and Settings do, All Machines
/// doesn't, and none does until the agent has said which machines there are.
fn shows_the_bar(app: &App) -> bool {
    !app.all_machines && crate::view_model::service(app).lists_machines()
}

fn says_the_bar_is_off(said: &str) -> bool {
    [true, false].into_iter().any(|seen| machine_bar_words(false, seen) == Some(said))
}
