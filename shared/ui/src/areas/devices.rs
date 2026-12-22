//! The Devices, apps and advanced area: USB, processors and memory, app windows, the recipe, the jail, lean machines, Defender exclusions, macOS, Android, the account, starting with the PC, plugins, and removing a machine.
//!
//! GTK source to match: `linux/app-gtk/src/settings/` usb, hardware, apps, recipe, jail, lean, scan_exclusions, macos, android, account, starting, remove. The view is `devices_view.rs`; `shared/ui/README.md` says how to add to
//! both.
//!
//! The GTK app puts most of these on other pages than Devices: cores, memory, sound and starting with
//! the PC on the Overview, with the account, the recipe, lean Windows, virus scanning and removing;
//! V-Cache pinning, the video memory cap and the jail on Advanced; app windows on Apps. The cards here
//! keep those places. macOS's and Android's GPU rows are in the Display area's GPU card, beside the
//! other guests' (`display.rs`). The rows are the Display area's (`SwitchVm`, `NoteVm`, `CardVm`).

pub use super::display::{ButtonVm, CardVm, ChoiceVm, NoteVm, SwitchVm};
use crate::UiImage;
use crate::model::{AppModel, MachineGlyph, MachineIcon, MachineTint, UiAction};
use std::sync::Arc;

/// What the area shows for one machine, in `MachineVm::areas.devices`. Each section is an `Option`: a host that
/// leaves it `None` (the Windows app leaves all of them) shows nothing of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DevicesArea {
    /// The machine's icon in the machine bar, and the picker for another.
    pub icon: Option<IconPickerVm>,
    /// Processor and Memory: cores, RAM, V-Cache pinning.
    pub processor: Option<CardVm<DevicesRow>>,
    /// Windows' video memory cap.
    pub video_memory: Option<CardVm<DevicesRow>>,
    /// Sound, for the machines that have it.
    pub sound: Option<CardVm<DevicesRow>>,
    /// The Guest card: the account, the recipe, lean Windows, virus scanning.
    pub guest: Option<CardVm<DevicesRow>>,
    /// Security: starting without a jail.
    pub security: Option<CardVm<DevicesRow>>,
    /// Start With This PC.
    pub startup: Option<CardVm<DevicesRow>>,
    /// The Machine card: deleting the machine or removing it from the library.
    pub machine: Option<CardVm<DevicesRow>>,
    /// Existing IPPS queues on a Linux host.
    pub printers: Option<CardVm<DevicesRow>>,
    /// USB Devices.
    pub usb: Option<CardVm<DevicesRow>>,
    /// Plugins: the plugins on this PC, and which the machine runs.
    pub plugins: Option<CardVm<DevicesRow>>,
    /// App windows.
    pub apps: Option<AppsVm>,
    /// The row whose longer explanation is open (`DevicesAction::Explain`), by its id.
    pub explained: Option<String>,
}

/// The Icon card: the machine's tile as All Machines shows it, the glyphs and colours to pick from,
/// and a way back to its kind's own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IconPickerVm {
    pub current: MachineIcon,
    /// Its kind's own icon, which Reset goes back to.
    pub default: MachineIcon,
    /// "Reset to Windows's Icon", naming the kind.
    pub reset_label: String,
}

/// A row of the Devices area's cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevicesRow {
    Switch(SwitchVm<DevicesSwitch>),
    Stepper(StepperVm),
    /// A row of chips to choose one of, sent as `DevicesAction::Choose`.
    Choice(ChoiceVm<DevicesChoice>),
    Note(NoteVm<DevicesAction>),
    /// Keeps status and actions visible when this plugin's settings are collapsed.
    PluginHeader {
        note: NoteVm<DevicesAction>,
        id: String,
        expanded: bool,
    },
    /// A question asked in the card it is about, answered with `DevicesAction::Answer`.
    Question(QuestionVm),
    /// A single decision for the whole plugin. The permission buttons only show details.
    PluginTrust {
        id: String,
        trusted: bool,
        editable: bool,
    },
    PluginReview {
        trust: bool,
        question: QuestionVm,
        license: Option<DevicesAction>,
        permissions: Vec<&'static str>,
    },
    /// A text field with a button that takes what is typed, such as the machine's name.
    Field(FieldVm),
}

