// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Read and adjust the macOS host mixer belonging to a single VM.
use crate::{store, vmm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Mixer { level: u8, muted: bool },
    LegacyCoreAudio,
}

pub fn update(id: &str, desired: Option<(u8, bool)>) -> Result<Output, String> {
    let machines = store::default_folder().ok_or("The machines folder is unavailable.")?;
    store::find(&machines, id)?;
    let run_dir = store::run_folder(&machines, id);
    vmm::control_for_run_dir(&run_dir).audio_mixer(desired)
}
