//! The command palette, the app's settings, the problem report, questions and messages.

/// Command palette entry shown in Ctrl+K search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteEntryVm {
    pub key: String,
    pub group: String,
    pub title: String,
    pub subtitle: String,
    pub shortcut: String,
    pub enabled: bool,
}

/// Command palette modal state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteVm {
    pub open: bool,
    pub query: String,
    pub selected: usize,
    pub entries: Vec<PaletteEntryVm>,
}

/// Settings modal state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsVm {
    pub open: bool,
    pub installed: bool,
    pub autostart: bool,
    pub look_by_itself: bool,
    pub look_env_disabled: bool,
    pub when_out: String,
    pub when_out_options: Vec<(String, String)>,
    pub update_status: String,
    pub update_action: Option<String>,
    pub update_busy: bool,
    pub can_cancel_update: bool,
    pub can_later_update: bool,
    pub release_notes_version: Option<String>,
    pub mcp_config_json: String,
    pub app_version: String,
}

/// Problem Report modal state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReportVm {
    pub open: bool,
    pub machines: Vec<String>,
    pub machine_index: usize,
    pub kinds: Vec<String>,
    pub kind_index: usize,
    pub stage_label: String,
    pub note: String,
    pub contact: String,
    pub logs_preview: String,
    pub is_ready: bool,
    pub sent_id: Option<String>,
    pub busy: bool,
    pub done_message: Option<String>,
    pub error: Option<String>,
}

/// Specific confirmation dialog kind routed back to the backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogKind {
    DeleteMachine(String),
    RollbackSnapshot { machine: String, snapshot: String },
    DriveSetup { name: String, take_out: bool },
    ConfirmDrive(String),
    UnpairRemoteView(String),
    ForceStop(String),
    RestartComputer,
}

/// Generic confirmation modal state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogVm {
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub cancel_label: String,
    pub destructive: bool,
    pub confirm_enabled: bool,
    pub kind: DialogKind,
}

/// Dismissible status banner toast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastVm {
    pub message: String,
    pub is_error: bool,
}
