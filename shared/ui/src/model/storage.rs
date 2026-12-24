//! A machine's disk, shared folders, snapshots and physical drive.

/// Host folder shared with a guest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedFolderVm {
    pub index: usize,
    pub name: String,
    pub host_path: String,
    pub read_only: bool,
}

/// Machine disk snapshot metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotVm {
    pub name: String,
    pub created_label: String,
    pub size_label: String,
}

/// Storage, disk capacity/location, shared folders, and snapshot state for a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StorageVm {
    pub can_edit: bool,
    pub dirty: bool,
    pub saving: bool,
    pub shares: Vec<SharedFolderVm>,
    pub shares_problem: Option<String>,
    /// The newest first, as Overview names the first.
    pub snapshots: Vec<SnapshotVm>,
    pub snapshot_name_input: String,
    pub snapshot_busy: bool,
    pub can_snapshot: bool,
    pub can_rollback: bool,
    pub disk_gb: u32,
    pub disk_current_gb: Option<u32>,
    pub disk_current_label: String,
    pub can_grow: bool,
    pub disk_folder: String,
    pub disk_problem: Option<String>,
    pub can_move: bool,
    pub can_duplicate: bool,
    pub drive_summary: Option<String>,
    pub drive_check_badge: Option<String>,
    pub drive_check_line: Option<String>,
    pub drive_check_tone: u8,
    pub drive_can_setup: bool,
    pub drive_can_remove: bool,
    pub drive_can_recheck: bool,
    pub drive_can_confirm: bool,
    /// Only its number was kept, so it doesn't start before it's confirmed.
    pub drive_unconfirmed: bool,
}
