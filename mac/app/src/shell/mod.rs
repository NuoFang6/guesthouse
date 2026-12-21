// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! OS integration seam wrapping Keychain, NSUserDefaults, Metal telemetry, menu bar, Finder, and XPC.

pub mod native;
pub mod prefs;

use std::sync::Arc;

use serde::Serialize;

/// Metadata about the running app bundle or bare developer binary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundleInfo {
    pub version: String,
    pub build: String,
    pub bundle_path: String,
    pub exe_path: String,
}

/// Host Apple GPU info retrieved from `MTLCreateSystemDefaultDevice`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetalGpuInfo {
    pub name: String,
    pub recommended_working_set_bytes: u64,
    pub current_allocated_bytes: u64,
}

/// Result of the synchronous Quit confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitChoice {
    Cancel,
    KeepRunning { remember: bool },
    ShutDownAll { remember: bool },
}

/// Result of `SMAppService` LaunchAgent registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRegistration {
    Ready,
    NeedsApproval,
    Failed(String),
}

/// Item serialized into the native NSStatusItem menu.
#[derive(Debug, Clone, Serialize)]
pub struct MenuBarItem {
    pub kind: String,
    pub id: String,
    pub title: String,
    pub detail: String,
    pub enabled: bool,
}

/// Callback invoked when the user clicks a menu bar item (`(kind, id)`).
pub type MenuBarCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Abstract host OS shell so `App` and actions remain testable with `MockShell`.
pub trait Shell: Send + Sync {
    fn is_signed_build(&self) -> bool;
    fn bundle_info(&self) -> BundleInfo;
    fn launched_as_login_item(&self) -> bool;

    fn keychain_save(&self, service: &str, account: &str, label: &str, password: &str) -> bool;
    fn keychain_read(&self, service: &str, account: &str) -> Option<String>;
    fn keychain_delete(&self, service: &str, account: &str);

    fn defaults_get_bool(&self, suite: Option<&str>, key: &str, fallback: bool) -> bool;
    fn defaults_set_bool(&self, suite: Option<&str>, key: &str, value: bool);
    fn defaults_get_string(&self, suite: Option<&str>, key: &str) -> Option<String>;
    fn defaults_set_string(&self, suite: Option<&str>, key: &str, value: Option<&str>);
    fn defaults_get_int(&self, suite: Option<&str>, key: &str, fallback: i64) -> i64;
    fn defaults_set_int(&self, suite: Option<&str>, key: &str, value: i64);
    fn defaults_get_string_array(&self, suite: Option<&str>, key: &str) -> Vec<String>;
    fn defaults_set_string_array(&self, suite: Option<&str>, key: &str, values: &[String]);

    fn metal_gpu_info(&self) -> Option<MetalGpuInfo>;
    fn screen_names(&self) -> Vec<String>;

    fn show_in_finder(&self, path: &str);
    fn move_to_trash(&self, path: &str) -> bool;
    fn open_url(&self, url: &str);
    fn open_in_terminal(&self, command: &std::path::Path) -> std::io::Result<()>;
    fn activate_app(&self);
    fn activate_pid(&self, _pid: u32) -> bool {
        false
    }
    fn request_redraw(&self);
    fn set_window_blur(&self, blur_radius: i32);
    fn notify(&self, identifier: &str, title: &str, body: &str);
    fn set_menu_bar_items(&self, show: bool, items: &[MenuBarItem], cb: MenuBarCallback);
    fn quit_confirm(&self, running_count: usize) -> QuitChoice;

    fn register_launch_agent(&self) -> AgentRegistration;
    fn unregister_launch_agent(&self) -> Result<(), String>;
    /// Whether macOS can check the process against the agent's signing rule, and it passes. It
    /// cannot for an agent whose program file was deleted or replaced (`agent_left`).
    fn agent_checks_out(&self, pid: i32) -> bool;
}
