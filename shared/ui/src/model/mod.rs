//! Pure view-model types and user action events exchanged between the host backend and GPUI.

mod actions;
mod hardware;
mod host;
mod icon;
mod library;
mod modals;
mod network;
mod new_machine;
mod paths;
mod sharing;
mod storage;
mod tabs;
#[cfg(test)]
mod tests;

pub use actions::UiAction;
pub(crate) use hardware::about_native;
pub use hardware::{HardwareDraftVm, PlatformVm};
pub use host::HostText;
pub use icon::{GuestKind, MachineGlyph, MachineIcon, MachineTint, glyph_svg};
pub use library::{
    ConsoleVm, CredentialsVm, InstallProgressPhase, InstallProgressVm, InstallStepVm, MachineStatus,
    MachineVm, MemoryShareVm, OverviewBannerVm, PowerEntryVm, ResourceMonitorVm, ServiceView, SpecsVm,
    UseRowVm,
};
pub use modals::{DialogKind, DialogVm, PaletteEntryVm, PaletteVm, ReportVm, SettingsVm, ToastVm};
pub use network::{NetworkDraftVm, PortForwardVm};
pub use new_machine::{DriveOptionVm, DrivePartitionVm, NewMachineVm, NewSystemOption};
pub use paths::{FileFilter, PathKind, PathRequest};
pub use sharing::{RemoteDeviceVm, SharingVm};
pub use storage::{SharedFolderVm, SnapshotVm, StorageVm};
pub use tabs::TabId;

use crate::areas::AppAreas;
use crate::theme::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor};

/// Complete root snapshot pushed from the backend into the GPUI view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppModel {
    pub title_version: String,
    /// The machine bar shows on a machine's pages. Off, the title bar switches machines instead.
    pub machine_bar: bool,
    pub active_tab: TabId,
    /// The chosen machine's `MachineVm::key()`.
    pub selected_machine: Option<String>,
    pub service: ServiceView,
    pub machines: Vec<MachineVm>,
    pub news: Option<String>,
    /// The news is a newer release, and its button, such as "Update", does the next step to it
    /// (`ApplyUpdate`).
    pub news_button: Option<String>,
    /// The news says something is under way, such as an update, and can't be dismissed yet.
    pub news_busy: bool,
    pub more_menu_open: bool,
    pub theme: ThemeFlavor,
    pub accent: AccentColor,
    pub backdrop: BackdropMode,
    pub custom_theme: CustomThemeColors,
    pub toast: Option<ToastVm>,
    pub new_machine: NewMachineVm,
    pub palette: PaletteVm,
    pub settings: SettingsVm,
    pub report: ReportVm,
    pub dialog: Option<DialogVm>,
    pub should_close: bool,
    /// The words that name the host; `Default` is Windows'.
    pub host: HostText,
    /// The tabs of a machine's page, in their order; `None` is `TabId::ALL`, the Windows app's five.
    pub tabs: Option<Vec<TabId>>,
    /// What the app-level areas show; `Default` shows nothing.
    pub areas: AppAreas,
    /// A file or folder chooser the host wants open (`model/paths.rs`).
    pub path_request: Option<PathRequest>,
    /// Changed by the host to ask the desktop to bring the open window forward, once per change: a
    /// second start, the tray, a screen's request. The window stays as it is; the Windows app leaves
    /// it at 0.
    pub attention: u64,
    /// The desktop's token for the window to take the focus with on the latest change of `attention`,
    /// as a second start of the app was given it (`XDG_ACTIVATION_TOKEN`). Wayland brings a window
    /// forward only with one; without it the window is only marked as wanting attention.
    pub attention_token: Option<String>,
    /// Changed by the host to scroll the page to its end once, where a question it just opened is
    /// (the Machine card's, on Overview). The Windows app leaves it at 0.
    pub page_to_end: u64,
    /// Every tab but Overview shows only what the areas put on it, as the Linux app's do; `false`
    /// draws the Windows app's own Sharing, Hardware, Network and Storage cards first.
    pub areas_only: bool,
    /// All Machines shows in place of the selected machine's page. Settings is over both, and leaves
    /// this as it is.
    pub all_machines: bool,
}

/// What a host says once the machine bar is turned `on` or off. `seen` says that a machine's page or
/// Settings shows, where the bar can be seen to come: then only its going needs words, as they say
/// what does its work.
pub fn machine_bar_words(on: bool, seen: bool) -> Option<&'static str> {
    match (on, seen) {
        (true, true) => None,
        (false, true) => Some("Bar hidden. Switch machines from the title bar."),
        (true, false) => Some("The bar is on. It shows on each machine's page."),
        (false, false) => Some("The bar is off on each machine's page."),
    }
}

impl AppModel {
    /// Whether the window shows All Machines: with none there is nothing to list.
    pub fn shows_all_machines(&self) -> bool {
        self.all_machines && !self.machines.is_empty()
    }

    /// Returns the currently selected machine, falling back to the first item if any.
    pub fn current_machine(&self) -> Option<&MachineVm> {
        self.selected_machine
            .as_deref()
            .and_then(|key| self.machines.iter().find(|m| m.key() == key))
            .or_else(|| self.machines.first())
    }

    /// The machine a page shows, to change what the window keeps of it.
    pub fn current_machine_mut(&mut self) -> Option<&mut MachineVm> {
        let at = self
            .selected_machine
            .as_deref()
            .and_then(|key| self.machines.iter().position(|m| m.key() == key))
            .unwrap_or(0);
        self.machines.get_mut(at)
    }

    /// The tabs a machine's page has, in their order.
    pub fn tabs(&self) -> &[TabId] {
        self.tabs.as_deref().unwrap_or(&TabId::ALL)
    }

    /// The tab shown: the active one if the host has it, else its first.
    pub fn shown_tab(&self) -> TabId {
        let tabs = self.tabs();
        if tabs.contains(&self.active_tab) {
            self.active_tab
        } else {
            tabs.first().copied().unwrap_or_default()
        }
    }

    /// How many machines are up, one that is being installed among them: those that All Machines lists
    /// as running.
    pub fn running_count(&self) -> usize {
        self.machines.iter().filter(|m| m.is_up()).count()
    }
}
