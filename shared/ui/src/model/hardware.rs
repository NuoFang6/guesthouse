//! A machine's memory, processors, card and firmware switches.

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
    /// Whether its switch can be pressed.
    pub can_change_native: bool,
    pub dirty: bool,
    pub saving: bool,
    pub can_edit: bool,
    pub apply_hint: Option<String>,
}

impl HardwareDraftVm {
    /// What is said beside the switch for Guesthouse's own VMM.
    pub fn about_native(&self) -> String {
        match &self.native_refused {
            Some(why) => format!("{NATIVE_TEXT} It can't be used now. {why}"),
            None => NATIVE_TEXT.to_owned(),
        }
    }
}

const NATIVE_TEXT: &str = "Guesthouse's own VMM runs the machine in place of Hyper-V. It's new, and starting a \
                           machine says what it lacks. Choose before the machine's first start, as it stays with \
                           the one that ran it first.";
