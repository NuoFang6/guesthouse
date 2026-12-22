//! What the app remembers of itself, in app-core's preferences file (`app.json` in the config
//! folder), which the GTK app wrote and the screen reads too. The look is the shared window's theme,
//! accent and backdrop; a choice the GTK app saved that still means something is read as before.

use guesthouse_app_core::settings::Fields;
use guesthouse_ui::{AccentColor, BackdropMode, CustomThemeColors, SavedWindow, ThemeFlavor};
use serde_json::{Value, json};

/// The shared window's own keys.
const THEME: &str = "theme";
const THEME_ACCENT: &str = "theme_accent";
const BACKDROP: &str = "backdrop";
const CUSTOM_THEME: &str = "custom_theme";
/// The GTK app's colour scheme: "" follows the desktop, "light", "dark". The screen's bar still
/// follows it, so a choice made here is written there too.
const SCHEME: &str = "scheme";
/// The main window's remembered size and maximized state (same keys as the GTK app).
const WINDOW_WIDTH: &str = "width";
const WINDOW_HEIGHT: &str = "height";
const WINDOW_MAXIMIZED: &str = "maximized";
/// The GTK app's switches, which mean the same here.
pub const TRAY: &str = "tray";
pub const NOTIFICATIONS: &str = "notifications";
/// Whether the machine bar is on each machine's page.
const MACHINE_BAR: &str = "machine_bar";

/// How the window looks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Look {
    pub theme: ThemeFlavor,
    pub accent: AccentColor,
    pub backdrop: BackdropMode,
    pub custom: CustomThemeColors,
}

fn parsed<T: serde::de::DeserializeOwned>(prefs: &Fields, key: &str) -> Option<T> {
    serde_json::from_value(prefs.get(key)?.clone()).ok()
}

/// The look the preferences ask for. Before the shared window had saved one, the GTK app's scheme
/// says light or dark; its accent ("desktop") and its looks (KDE, Tide, glass) have no match and are
/// left at the shared window's own. So is a custom color that is none: an earlier app saved each one
/// as it was typed.
pub fn look(prefs: &Fields) -> Look {
    let custom: CustomThemeColors = parsed(prefs, CUSTOM_THEME).unwrap_or_default();
    let theme = parsed(prefs, THEME).unwrap_or(match prefs.get(SCHEME).and_then(Value::as_str) {
        Some("light") => ThemeFlavor::Light,
        Some("dark") => ThemeFlavor::Dark,
        _ => ThemeFlavor::System,
    });
    Look {
        theme,
        accent: parsed(prefs, THEME_ACCENT).unwrap_or_default(),
        backdrop: parsed(prefs, BACKDROP).unwrap_or_default(),
        custom: custom.or_last(&CustomThemeColors::default()),
    }
}

/// The look on this desktop: as `look`, and where no backdrop was ever chosen, Frosted Glass where
/// the desktop says it blurs behind windows and Solid where it doesn't. A saved choice always wins.
pub fn look_here(prefs: &Fields) -> Look {
    let mut chosen = look(prefs);
    if !prefs.contains_key(BACKDROP) {
        chosen.backdrop =
            if guesthouse_ui::blur_offered() { BackdropMode::FrostedGlass } else { BackdropMode::Solid };
    }
    chosen
}

/// The fields that save `look`.
pub fn fields(look: &Look) -> Fields {
    let scheme = match look.theme {
        ThemeFlavor::Light => "light",
        ThemeFlavor::Dark => "dark",
        ThemeFlavor::System | ThemeFlavor::Custom => "",
    };
    let value = json!({
        THEME: look.theme,
        THEME_ACCENT: look.accent,
        BACKDROP: look.backdrop,
        CUSTOM_THEME: look.custom,
        SCHEME: scheme,
    });
    match value {
        Value::Object(fields) => fields,
        _ => Fields::new(),
    }
}

/// Whether the icon goes in the tray, so closing the window keeps the app. Off unless asked, as in
/// the GTK app.
pub fn wants_tray(prefs: &Fields) -> bool {
    prefs.get(TRAY) == Some(&Value::Bool(true))
}

/// Whether notifications are sent. On unless turned off, as in the GTK app.
pub fn wants_notifications(prefs: &Fields) -> bool {
    prefs.get(NOTIFICATIONS) != Some(&Value::Bool(false))
}

/// Whether the machine bar shows. On unless turned off, so also in a file from before there was one.
pub fn wants_machine_bar(prefs: &Fields) -> bool {
    prefs.get(MACHINE_BAR) != Some(&Value::Bool(false))
}

