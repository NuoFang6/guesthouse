//! The service, the machine list and a machine's Overview: what every host shows.

use super::{HardwareDraftVm, MachineIcon, NetworkDraftVm, SharingVm, StorageVm};
use crate::areas::MachineAreas;
use std::sync::Arc;

/// Overall backend service connection state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ServiceView {
    /// Initial pipe connect in progress.
    #[default]
    Connecting,
    /// Elevation/owner setup required before machines can be started.
    NeedsOwner { note: String, action_label: String, busy: bool },
    /// Service disconnected or unavailable.
    ServiceAway { reason: String, retry_label: String },
    /// Connected to the service.
    Ready,
}

impl ServiceView {
    /// Whether the machines are known, so that the window can go to any of them. That one of them
    /// has no owner yet keeps nobody from the others.
    pub fn lists_machines(&self) -> bool {
        matches!(self, Self::Ready | Self::NeedsOwner { .. })
    }
}

/// Lifecycle state, shown wherever a machine is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MachineStatus {
    #[default]
    Off,
    Starting,
    Running,
    Paused,
    Stopping,
    Installing {
        percent: Option<u8>,
        label: String,
    },
    NeedsSetup {
        label: String,
    },
}

impl MachineStatus {
    /// Whether the machine has memory of the computer's now: not while it is off, nor after an
    /// installation that stopped.
    pub fn holds_memory(&self) -> bool {
        !matches!(self, Self::Off | Self::NeedsSetup { .. })
    }

    /// Short status word rendered beside the status dot.
    pub fn label(&self) -> String {
        match self {
            Self::Off => "Off".into(),
            Self::Starting => "Starting".into(),
            Self::Running => "Running".into(),
            Self::Paused => "Paused".into(),
            Self::Stopping => "Stopping".into(),
            Self::Installing { percent: Some(pct), .. } => format!("Installing · {pct}%"),
            Self::Installing { percent: None, label } => label.clone(),
            Self::NeedsSetup { label } => label.clone(),
        }
    }

    /// Whether the status indicator should be styled green.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::Starting)
    }

    /// Whether the status indicator should be styled amber.
    pub fn is_busy_or_warning(&self) -> bool {
        matches!(self, Self::Paused | Self::Stopping | Self::Installing { .. } | Self::NeedsSetup { .. })
    }
}

/// Embedded Win32 RDP console window status for a machine. A host without one leaves
/// `MachineVm::console` empty, and Overview shows no Console row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsoleVm {
    pub open: bool,
    pub can_open: bool,
    pub status: String,
    pub ended: bool,
    pub about: String,
}

/// Guest sign-in credentials displayed on Overview when requested.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CredentialsVm {
    pub user: String,
    pub password: String,
}

/// The password is left out, so no print of the model shows it.
impl std::fmt::Debug for CredentialsVm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialsVm").field("user", &self.user).field("password", &"hidden").finish()
    }
}

/// Optional notice banner displayed above Overview cards (missing QEMU, auto-snapshot Go Back).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverviewBannerVm {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub action_label: String,
    pub action_id: String,
    pub is_error: bool,
}

/// Live host GPU & memory telemetry card shown on Overview (Mac host).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceMonitorVm {
    pub gpu_name: String,
    pub gpu_memory: String,
    pub host_memory: String,
    pub pvg_memory: Option<String>,
}

/// One line of what a running machine takes of this PC, on Overview: what it is, the figure, a note
/// under the name, and for a figure that is a share, how full its bar is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UseRowVm {
    pub label: String,
    pub value: String,
    pub note: String,
    pub percent: Option<u8>,
}

/// What a machine is made of, each in a word or two for Overview's card. An empty one has no row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpecsVm {
    pub graphics: String,
    pub processor: String,
    pub memory: String,
    pub disk: String,
    pub network: String,
}

/// This computer's memory and who holds it, in MiB, for Overview's memory card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryShareVm {
    pub total: u64,
    /// What the system and the other apps hold.
    pub host: u64,
    /// What the other machines hold.
    pub others: u64,
    /// What this machine holds now; while it is off, what it is set to have.
    pub machine: u64,
}

/// One step row inside the in-machine install view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallStepVm {
    pub label: String,
    pub detail: String,
    /// `done`, `active`, `pending`, or `failed`.
    pub state: String,
}

/// Phase of the full-pane install view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallProgressPhase {
    Running,
    Failed { code: Option<String>, choices: Vec<(String, String)> },
    Done { account: String, password: Option<String>, test_mode_note: bool },
}