/// A text field on a row, with the button that takes what is typed (Enter does the same) and the
/// problem with it, said under the row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldVm {
    pub field: DevicesField,
    pub title: String,
    pub subtitle: String,
    pub info: String,
    /// What the field holds: what was typed, else what is saved.
    pub value: String,
    pub placeholder: String,
    pub button: ButtonVm<DevicesAction>,
    /// Why what was typed was not taken, in the host's words.
    pub error: Option<String>,
}

/// A number with a minus and a plus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepperVm {
    pub key: DevicesStepper,
    pub title: String,
    pub subtitle: String,
    pub info: String,
    pub value: String,
    pub can_less: bool,
    pub can_more: bool,
}

/// A question, or something to do first, said where the person is looking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuestionVm {
    pub id: String,
    pub title: String,
    pub body: String,
    /// Commands to run, with a Copy button.
    pub block: Option<String>,
    /// The button that says yes, and whether what it does can't be undone. `None` for something that
    /// is only told, which has a Close button.
    pub confirm: Option<(String, bool)>,
}

/// The Apps tab: the machine's switch for app windows, and its programs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppsVm {
    /// Optional guidance with a shortcut to this machine's Display tab.
    pub graphics_advice: Option<String>,
    /// Optional host-specific setup action.
    pub setup: Option<ButtonVm<DevicesAction>>,
    pub switch: SwitchVm<DevicesSwitch>,
    /// Why the switch counts only from the next start, when it does.
    pub note: Option<String>,
    /// "Programs Found in Windows" or "Programs in the Launcher".
    pub heading: String,
    /// How many are in the launcher, when the list shows.
    pub count: Option<String>,
    /// A line in place of the list or over it: what the page is doing, why it has no list, or that
    /// the machine is off.
    pub message: Option<String>,
    /// The page is asking the guest now.
    pub looking: bool,
    /// The message has a Try Again button.
    pub try_again: bool,
    pub programs: Vec<ProgramVm>,
    /// How many minor programs were left out, with a Show All button.
    pub more: Option<String>,
    pub footnote: String,
}

/// One program on the Apps tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProgramVm {
    /// Its launcher app id, which its actions name it by.
    pub id: String,
    pub name: String,
    /// "Open now, 2 windows", "Not running", and so on.
    pub subtitle: String,
    pub icon: Option<Arc<UiImage>>,
    pub can_open: bool,
    /// Its Open was pressed and the opening has not finished.
    pub opening: bool,
    pub in_launcher: bool,
    #[cfg(target_os = "macos")]
    pub mac_shortcut: Option<(String, bool)>,
}

/// The Devices area's switches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DevicesSwitch {
    #[default]
    Sound,
    StartWithPc,
    /// Pause a running machine when the Mac sleeps and resume it on wake.
    PauseOnSleep,
    VcachePin,
    #[cfg(target_os = "linux")]
    AutomaticRam,
    #[cfg(target_os = "linux")]
    Microphone,
    EntireCpu,
    /// Start Without a Jail.
    NoJail,
    /// Show Apps as Their Own Windows.
    AppWindows,
    /// Virtual TPM 2.0 (`swtpm`).
    Tpm,
    /// Secure Boot UEFI firmware.
    SecureBoot,
    /// Mac: a Linux machine's processors in x86's memory ordering (TSO), for x86 programs under FEX.
    Tso,
    /// Mac: a Linux machine gives the memory its guest has free back to the Mac.
    MemoryGiveBack,
    /// The plugin setting row of the Plugins card with this index, a toggle: see
    /// [`DevicesField::PluginSetting`].
    PluginSetting(u16),
}

/// The Devices area's rows of chips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DevicesChoice {
    /// The performance profile: cores, memory and pinning set in one go.
    #[default]
    Profile,
    /// Choose standard or automatic placement for the full CPU.
    CpuPlacement,
    /// Mac viewer close and app quit.
    OnClose,
    /// Scheduling policy for the vCPUs on a Linux host.
    HostScheduling,
    /// The plugin setting row of the Plugins card with this index, a choice.
    PluginSetting(u16),
}

/// The Devices area's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DevicesStepper {
    Cores,
    Ram,
    /// The video memory cap, in GiB.
    Vram,
}

