//! The Display area: the screen's size, rate and HDR, the GPU a machine gets, the Linux guest's GPU, the Windows card, the NVAPI wrapper and the stream clocks.
//!
//! GTK source to match: `linux/app-gtk/src/settings/` display, gpu_choice, gpu_preview, linux_gpu, windows_card, nvapi_wrapper, stream_clocks; `window/screen_hdr/`. The view is `display_view.rs`; `shared/ui/README.md` says how to add to
//! both.
//!
//! The row types here (`SwitchVm`, `ChoiceVm`, `NoteVm`, `CardVm`) are plain and generic over what a
//! row's control asks, so the Devices area draws its rows with them too (`display_view/rows.rs`).

use crate::model::{AppModel, UiAction};

/// What the area shows for one machine, in `MachineVm::areas.display`. Each section is an `Option`: a host that
/// leaves it `None` (the Windows app leaves all of them) shows nothing of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayArea {
    /// The Display card's Screen Size row (GTK: `settings/display.rs`, Windows machines only).
    pub screen: Option<ScreenSizeVm>,
    /// The Display card's Refresh Rate row, with its custom rate (Windows machines only).
    pub rate: Option<RateVm>,
    /// The rest of the Display card: HDR and the display driver.
    pub display_rows: Vec<DisplayRow>,
    /// The Viewer card on the Display tab: the overlay, the bar, fullscreen, matching the window.
    pub viewer: Option<CardVm<DisplayRow>>,
    /// The GPU card on the Overview tab: the Windows card, Ubuntu's or a Linux guest's GPU and its AMD
    /// card, macOS's and Android's card.
    pub gpu: Option<CardVm<DisplayRow>>,
    /// The Graphics card on the Advanced tab: the switches to turn off when a picture goes wrong.
    pub graphics: Option<CardVm<DisplayRow>>,
    /// The row whose longer explanation is open (`DisplayAction::Explain`), by its id.
    pub explained: Option<String>,
}

/// The sizes a machine's screen can be, and the one it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreenSizeVm {
    /// As the GTK app names them, "1920x1080" and so on (`app_core::SCREENS`).
    pub sizes: Vec<String>,
    /// Which of `sizes` the machine has.
    pub chosen: usize,
    /// False while the machine runs, or when the host can't change it now.
    pub can_edit: bool,
}

/// The rates a Windows machine's screen can have, and a rate of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RateVm {
    /// "60 Hz" and so on, then "Custom".
    pub labels: Vec<String>,
    pub chosen: usize,
    /// What the rate is now: set at each start, the screen as Windows has it, or the task's step.
    pub subtitle: String,
    pub info: String,
    pub can_edit: bool,
    /// The custom rate's field shows, with what it holds.
    pub custom: Option<String>,
    /// The line under the card: the range a custom rate may be in, or why one was refused.
    pub note: Option<String>,
    pub note_is_error: bool,
}

/// A switch on a row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwitchVm<K> {
    /// What the switch is, sent back when it is flipped; also the row's id.
    pub key: K,
    pub title: String,
    pub subtitle: String,
    /// The longer explanation behind the row's info button, empty for none.
    pub info: String,
    pub on: bool,
    pub can_edit: bool,
}

/// A row of chips, one of them chosen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChoiceVm<K> {
    pub key: K,
    pub title: String,
    pub subtitle: String,
    pub info: String,
    pub labels: Vec<String>,
    pub chosen: usize,
    pub can_edit: bool,
}

/// A row that says something, with buttons at its end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoteVm<A> {
    /// The row's id, for its info button and its elements.
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub info: String,
    /// Text in a monospace block under the row while its info is open, with a Copy button: commands
    /// to run, or what a recipe runs.
    pub block: Option<String>,
    pub buttons: Vec<ButtonVm<A>>,
}

/// A button on a row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ButtonVm<A> {
    pub label: String,
    pub action: A,
    pub enabled: bool,
    pub destructive: bool,
}

/// A card of rows with a title, and a line under the title (such as "The VM must be off to change
/// this."), empty for none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardVm<R> {
    pub title: String,
    pub note: String,
    pub rows: Vec<R>,
}

/// A row of the Display area's cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayRow {
    Switch(SwitchVm<DisplaySwitch>),
    Choice(ChoiceVm<DisplayChoice>),
    Note(NoteVm<DisplayAction>),
}

/// The Display area's switches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DisplaySwitch {
    #[default]
    Hdr,
    /// Faster Programs in a Window.
    WindowSpeed,
    Overlay,
    DirectFrames,
    HideBar,
    Fullscreen,
    MatchWindow,
    /// Ubuntu's GPU, a preview.
    GpuPreview,
    /// The forwarded GPU of a plain machine with a Linux in it.
    LinuxGpu,
    /// The NVAPI wrapper, called DLSS.
    Dlss,
    StreamClocks,
    /// Android's Play Services through microG.
    AndroidPlay,
    /// Retina pixel-exact scaling (Mac `ScreenPrefs.sharp`).
    SharpRetina,
}

/// The Display area's rows of chips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DisplayChoice {
    /// The card a Windows machine's GPU-PV runs on.
    #[default]
    WindowsCard,
    /// The AMD card of a Linux guest or macOS, or the NVIDIA card.
    AmdCard,
    /// The card Android draws on.
    AndroidCard,
    /// Mac fullscreen target monitor.
    FullscreenMonitor,
}

/// What the area's controls ask of the host, as `UiAction::Display`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayAction {
    /// The person picked `ScreenSizeVm::sizes[n]` for the current machine.
    ChooseScreenSize(usize),
    /// The person picked `RateVm::labels[n]`; the last is Custom, which opens the custom field.
    ChooseRate(usize),
    /// Apply the custom rate typed in its field.
    ApplyCustomRate,
    Toggle(DisplaySwitch),
    Choose(DisplayChoice, usize),
    /// Opens or closes the longer explanation of the row with this id.
    Explain(String),
    /// Install Guesthouse's display driver in the running Windows.
    InstallDriver,
    /// Queue the Windows session tools on the existing update stick.
    #[cfg(target_os = "macos")]
    UpdateWindowsTools,
}

/// The area's text fields, as `TextFieldId::Display`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DisplayField {
    /// The custom refresh rate, in Hz.
    CustomRate,
}

/// The value a field shows.
pub(crate) fn read_field(model: &AppModel, field: DisplayField) -> String {
    match field {
        DisplayField::CustomRate => model
            .current_machine()
            .and_then(|m| m.areas.display.rate.as_ref())
            .and_then(|rate| rate.custom.clone())
            .unwrap_or_default(),
    }
}

/// Keeps what was typed in a field until the host's next model says it too.
pub(crate) fn write_field(model: &mut AppModel, field: DisplayField, value: String) {
    match field {
        DisplayField::CustomRate => {
            if let Some(rate) = model.current_machine_mut().and_then(|m| m.areas.display.rate.as_mut()) {
                rate.custom = Some(value);
            }
        }
    }
}

/// What Enter in a field asks for, if anything.
pub(crate) fn submit(field: DisplayField) -> Option<UiAction> {
    match field {
        DisplayField::CustomRate => Some(UiAction::Display(DisplayAction::ApplyCustomRate)),
    }
}