/// In-machine install view shown in place of tabs while installing or freshly finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallProgressVm {
    pub phase: InstallProgressPhase,
    pub title: String,
    pub subtitle: String,
    pub percent: Option<u8>,
    pub steps: Vec<InstallStepVm>,
    pub can_cancel: bool,
    pub can_watch_screen: bool,
}

/// Complete view state for one virtual machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MachineVm {
    /// What the host knows the machine by, which two machines never share. The window selects and
    /// acts on a machine by `key()`, never by its name, which is only shown. The Windows app leaves
    /// it empty, and its names stand in.
    pub id: String,
    pub name: String,
    pub system_label: String,
    pub short_tag: String,
    /// Its tile: its kind's own glyph and colour, or the ones picked for it.
    pub icon: MachineIcon,
    pub is_windows: bool,
    pub status: MachineStatus,
    pub is_drive: bool,
    pub can_start: bool,
    pub can_stop: bool,
    pub stop_label: String,
    pub can_screen: bool,
    /// The machine has no screen to open at all, now or later: a Linux server.
    pub no_screen: bool,
    pub can_rdp: bool,
    /// What the Remote Desktop row says. Empty with `can_rdp` false, the row is left out: a host
    /// with no Remote Desktop to open (the Linux app, as GTK's had none) shows nothing of it.
    pub rdp_note: String,
    pub ssh_lines: Vec<(String, String)>,
    pub credentials: Option<CredentialsVm>,
    /// The machine has no account the app made (a plain VM on Linux): Overview has no "User and
    /// password" row. The Windows app leaves it false.
    pub no_account: bool,
    pub console: Option<ConsoleVm>,
    pub graphics_summary: String,
    pub graphics_detail: String,
    pub preview_image: Option<Arc<gpui::Image>>,
    pub preview_age: Option<String>,
    /// Beside the title of the Windows app's Network page: how many ports are forwarded.
    pub network_detail: String,
    /// Overview's card of what the machine is made of.
    pub specs: SpecsVm,
    /// Overview's memory card; `None` where the host doesn't know leaves it out.
    pub memory: Option<MemoryShareVm>,
    pub needs_restart_banner: Option<String>,
    pub install_step: Option<String>,
    pub install_detail: Option<String>,
    pub can_cancel_install: bool,
    pub can_delete: bool,
    pub activity_lines: Vec<String>,
    /// Buttons in the Activity Log's header, as (label, action id); the id goes to the host as an
    /// Overview banner's does (`MacUiAction::OverviewBanner`, Mac host). Empty, none.
    pub activity_buttons: Vec<(String, String)>,
    pub log_problem_count: usize,
    pub can_watch_again: bool,
    pub sharing: SharingVm,
    pub hardware: HardwareDraftVm,
    pub network: NetworkDraftVm,
    pub storage: StorageVm,
    /// What the areas show for this machine; `Default` shows nothing.
    pub areas: MachineAreas,
    /// Optional banners at the top of Overview (Mac host).
    pub overview_banners: Vec<OverviewBannerVm>,
    /// What a running machine takes of this PC now; empty leaves the card out.
    pub use_rows: Vec<UseRowVm>,
    /// Optional host GPU & memory monitor card on Overview (Mac host).
    pub resource_monitor: Option<ResourceMonitorVm>,
    /// Optional in-machine install progress/failed/done screen (Mac host).
    pub install_view: Option<InstallProgressVm>,
    /// The more menu's ways to stop or restart the machine, above its own entries (Mac host);
    /// empty, none.
    pub power_menu: Vec<PowerEntryVm>,
}

/// One way to stop or restart a machine, in the more menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerEntryVm {
    pub label: String,
    pub ask: crate::areas::dialogs::PowerAsk,
    pub enabled: bool,
}

impl MachineVm {
    /// The machine's id, or its name where the host gives no id (the Windows app): what
    /// `AppModel::selected_machine` holds and what the window's machine actions carry.
    pub fn key(&self) -> &str {
        if self.id.is_empty() { &self.name } else { &self.id }
    }

    /// Whether the machine is up and has memory of the computer's now. One that doesn't respond is
    /// among those that need attention, but can still be stopped, so it is up.
    pub fn is_up(&self) -> bool {
        self.status.holds_memory()
            || (matches!(self.status, MachineStatus::NeedsSetup { .. }) && self.can_stop)
    }
}