/// What the area's controls ask of the host, as `UiAction::Devices`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevicesAction {
    Toggle(DevicesSwitch),
    #[cfg(target_os = "linux")]
    Printers,
    #[cfg(target_os = "linux")]
    AddPrinter {
        generation: u64,
        uri: String,
    },
    #[cfg(target_os = "linux")]
    RemovePrinter {
        generation: u64,
        receipt: String,
    },
    /// The machine's icon takes this glyph, or this colour, keeping the other.
    IconGlyph(MachineGlyph),
    IconTint(MachineTint),
    /// The machine's icon goes back to its kind's own.
    ResetIcon,
    Step(DevicesStepper, i32),
    /// The chip with this index of a row of them.
    Choose(DevicesChoice, usize),
    /// Opens or closes the longer explanation of the row with this id.
    Explain(String),
    /// Puts this text on the clipboard: the view sends it as `UiAction::CopyText`, which the window
    /// copies.
    Copy(String),
    /// The open question's answer: true for its confirm button.
    Answer(bool),
    /// Run the recipe's steps again in the running guest.
    RunRecipeAgain,
    /// Take Windows' extra apps out again.
    RunLeanAgain,
    /// Have Defender scan the left-out folders again.
    ScanAgain,
    /// Delete the machine, or remove it from the library; asks first.
    Remove,
    /// Look at the USB devices again.
    LookAtUsb,
    #[cfg(target_os = "linux")]
    UsbInfo(String),
    #[cfg(target_os = "linux")]
    UsbGroupMember {
        id: String,
        instance: u64,
        role: String,
    },
    #[cfg(target_os = "linux")]
    ClearUsbGroup,
    #[cfg(target_os = "linux")]
    UsbProvider(String),
    /// Review a host-side suggestion for the open USB row.
    #[cfg(target_os = "linux")]
    UseWindowsDriver(String),
    #[cfg(target_os = "linux")]
    StreamUsb(String),
    #[cfg(target_os = "linux")]
    StopUsbStream,
    /// Attach the USB device with this QEMU id, or detach it.
    AttachUsb(String),
    DetachUsb(String),
    /// Ask the guest for its programs again.
    LookAtApps,
    ShowAllApps,
    /// Open the program with this app id, starting the machine if it is off.
    OpenApp(String),
    /// Put the program with this app id in this desktop's launcher, or take it out.
    Launcher(String, bool),
    #[cfg(target_os = "macos")]
    MacShortcut(String, String, bool),
    /// Mac: reveal the machine's folder in Finder.
    ShowInFinder,
    /// Mac: reinstall the machine in place.
    StartOver,
    /// Mac: give the machine the name typed in `DevicesField::Name`.
    Rename,
    /// Add a plugin from a folder; the host opens a chooser.
    AddPlugin,
    /// Choose a standard ZIP and review it for this machine.
    AddPluginZip,
    /// Turn the plugin with this id on for the machine, which asks first when it hasn't agreed to it as
    /// it is, or off.
    PluginOn(String),
    PluginOff(String),
    TogglePluginSettings(String),
    /// Open the log of the plugin with this id's program on this machine.
    PluginLog(String),
    /// Review the terms without changing the pending installation or the plugin.
    PluginLicense(String),
    PluginZipLicense,
    PluginPermission(usize),
    ToggleReviewTrust,
    SetPluginTrust {
        id: String,
        trust: bool,
    },
    /// Take one of the user's plugins off every machine and delete it; asks first.
    RemovePlugin(String),
    /// Take what is typed in this field, from its button or Enter.
    Take(DevicesField),
}

/// The area's text fields, as `TextFieldId::Devices`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DevicesField {
    #[cfg(target_os = "linux")]
    UsbAlias(u64),
    /// Mac: the machine's name, on the Machine card.
    Name,
    /// The plugin setting row of the Plugins card with this index, a number or a line of text. A
    /// plugin's settings are rows its manifest declares, so the host counts them, in the order the card
    /// shows them, and finds the plugin and the key again by the index.
    PluginSetting(u16),
}

