//! A machine's memory, processors, card and firmware switches.

use super::UiAction;

/// Editable compute, memory, firmware, and GPU configuration for a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HardwareDraftVm {
    pub memory_gb: u32,
    pub memory_min_gb: u32,
    pub memory_max_gb: u32,
    pub cpus: u32,
    pub cpus_min: u32,
    pub cpus_max: u32,
    pub gpu_mode: String,
    pub gpu_modes: Vec<String>,
    pub gpu_name: String,
    /// Why the card changed by itself, if it did.
    pub card_note: Option<String>,
    pub show_dlss: bool,
    pub dlss: bool,
    pub show_tpm: bool,
    pub tpm: bool,
    pub nested_virtualization: bool,
    /// Whether there is a switch for Guesthouse's own VMM.
    pub show_native: bool,
    pub native: bool,
    /// Why the machine can't be put on it on this PC now. One that is on it can still be taken off.
    pub native_refused: Option<String>,
    /// Whether it starts from this PC's own partitions, and so doesn't stay with the VMM that ran it first.
    pub on_own_partitions: bool,
    /// Whether its switch can be pressed.
    pub can_change_native: bool,
    /// What Guesthouse's own VMM waits for in Windows, if that can be done something about here.
    pub platform: Option<PlatformVm>,
    /// Whether the guest has this PC's camera, for which there is a switch only on Guesthouse's own VMM.
    pub camera: bool,
    pub dirty: bool,
    pub saving: bool,
    pub can_edit: bool,
    pub apply_hint: Option<String>,
}

impl HardwareDraftVm {
    /// What is said beside the switch for Guesthouse's own VMM.
    pub fn about_native(&self) -> String {
        about_native(self.native_refused.as_deref(), self.on_own_partitions)
    }
}

/// The same, where the switch can't be turned on for the reason in `refused`.
pub(crate) fn about_native(refused: Option<&str>, on_own_partitions: bool) -> String {
    let when = if on_own_partitions { ON_OWN_PARTITIONS } else { STAYS_WITH_THE_FIRST };
    match refused {
        Some(why) => format!("{NATIVE_TEXT} {when} It can't be used now. {why}"),
        None => format!("{NATIVE_TEXT} {when}"),
    }
}

/// Windows Hypervisor Platform while it isn't on: what to say of it, and its button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformVm {
    pub about: String,
    pub button: String,
    pub can_press: bool,
    pub action: UiAction,
}

const NATIVE_TEXT: &str = "Guesthouse's own VMM runs the machine in place of Hyper-V. It's new, and starting a \
                           machine says what it lacks.";
const STAYS_WITH_THE_FIRST: &str =
    "Choose before the machine's first start, as it stays with the one that ran it first.";
const ON_OWN_PARTITIONS: &str = "This machine starts from this PC's own partitions, so it doesn't stay with the \
                                 one that ran it first. Only Hyper-V sets up the system there, and has to do so \
                                 again first if an older Guesthouse did it or it wasn't finished.";
