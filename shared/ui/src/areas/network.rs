//! The Network and access area: the network, port forwards, Remote Desktop and SSH, Remote View pairing, MCP, the token, shared folders, and the card-share panel.
//!
//! GTK source to match: `linux/app-gtk/src/settings/` network, forwards, remote_access, remote_view, mcp, token, sharing; `window/share_panel.rs`. The view is `network_view.rs`; `shared/ui/README.md` says how to add to
//! both.
//!
//! Where each shows, as in GTK: the token on Overview (GTK's settings Overview), the card's sharing
//! on Overview too (GTK's library page), the network, forwards, Remote Access and Remote View on
//! Network, the shared folder and MCP on Devices, the NAT engine and the MAC address on Advanced.

pub mod remote;

use crate::model::{AppModel, UiAction};
pub use remote::{DeviceVm, PairingVm, PermissionVm, RemoteViewAction, RemoteViewVm};

/// What the area shows for one machine, in `MachineVm::areas.network`. Each section is an `Option`: a host that
/// leaves it `None` (the Windows app leaves all of them) shows nothing of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NetworkArea {
    /// A Windows machine from before each machine had its own token, which has none yet.
    pub token: Option<TokenVm>,
    pub network: Option<NetworkVm>,
    pub forwards: Option<ForwardsVm>,
    pub remote_access: Option<RemoteAccessVm>,
    pub remote_view: Option<RemoteViewVm>,
    pub sharing: Option<SharingVm>,
    pub mcp: Option<McpVm>,
    /// The NAT engine and the MAC address, on the Advanced tab.
    pub advanced: Option<NetworkAdvancedVm>,
    /// How each card with a machine running on it is shared; `None` while no such machine runs.
    pub card_share: Option<Vec<CardShareVm>>,
}

/// The Guest Token group: there only while it is needed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenVm {}

/// A text field with an Apply button, which shows while what is typed isn't what is saved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntryVm {
    /// What the field shows: what was typed, or else what is saved.
    pub value: String,
    pub saved: String,
}

impl EntryVm {
    pub fn changed(&self) -> bool {
        self.value != self.saved
    }
}

/// The Network group (GTK `settings/network.rs`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NetworkVm {
    pub modes: Vec<String>,
    pub mode: usize,
    /// The mode's first sentence, and the whole of what it means.
    pub mode_short: String,
    /// The rest of what the mode means, after `mode_short`; empty when that says it all.
    pub mode_long: String,
    /// The group's note while the machine runs: that it must be off, and what it uses now.
    pub note: Option<String>,
    /// False unless the machine is off with nothing going on.
    pub can_edit: bool,
    /// Send Traffic Only Through, for NAT: "Any" first, then the host's interfaces.
    pub through: Option<ChoiceVm>,
    /// The DNS server, for NAT held to one interface.
    pub dns: Option<EntryVm>,
    /// The bridge, for Bridged.
    pub bridge: Option<BridgeVm>,
    /// A Linux guest's link to QEMU on a Mac.
    pub large_mtu: Option<LargeMtuVm>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeMtuVm {
    pub on: bool,
    pub unavailable: Option<String>,
}

/// A list to choose one of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChoiceVm {
    pub names: Vec<String>,
    pub chosen: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgeVm {
    pub name: EntryVm,
    /// "br0 is ready.", or what is wrong with it.
    pub status: String,
    /// What to do about it: `None` while there is nothing to do.
    pub help: Option<BridgeHelpVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgeHelpVm {
    /// Whether the steps are shown (Show What to Do).
    pub open: bool,
    pub body: String,
    /// Commands to copy, when this PC can run them as they are.
    pub commands: Option<String>,
}

/// The Port Forwards group (GTK `settings/forwards.rs`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForwardsVm {
    /// Each forward's title and line: "TCP 2222 → 22", "127.0.0.1:2222 reaches guest port 22".
    pub rows: Vec<(String, String)>,
    pub can_edit: bool,
    /// The forward being added, once Add was pressed.
    pub adding: Option<AddForwardVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AddForwardVm {
    pub protocols: Vec<String>,
    pub protocol: usize,
    pub host: String,
    pub guest: String,
    /// What the forward does, or what is wrong with what is typed.
    pub message: String,
    pub can_add: bool,
}

/// The Remote Access group (GTK `settings/remote_access.rs`), Windows machines only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteAccessVm {
    pub rows: Vec<ServiceVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceVm {
    pub name: String,
    /// "On guest port 3389", or why it can't be had, or that Windows keeps what it has.
    pub note: String,
    pub on: bool,
    pub can_toggle: bool,
}

/// The Sharing group (GTK `settings/sharing.rs`): the clipboard, dragged files and the shared folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharingVm {
    /// The clipboard and dragged files, Windows machines only.
    pub clipboard: Option<bool>,
    #[cfg(target_os = "macos")]
    pub clipboard_policy: guesthouse_clipboard_core::policy::Policy,
    pub drag_files: Option<bool>,
    /// The folder, or "None", and that the machine must be off to change it.
    pub folder: String,
    /// Where the guest finds it.
    pub folder_place: String,
    #[cfg(target_os = "macos")]
    pub drive: Option<EntryVm>,
    #[cfg(target_os = "macos")]
    pub mac_folders: Option<MacFoldersVm>,
    #[cfg(target_os = "macos")]
    pub quarantine: bool,
    pub has_folder: bool,
    pub read_only: bool,
    pub can_edit: bool,
    pub virtiofs: Option<VirtioFsVm>,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacFoldersVm {
    pub enabled: bool,
    pub folders: Vec<(String, ChoiceVm)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VirtioFsVm {
    pub on: bool,
    pub can_toggle: bool,
    /// Only offered for an existing Linux VirtIO-FS share.
    pub project_files: Option<bool>,
}

/// The AI / MCP group (GTK `settings/mcp.rs`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpVm {
    pub allowed: bool,
}

/// The Advanced tab's Network group: the NAT engine and the MAC address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkAdvancedVm {
    /// That the machine must be off.
    pub note: Option<String>,
    /// The Newer NAT Engine, for NAT.
    pub passt: Option<PasstVm>,
    pub mac: EntryVm,
    pub can_edit: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PasstVm {
    pub on: bool,
    pub can_toggle: bool,
    pub subtitle: String,
}

/// One card in Sharing the Card: the whole card's line first, then each machine's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardShareVm {
    pub name: String,
    /// Why some figures aren't read on this card.
    pub note: Option<String>,
    /// Each row's title and line.
    pub rows: Vec<(String, String)>,
}