/// The row with `field`, on whichever of the area's cards it is.
fn field_row(area: &DevicesArea, field: DevicesField) -> Option<&FieldVm> {
    [&area.machine, &area.guest, &area.startup, &area.security, &area.plugins, &area.usb]
        .into_iter()
        .flatten()
        .flat_map(|card| card.rows.iter())
        .find_map(|row| match row {
            DevicesRow::Field(vm) if vm.field == field => Some(vm),
            _ => None,
        })
}

fn field_row_mut(area: &mut DevicesArea, field: DevicesField) -> Option<&mut FieldVm> {
    [
        &mut area.machine,
        &mut area.guest,
        &mut area.startup,
        &mut area.security,
        &mut area.plugins,
        &mut area.usb,
    ]
    .into_iter()
    .flatten()
    .flat_map(|card| card.rows.iter_mut())
    .find_map(|row| match row {
        DevicesRow::Field(vm) if vm.field == field => Some(vm),
        _ => None,
    })
}

/// The value a field shows.
pub(crate) fn read_field(model: &AppModel, field: DevicesField) -> String {
    model
        .current_machine()
        .and_then(|m| field_row(&m.areas.devices, field))
        .map(|vm| vm.value.clone())
        .unwrap_or_default()
}

/// Keeps what was typed in a field until the host's next model says it too.
pub(crate) fn write_field(model: &mut AppModel, field: DevicesField, value: String) {
    if let Some(vm) = model.current_machine_mut().and_then(|m| field_row_mut(&mut m.areas.devices, field)) {
        vm.value = value;
    }
}

/// What Enter in a field asks for, if anything.
pub(crate) fn submit(field: DevicesField) -> Option<UiAction> {
    match field {
        DevicesField::Name => Some(UiAction::Devices(DevicesAction::Rename)),
        #[cfg(target_os = "linux")]
        DevicesField::UsbAlias(_) => Some(UiAction::Devices(DevicesAction::Take(field))),
        DevicesField::PluginSetting(_) => Some(UiAction::Devices(DevicesAction::Take(field))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MachineVm;

    #[test]
    fn the_name_field_reads_and_keeps_what_is_typed_and_enter_renames() {
        let name_row = DevicesRow::Field(FieldVm {
            field: DevicesField::Name,
            title: "Name".into(),
            subtitle: String::new(),
            info: String::new(),
            value: "Fedora".into(),
            placeholder: String::new(),
            button: ButtonVm {
                label: "Rename".into(),
                action: DevicesAction::Rename,
                enabled: false,
                destructive: false,
            },
            error: None,
        });
        let mut machine = MachineVm { id: "lin".into(), ..Default::default() };
        machine.areas.devices.machine =
            Some(CardVm { title: "Machine".into(), note: String::new(), rows: vec![name_row] });
        let mut model =
            AppModel { machines: vec![machine], selected_machine: Some("lin".into()), ..Default::default() };
        assert_eq!(read_field(&model, DevicesField::Name), "Fedora");
        write_field(&mut model, DevicesField::Name, "Fedora Work".into());
        assert_eq!(read_field(&model, DevicesField::Name), "Fedora Work");
        assert_eq!(submit(DevicesField::Name), Some(UiAction::Devices(DevicesAction::Rename)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn usb_alias_text_and_enter_are_bound_to_the_selected_instance() {
        let field = DevicesField::UsbAlias(41);
        let row = DevicesRow::Field(FieldVm {
            field,
            title: "Alias".into(),
            subtitle: String::new(),
            info: String::new(),
            value: String::new(),
            placeholder: "Device name".into(),
            button: ButtonVm {
                label: "Save".into(),
                action: DevicesAction::Take(field),
                enabled: true,
                destructive: false,
            },
            error: None,
        });
        let mut machine = MachineVm { id: "win".into(), ..Default::default() };
        machine.areas.devices.usb =
            Some(CardVm { title: "USB Devices".into(), note: String::new(), rows: vec![row] });
        let mut model =
            AppModel { machines: vec![machine], selected_machine: Some("win".into()), ..Default::default() };
        write_field(&mut model, field, "Desk sensor".into());
        assert_eq!(read_field(&model, field), "Desk sensor");
        assert_eq!(read_field(&model, DevicesField::UsbAlias(42)), "");
        assert_eq!(submit(field), Some(UiAction::Devices(DevicesAction::Take(field))));
    }
}
