//! The New Machine dialog.

/// Selectable OS option in the New Machine dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewSystemOption {
    pub id: String,
    pub label: String,
    pub needs_installer: bool,
    pub hint: String,
}

/// Single partition on a physical host drive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrivePartitionVm {
    pub number: u32,
    pub label: String,
    pub mounted: bool,
    pub selected: bool,
}

/// Detected host physical drive available for Drive machines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriveOptionVm {
    pub drive: u32,
    pub label: String,
    pub is_windows_drive: bool,
    pub checked_note: Option<String>,
    pub partitions: Vec<DrivePartitionVm>,
}

/// New Machine modal state with full parity for Windows, Linux distros, ISOs, and drives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewMachineVm {
    pub open: bool,
    pub name: String,
    pub system_index: usize,
    pub systems: Vec<NewSystemOption>,
    pub is_windows: bool,
    pub is_linux: bool,
    pub drive_mode: bool,
    pub editions: Vec<String>,
    pub edition_index: usize,
    pub desktops: Vec<String>,
    pub desktop_index: usize,
    pub installer_path: String,
    pub user: String,
    pub location: String,
    pub memory_gb: u32,
    pub cpus: u32,
    pub disk_gb: u32,
    pub cards: Vec<String>,
    pub card_index: usize,
    /// Why the card changed by itself, if it did, and what being without one means later.
    pub card_note: Option<String>,
    pub tpm: bool,
    /// Whether there is a switch for Guesthouse's own VMM, as on a machine's Hardware page.
    pub show_native: bool,
    pub native: bool,
    pub native_refused: Option<String>,
    pub can_change_native: bool,
    pub network: bool,
    pub share_folder: String,
    pub share_read_only: bool,
    pub drives_loading: bool,
    pub drives_error: Option<String>,
    pub drive_options: Vec<DriveOptionVm>,
    pub plan_lines: Vec<String>,
    pub missing_lines: Vec<String>,
    pub making_lines: Vec<String>,
    pub download_label: Option<String>,
    pub download_pct: Option<u8>,
    pub error: Option<String>,
    pub creating: bool,
}
