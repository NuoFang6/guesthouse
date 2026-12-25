//! What the Performance page knows. A value nobody measured or answered is `None` or a reason in
//! words; nothing here is a guess.

use crate::monitor::model::Api;

/// The order in which the page lists the APIs.
pub const APIS: [Api; 4] = [Api::Direct3D12, Api::Vulkan, Api::Direct3D11, Api::OpenGl];

/// What asking the installed driver for an API came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Support {
    /// A device was made on the Mac's GPU.
    Works {
        /// As people write it: "12_1", "1.4", "4.6".
        version: String,
        /// The device's or renderer's own name, as the driver gave it.
        device: String,
    },
    /// The API answers, but it draws on the processors.
    Software { version: String, device: String },
    /// This system has no driver of its own for the API; a layer turns it into another one, the
    /// named program brings that layer, and nothing was asked here.
    Translated { by: String, into: Api },
    /// Nothing here answers for the API.
    Missing(String),
    /// Something answers and then fails, crashes or takes too long.
    Failed(String),
}

/// One API of the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiSupport {
    pub api: Api,
    pub support: Support,
}

/// What the guest runs on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct System {
    /// The Mac's GPU by Metal's name, such as "Apple M5"; on a Mac that is the chip's name.
    pub chip: Option<String>,
    /// Why there is no chip name.
    pub chip_missing: Option<String>,
    /// "Fedora Linux 45", "Windows 11 Pro".
    pub guest: String,
    pub processors: Option<u32>,
    pub memory_bytes: Option<u64>,
    /// The Kosmodrom driver package's version in this guest.
    pub driver: Option<String>,
}

/// Which system a result was measured in. A result is only compared with results of either guest
/// under the same `Preset`, and the page names the guest beside each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Guest {
    Linux,
    Windows,
}

impl Guest {
    pub const HERE: Guest = if cfg!(windows) { Guest::Windows } else { Guest::Linux };

    pub fn label(self) -> &'static str {
        match self {
            Guest::Linux => "Linux",
            Guest::Windows => "Windows",
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Guest::Linux => "linux",
            Guest::Windows => "windows",
        }
    }
}

/// Everything that has to be equal for two results to be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Preset {
    pub width: u32,
    pub height: u32,
    pub asteroids: u32,
    pub temporal: bool,
}

impl Preset {
    /// The preset the page starts, and the one the reference results have.
    pub const STANDARD: Preset = Preset { width: 1920, height: 1080, asteroids: 200_000, temporal: true };
}

/// One finished run of the benchmark.
#[derive(Clone, Debug, PartialEq)]
pub struct BenchResult {
    pub chip: Option<String>,
    pub guest: Guest,
    pub api: Api,
    pub preset: Preset,
    /// GravityMark's version, "1.89".
    pub program_version: String,
    pub driver: Option<String>,
    /// The score the benchmark printed; never computed here.
    pub score: Option<u32>,
    pub fps: f32,
    /// 1 / median frame delta from the times file, when measured.
    pub median_fps: Option<f32>,
    /// The mean rate of the slowest hundredth of the pictures.
    pub low_fps: Option<f32>,
    /// Seconds since 1970.
    pub unix: u64,
    /// What the reader has to know about this result, such as a display that held it back.
    pub note: Option<String>,
}

impl BenchResult {
    /// Whether the two may stand in one comparison.
    pub fn comparable(&self, other: &BenchResult) -> bool {
        self.api == other.api && self.preset == other.preset && self.program_version == other.program_version
    }
}