/// What the area's controls ask of the host, as `UiAction::Network`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkAction {
    /// Choose the token file the machine was installed with.
    ChooseToken,
    ChooseMode(usize),
    ChooseThrough(usize),
    /// Save what is typed in a field.
    Apply(NetworkField),
    /// Show or hide what to do about the bridge.
    BridgeHelp,
    TogglePasst,
    ToggleLargeMtu,
    /// A new MAC address no other machine has.
    NewMac,
    StartAddingForward,
    CancelAddingForward,
    ChooseProtocol(usize),
    AddForward,
    RemoveForward(usize),
    /// Remote Access's row `n` turned.
    ToggleService(usize),
    ToggleClipboard,
    #[cfg(target_os = "macos")]
    ClipboardMode(guesthouse_clipboard_core::policy::ToGuest),
    #[cfg(target_os = "macos")]
    ClipboardSwitch(guesthouse_clipboard_core::policy::Switch, bool),
    ToggleDragFiles,
    ChooseFolder,
    #[cfg(target_os = "macos")]
    ToggleMacFolders,
    #[cfg(target_os = "macos")]
    ToggleShareQuarantine,
    #[cfg(target_os = "macos")]
    MacFolderMode(usize, usize),
    ClearFolder,
    ToggleReadOnly,
    ToggleVirtioFs,
    ToggleProjectFiles,
    ToggleMcp,
    RemoteView(RemoteViewAction),
}

/// The area's text fields, as `TextFieldId::Network`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NetworkField {
    #[cfg(target_os = "macos")]
    Drive,
    Dns,
    Bridge,
    Mac,
    ForwardHost,
    ForwardGuest,
}

fn entry(area: &mut NetworkArea, field: NetworkField) -> Option<&mut String> {
    match field {
        #[cfg(target_os = "macos")]
        NetworkField::Drive => area.sharing.as_mut()?.drive.as_mut().map(|entry| &mut entry.value),
        NetworkField::Dns => area.network.as_mut()?.dns.as_mut().map(|entry| &mut entry.value),
        NetworkField::Bridge => area.network.as_mut()?.bridge.as_mut().map(|bridge| &mut bridge.name.value),
        NetworkField::Mac => area.advanced.as_mut().map(|advanced| &mut advanced.mac.value),
        NetworkField::ForwardHost => area.forwards.as_mut()?.adding.as_mut().map(|adding| &mut adding.host),
        NetworkField::ForwardGuest => area.forwards.as_mut()?.adding.as_mut().map(|adding| &mut adding.guest),
    }
}

/// The value a field shows.
pub(crate) fn read_field(model: &AppModel, field: NetworkField) -> String {
    let Some(machine) = model.current_machine() else { return String::new() };
    let mut area = machine.areas.network.clone();
    entry(&mut area, field).map(|value| value.clone()).unwrap_or_default()
}

/// Keeps what was typed in a field until the host's next model says it too.
pub(crate) fn write_field(model: &mut AppModel, field: NetworkField, value: String) {
    if let Some(shown) =
        model.current_machine_mut().and_then(|machine| entry(&mut machine.areas.network, field))
    {
        *shown = value;
    }
}

/// What Enter in a field asks for, if anything.
pub(crate) fn submit(field: NetworkField) -> Option<UiAction> {
    Some(UiAction::Network(match field {
        NetworkField::ForwardHost | NetworkField::ForwardGuest => NetworkAction::AddForward,
        field => NetworkAction::Apply(field),
    }))
}
