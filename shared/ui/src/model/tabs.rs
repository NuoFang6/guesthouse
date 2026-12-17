//! The tabs of a machine's page.

/// Top segmented tabs for a selected machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabId {
    #[default]
    Overview,
    Sharing,
    Hardware,
    Network,
    Storage,
    /// The Linux app's pages beside those: the screen and graphics, devices, apps, and the switches
    /// for when something goes wrong. A host lists the tabs it has in `AppModel::tabs`.
    Display,
    Devices,
    Apps,
    Plugins,
    Advanced,
}

impl TabId {
    /// The Windows app's tabs, in their order: what a host that lists none gets.
    pub const ALL: [TabId; 5] =
        [TabId::Overview, TabId::Sharing, TabId::Hardware, TabId::Network, TabId::Storage];

    /// Display label in the titlebar tab strip.
    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Sharing => "Sharing",
            Self::Hardware => "Hardware",
            Self::Network => "Network",
            Self::Storage => "Storage",
            Self::Display => "Display",
            Self::Devices => "Devices",
            Self::Apps if cfg!(target_os = "macos") => "Osmose",
            Self::Apps => "Apps",
            Self::Plugins => "Plugins",
            Self::Advanced => "Advanced",
        }
    }
}
