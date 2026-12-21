// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! App preferences persisted under `<support>/prefs.json` plus `ScreenPrefs` UserDefaults sync.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Shell;

/// Keep old installs readable, but never fall back to another VM's password for a new one.
pub fn keychain_service(custom_support_dir: bool, keychain_id: Option<[u8; 16]>) -> String {
    let base = if custom_support_dir {
        "com.ruxn.guesthouse.guest-account.test"
    } else {
        "com.ruxn.guesthouse.guest-account"
    };
    match keychain_id {
        Some(id) => format!("{base}.{:032x}", u128::from_be_bytes(id)),
        None => base.into(),
    }
}

/// Shared `NSUserDefaults` suite read by `guesthouse-screen`.
pub fn screen_defaults_suite(custom_support_dir: bool) -> &'static str {
    if custom_support_dir { "com.ruxn.guesthouse.test" } else { "com.ruxn.guesthouse" }
}

pub const DEFAULT_FIXED_RESOLUTION: &str = "1920x1080";
pub const DEFAULT_FIXED_REFRESH_HZ: i64 = 60;
pub const PRESET_RESOLUTIONS: [&str; 3] = ["1920x1080", "2560x1440", "3840x2160"];
pub const PRESET_REFRESH_RATES: [i64; 6] = [60, 90, 120, 144, 165, 240];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppThemeMode {
    #[default]
    System,
    Light,
    Dark,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppSurface {
    #[default]
    Frosted,
    Subtle,
    Solid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QuitBehavior {
    #[default]
    Ask,
    KeepRunning,
    ShutDownAll,
}

/// Per-machine screen viewer preferences stored in `ScreenPrefs` UserDefaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineScreenPrefs {
    pub follows_window: bool,
    pub sharp: bool,
    pub opens_fullscreen: bool,
    pub fixed_resolution: String,
    pub fixed_refresh_hz: i64,
}

impl Default for MachineScreenPrefs {
    fn default() -> Self {
        Self {
            follows_window: true,
            sharp: true,
            opens_fullscreen: false,
            fixed_resolution: DEFAULT_FIXED_RESOLUTION.to_string(),
            fixed_refresh_hz: DEFAULT_FIXED_REFRESH_HZ,
        }
    }
}

/// All global user settings persisted between app launches.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: AppThemeMode,
    pub accent: guesthouse_ui::AccentColor,
    pub custom_colors: guesthouse_ui::CustomThemeColors,
    pub surface: AppSurface,
    pub show_in_menu_bar: bool,
    pub auto_check_updates: bool,
    pub quit_behavior: QuitBehavior,
    pub qemu_path_override: String,
    pub show_screen_statistics: bool,
    pub fullscreen_monitor: String,
    pub shortcuts_on_focus: bool,
    pub skipped_version: String,
    pub dismissed_alerts: HashSet<String>,
    /// The update channel the person chose: Some(true) nightly, Some(false) releases. None follows
    /// the build that runs: a nightly looks for nightlies, a release for releases.
    pub nightly_updates: Option<bool>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: AppThemeMode::System,
            accent: guesthouse_ui::AccentColor::default(),
            custom_colors: guesthouse_ui::CustomThemeColors::default(),
            surface: AppSurface::Frosted,
            show_in_menu_bar: true,
            auto_check_updates: true,
            quit_behavior: QuitBehavior::Ask,
            qemu_path_override: String::new(),
            show_screen_statistics: false,
            fullscreen_monitor: String::new(),
            shortcuts_on_focus: true,
            skipped_version: String::new(),
            dismissed_alerts: HashSet::new(),
            nightly_updates: None,
        }
    }
}

impl Prefs {
    pub fn file_path(support_dir: &Path) -> PathBuf {
        support_dir.join("prefs.json")
    }

    pub fn load(support_dir: &Path, shell: &dyn Shell, custom_support_dir: bool) -> Self {
        let mut prefs = std::fs::read_to_string(Self::file_path(support_dir))
            .ok()
            .and_then(|s| serde_json::from_str::<Self>(&s).ok())
            .unwrap_or_default();
        let suite = Some(screen_defaults_suite(custom_support_dir));
        prefs.show_screen_statistics =
            shell.defaults_get_bool(suite, "showScreenStatistics", prefs.show_screen_statistics);
        if let Some(mon) = shell.defaults_get_string(suite, "fullscreenMonitor") {
            prefs.fullscreen_monitor = mon;
        }
        prefs.shortcuts_on_focus =
            shell.defaults_get_bool(suite, "shortcutsOnFocus", prefs.shortcuts_on_focus);
        if prefs.qemu_path_override.is_empty()
            && let Some(qp) = shell.defaults_get_string(suite, "qemuPathOverride")
        {
            prefs.qemu_path_override = qp;
        }
        prefs
    }

