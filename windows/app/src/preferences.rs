//! The app's own settings, kept in `app-settings.json` in this user's local app-data folder
//! (`%LOCALAPPDATA%\Guesthouse`), beside the viewer's identities. The machines' settings are the
//! service's, and none of these are. Whether the app opens when the person signs in isn't here:
//! Windows keeps that, in the user's Run key (see system.rs).
//!
//! It's read once as the app starts and written whole, in one step, each time one changes, through
//! `guesthouse_basics::json_file::write_json`. A file that can't be read, or a field that's missing
//! or of a kind this app doesn't know, is the default, so an older or newer app's file never stops
//! the app from opening.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use guesthouse_ui::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor};
use serde::{Deserialize, Serialize};

/// The file's name, in the app's folder.
const FILE: &str = "app-settings.json";

/// Parses a persisted theme string, accepting both current and legacy flavor names.
fn parse_theme(value: &serde_json::Value) -> Option<ThemeFlavor> {
    ThemeFlavor::from_id(value.as_str()?)
}

/// What the app does when a look finds a newer Guesthouse. It never installs one by itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WhenOut {
    /// Download it and check it, then ask before installing.
    #[default]
    Download,
    /// Only say so.
    Tell,
}

impl WhenOut {
    pub const ALL: [WhenOut; 2] = [WhenOut::Download, WhenOut::Tell];

    /// Its words in the list.
    pub fn label(self) -> &'static str {
        match self {
            WhenOut::Download => "Download it, then ask before installing",
            WhenOut::Tell => "Tell me",
        }
    }
}

/// The app's settings.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// Look for a newer Guesthouse when the app starts, and once a day while it's open.
    pub look_by_itself: bool,
    /// What's done when a look finds one.
    pub when_out: WhenOut,
    pub theme: ThemeFlavor,
    pub accent: AccentColor,
    pub backdrop: BackdropMode,
    /// The custom theme's colors. Each is a color: one that's half typed stays out (`keep_colors`).
    pub custom_theme: CustomThemeColors,
    /// The machine bar shows at the foot of a machine's page.
    pub machine_bar: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Preferences {
            look_by_itself: true,
            when_out: WhenOut::Download,
            theme: ThemeFlavor::System,
            accent: AccentColor::Blue,
            backdrop: BackdropMode::FrostedGlass,
            custom_theme: CustomThemeColors::default(),
            machine_bar: true,
        }
    }
}

impl Preferences {
    /// The settings a file's text holds: the default for anything it doesn't say, or says in a way
    /// this app doesn't know.
    pub fn parse(text: &str) -> Preferences {
        let Ok(serde_json::Value::Object(fields)) = serde_json::from_str::<serde_json::Value>(text) else {
            return Preferences::default();
        };
        let mut preferences = Preferences::default();
        // A field at a time, so one this app can't read leaves the others as they were written.
        if let Some(on) = fields.get("look_by_itself").and_then(serde_json::Value::as_bool) {
            preferences.look_by_itself = on;
        }
        if let Some(Ok(when_out)) = fields.get("when_out").map(WhenOut::deserialize) {
            preferences.when_out = when_out;
        }
        if let Some(theme) = fields.get("theme").and_then(parse_theme) {
            preferences.theme = theme;
        }
        if let Some(Ok(accent)) = fields.get("accent").map(AccentColor::deserialize) {
            preferences.accent = accent;
        }
        if let Some(Ok(backdrop)) = fields.get("backdrop").map(BackdropMode::deserialize) {
            preferences.backdrop = backdrop;
        }
        if let Some(Ok(custom)) = fields.get("custom_theme").map(CustomThemeColors::deserialize) {
            preferences.keep_colors(&custom);
        }
        if let Some(on) = fields.get("machine_bar").and_then(serde_json::Value::as_bool) {
            preferences.machine_bar = on;
        }
        preferences
    }

    /// Keeps each of `typed` that is a color, and leaves the last good one of each that isn't yet, so
    /// the file never holds half a color for the next start to read.
    pub fn keep_colors(&mut self, typed: &CustomThemeColors) {
        self.custom_theme = typed.or_last(&self.custom_theme);
    }

    /// The settings kept in `folder`, or the default when there are none yet.
    pub fn read(folder: &Path) -> Preferences {
        std::fs::read_to_string(folder.join(FILE)).map(|text| Preferences::parse(&text)).unwrap_or_default()
    }

    /// Keeps them in `folder`, in one step.
    pub fn write(&self, folder: &Path) -> std::io::Result<()> {
        guesthouse_basics::json_file::write_json(&folder.join(FILE), self)
    }
}

