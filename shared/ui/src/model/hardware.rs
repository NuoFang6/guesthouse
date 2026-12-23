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
    /// Whether the machine can be put on Guesthouse's own VMM here, or is on it already.
    pub show_native: bool,
    pub native: bool,
    pub dirty: bool,
    pub saving: bool,
    pub can_edit: bool,
    pub apply_hint: Option<String>,
}