/// The field that saves whether the machine bar shows.
pub fn machine_bar_fields(on: bool) -> Fields {
    Fields::from_iter([(MACHINE_BAR.to_owned(), Value::Bool(on))])
}

/// The main window's remembered size and maximized state, if valid numbers were saved.
pub fn saved_window(prefs: &Fields) -> Option<SavedWindow> {
    let width = prefs.get(WINDOW_WIDTH).and_then(Value::as_u64)?.try_into().ok()?;
    let height = prefs.get(WINDOW_HEIGHT).and_then(Value::as_u64)?.try_into().ok()?;
    if width < 900 || height < 580 {
        return None;
    }
    let maximized = prefs.get(WINDOW_MAXIMIZED) == Some(&Value::Bool(true));
    Some(SavedWindow { width, height, maximized })
}

/// The `app.json` fields that save `saved`.
pub fn window_fields(saved: SavedWindow) -> Fields {
    match json!({
        WINDOW_WIDTH: saved.width,
        WINDOW_HEIGHT: saved.height,
        WINDOW_MAXIMIZED: saved.maximized,
    }) {
        Value::Object(fields) => fields,
        _ => Fields::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs(value: Value) -> Fields {
        match value {
            Value::Object(fields) => fields,
            _ => Fields::new(),
        }
    }

    #[test]
    fn the_gtk_apps_scheme_carries_over() {
        assert_eq!(look(&prefs(json!({ "scheme": "dark" }))).theme, ThemeFlavor::Dark);
        assert_eq!(look(&prefs(json!({ "scheme": "light" }))).theme, ThemeFlavor::Light);
        assert_eq!(look(&prefs(json!({ "scheme": "" }))).theme, ThemeFlavor::System);
        assert_eq!(look(&prefs(json!({}))), Look::default());
        // The desktop's accent and the GTK looks have no match.
        let gtk = look(&prefs(json!({ "accent": "desktop", "look": "tide" })));
        assert_eq!((gtk.accent, gtk.backdrop), (AccentColor::Blue, BackdropMode::FrostedGlass));
    }

    #[test]
    fn a_saved_look_comes_back_and_tells_the_screen_its_scheme() {
        let chosen = Look {
            theme: ThemeFlavor::Light,
            accent: AccentColor::Mauve,
            backdrop: BackdropMode::Solid,
            custom: CustomThemeColors::light_preset(),
        };
        let saved = fields(&chosen);
        assert_eq!(saved.get("scheme"), Some(&json!("light")));
        assert_eq!(look(&saved), chosen);
        // The shared window's own choice wins over the scheme it also wrote.
        let custom = fields(&Look { theme: ThemeFlavor::Custom, ..Look::default() });
        assert_eq!(custom.get("scheme"), Some(&json!("")));
        assert_eq!(look(&custom).theme, ThemeFlavor::Custom);
    }

    #[test]
    fn a_saved_color_that_is_none_is_the_themes_own() {
        let halfway = json!({ "custom_theme": { "bg": "#12", "text": "#ffffff", "accent": "" } });
        let own = CustomThemeColors::default();
        assert_eq!(look(&prefs(halfway)).custom, CustomThemeColors { text: "#ffffff".into(), ..own });
    }

    #[test]
    fn the_tray_is_off_and_notifications_on_unless_said() {
        assert!(!wants_tray(&Fields::new()));
        assert!(wants_tray(&prefs(json!({ "tray": true }))));
        assert!(wants_notifications(&Fields::new()));
        assert!(!wants_notifications(&prefs(json!({ "notifications": false }))));
    }

    #[test]
    fn the_machine_bar_is_on_unless_turned_off() {
        assert!(wants_machine_bar(&Fields::new()), "a file from before there was a bar");
        assert!(!wants_machine_bar(&machine_bar_fields(false)));
        assert!(wants_machine_bar(&machine_bar_fields(true)));
        // What isn't a yes or a no says nothing.
        assert!(wants_machine_bar(&prefs(json!({ "machine_bar": "no" }))));
        // A sidebar that was hidden is no answer about the bar.
        assert!(wants_machine_bar(&prefs(json!({ "sidebar": false, "sidebar_collapsed": true }))));
    }

    #[test]
    fn saved_window_round_trips_and_rejects_too_small_sizes() {
        assert_eq!(saved_window(&Fields::new()), None);
        assert_eq!(saved_window(&prefs(json!({ "width": 400, "height": 300 }))), None);
        let chosen = SavedWindow { width: 1420, height: 880, maximized: false };
        let written = window_fields(chosen);
        assert_eq!(saved_window(&written), Some(chosen));
        let max = SavedWindow { width: 1420, height: 880, maximized: true };
        assert_eq!(saved_window(&window_fields(max)), Some(max));
    }
}