/// The app's own folder in this user's local app data, where its settings and anything else of the
/// app's that's this user's alone are kept. `None` when Windows doesn't say where that is.
pub fn folder() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Guesthouse"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_or_a_garbled_one_is_the_default() {
        assert_eq!(Preferences::parse(""), Preferences::default());
        assert_eq!(Preferences::parse("not json"), Preferences::default());
        assert_eq!(Preferences::parse("[1, 2]"), Preferences::default());
        let default = Preferences::default();
        assert!(default.look_by_itself, "looking is on until it's turned off");
        assert_eq!(default.when_out, WhenOut::Download, "and a newer one is downloaded, never installed");
        assert_eq!(default.theme, ThemeFlavor::System);
        assert_eq!(default.accent, AccentColor::Blue);
        assert_eq!(default.backdrop, BackdropMode::FrostedGlass);
        assert!(default.machine_bar, "the machine bar shows until it's hidden");
    }

    #[test]
    fn legacy_and_unknown_fields_are_handled_gracefully() {
        let read = Preferences::parse(r#"{"look_by_itself": false, "when_out": "tell", "theme": "dark"}"#);
        assert_eq!(
            read,
            Preferences {
                look_by_itself: false,
                when_out: WhenOut::Tell,
                theme: ThemeFlavor::Dark,
                accent: AccentColor::Blue,
                backdrop: BackdropMode::FrostedGlass,
                custom_theme: CustomThemeColors::default(),
                machine_bar: true,
            }
        );
        let read = Preferences::parse(
            r#"{"look_by_itself": false, "when_out": "install", "theme": "sepia", "later": 3}"#,
        );
        assert_eq!(read, Preferences { look_by_itself: false, ..Preferences::default() });
        let read = Preferences::parse(r#"{"look_by_itself": "no", "theme": "latte"}"#);
        assert_eq!(read, Preferences { theme: ThemeFlavor::Light, ..Preferences::default() });
    }

    #[test]
    fn they_are_written_and_read_back_whole() {
        let folder = std::env::temp_dir().join(format!("gh-app-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(Preferences::read(&folder), Preferences::default(), "none yet");
        let chosen = Preferences {
            look_by_itself: false,
            when_out: WhenOut::Tell,
            theme: ThemeFlavor::Custom,
            accent: AccentColor::Mauve,
            backdrop: BackdropMode::Subtle,
            custom_theme: CustomThemeColors {
                bg: "#101018".into(),
                surface: "#1a1a24".into(),
                text: "#ffffff".into(),
                accent: "#cba6f7".into(),
            },
            machine_bar: false,
        };
        chosen.write(&folder).unwrap();
        assert_eq!(Preferences::read(&folder), chosen);
        let text = std::fs::read_to_string(folder.join(FILE)).unwrap();
        assert!(text.contains(r#""theme": "custom""#), "{text}");
        assert!(text.contains(r#""accent": "mauve""#), "{text}");
        assert!(text.contains(r#""backdrop": "subtle""#), "{text}");
        assert!(text.contains("#101018"), "{text}");
        assert!(text.contains(r#""machine_bar": false"#), "{text}");
        assert!(!folder.join(format!("{FILE}.new")).exists(), "the step's own file is renamed over it");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_from_before_the_machine_bar_shows_it_and_drops_the_sidebars_choice() {
        let read = Preferences::parse(r#"{"theme": "light", "sidebar_open": false, "sidebar": "narrow"}"#);
        assert_eq!(read, Preferences { theme: ThemeFlavor::Light, ..Preferences::default() });
        assert!(read.machine_bar, "a hidden sidebar isn't a hidden bar");
        let written = serde_json::to_string(&read).unwrap();
        assert!(!written.contains("sidebar"), "{written}");
        // One that isn't on or off is on, and leaves the rest as they were written.
        let read = Preferences::parse(r#"{"machine_bar": "off", "accent": "mauve"}"#);
        assert_eq!(read, Preferences { accent: AccentColor::Mauve, ..Preferences::default() });
        assert!(!Preferences::parse(r#"{"machine_bar": false}"#).machine_bar);
    }

    #[test]
    fn a_half_typed_color_is_never_kept() {
        let mut preferences = Preferences::default();
        let last = preferences.custom_theme.clone();
        let mut typed = CustomThemeColors { bg: "#1".into(), text: "#ff00aa".into(), ..last.clone() };
        preferences.keep_colors(&typed);
        assert_eq!(preferences.custom_theme.bg, last.bg, "the last good one stays");
        assert_eq!(preferences.custom_theme.text, "#ff00aa", "and the others are kept as they come");
        typed.bg = "#102030".into();
        preferences.keep_colors(&typed);
        assert_eq!(preferences.custom_theme, typed);
        // A file that was left with one, by an app from before, starts with a color in its place.
        let read =
            Preferences::parse(r##"{"custom_theme": {"bg": "#12", "accent": "#00ff00", "text": ""}}"##);
        let expected = CustomThemeColors { accent: "#00ff00".into(), ..CustomThemeColors::default() };
        assert_eq!(read.custom_theme, expected);
    }

    #[test]
    fn each_when_out_has_its_words() {
        let labels: Vec<&str> = WhenOut::ALL.iter().map(|when| when.label()).collect();
        assert_eq!(labels, ["Download it, then ask before installing", "Tell me"]);
    }
}