    pub fn save(&self, support_dir: &Path, shell: &dyn Shell, custom_support_dir: bool) {
        let _ = std::fs::create_dir_all(support_dir);
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::file_path(support_dir), json);
        }
        self.sync_defaults(shell, custom_support_dir);
    }

    /// Writes `ScreenPrefs` & `qemuPathOverride` keys into the shared `NSUserDefaults` suite
    /// so standalone `guesthouse-screen` sees Display changes immediately.
    pub fn sync_defaults(&self, shell: &dyn Shell, custom_support_dir: bool) {
        let suite = Some(screen_defaults_suite(custom_support_dir));
        shell.defaults_set_bool(suite, "showScreenStatistics", self.show_screen_statistics);
        let mon = (!self.fullscreen_monitor.is_empty()).then_some(self.fullscreen_monitor.as_str());
        shell.defaults_set_string(suite, "fullscreenMonitor", mon);
        shell.defaults_set_bool(suite, "shortcutsOnFocus", self.shortcuts_on_focus);
        let qp = (!self.qemu_path_override.trim().is_empty()).then_some(self.qemu_path_override.trim());
        shell.defaults_set_string(suite, "qemuPathOverride", qp);
    }

    /// Reads per-machine `ScreenPrefs` keys (`ScreenSizing.swift`).
    pub fn machine_screen(shell: &dyn Shell, custom_support_dir: bool, machine: &str) -> MachineScreenPrefs {
        let suite = Some(screen_defaults_suite(custom_support_dir));
        let fixed_res = shell
            .defaults_get_string(suite, &format!("screenFixedResolution.{machine}"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_FIXED_RESOLUTION.to_string());
        let raw_hz = shell.defaults_get_int(
            suite,
            &format!("screenFixedRefreshHz.{machine}"),
            DEFAULT_FIXED_REFRESH_HZ,
        );
        MachineScreenPrefs {
            follows_window: shell.defaults_get_bool(suite, &format!("screenFollowsWindow.{machine}"), true),
            sharp: shell.defaults_get_bool(suite, &format!("screenSharp.{machine}"), true),
            opens_fullscreen: shell.defaults_get_bool(
                suite,
                &format!("screenOpensFullscreen.{machine}"),
                false,
            ),
            fixed_resolution: fixed_res,
            fixed_refresh_hz: clamp_fixed_hz(raw_hz),
        }
    }

    /// Writes per-machine `ScreenPrefs` keys into the shared `NSUserDefaults` suite.
    pub fn set_machine_screen(
        shell: &dyn Shell,
        custom_support_dir: bool,
        machine: &str,
        value: &MachineScreenPrefs,
    ) {
        let suite = Some(screen_defaults_suite(custom_support_dir));
        shell.defaults_set_bool(suite, &format!("screenFollowsWindow.{machine}"), value.follows_window);
        shell.defaults_set_bool(suite, &format!("screenSharp.{machine}"), value.sharp);
        shell.defaults_set_bool(suite, &format!("screenOpensFullscreen.{machine}"), value.opens_fullscreen);
        shell.defaults_set_string(
            suite,
            &format!("screenFixedResolution.{machine}"),
            Some(value.fixed_resolution.as_str()),
        );
        shell.defaults_set_int(
            suite,
            &format!("screenFixedRefreshHz.{machine}"),
            clamp_fixed_hz(value.fixed_refresh_hz),
        );
    }

    /// Reads the `"installsSeen"` IDs persisted in the shared `NSUserDefaults` suite.
    pub fn seen_installs(shell: &dyn Shell, custom_support_dir: bool) -> HashSet<String> {
        let suite = Some(screen_defaults_suite(custom_support_dir));
        shell.defaults_get_string_array(suite, "installsSeen").into_iter().collect()
    }

    /// Persists the sorted `"installsSeen"` IDs into the shared `NSUserDefaults` suite.
    pub fn set_seen_installs(shell: &dyn Shell, custom_support_dir: bool, seen: &HashSet<String>) {
        let suite = Some(screen_defaults_suite(custom_support_dir));
        let mut sorted: Vec<String> = seen.iter().cloned().collect();
        sorted.sort();
        shell.defaults_set_string_array(suite, "installsSeen", &sorted);
    }
}

fn clamp_fixed_hz(hz: i64) -> i64 {
    if hz <= 0 { DEFAULT_FIXED_REFRESH_HZ } else { hz.clamp(30, 240) }
}
