//! Moves a machine from Hyper-V to Guesthouse's own VMM: the part of `crate::moving_over` that asks Windows.

use super::{Parts, state};
use crate::firmware_state::Held;
use crate::machine::Guest;
use crate::moving_over::{self, New, has_a_disk, has_bitlocker, may_move};
use crate::native_vmm::{Launch, Start, Tpm, missing};
use crate::settings::BootSettings;
use crate::snapshots;
use crate::windows::{RealDisks, open_machine_disk, volumes};
use guesthouse_hcs::{partitions, whp};
use std::fs;
use std::path::Path;

/// Whether a Windows guest may be moved. Not before one was seen to start after it: the driver for its new disk
/// has to be turned on in the guest just before it's shut down on Hyper-V, and nothing does that yet.
const WINDOWS_MAY_MOVE: bool = false;
/// Enough of a partition to see BitLocker's mark, and whole blocks on every disk.
const HEAD_BYTES: usize = 4096;

/// Moves the stopped machine, and says which snapshot is its way back. `is_ready` is its user's word that the system
/// in it starts there. Whoever asks turns Native Backend on once this is done, and keeps the machine from starting
/// until then.
pub fn move_over(settings: &BootSettings, is_ready: bool, now: u64) -> Result<u64, String> {
    let Parts { start, switch, .. } = Parts::installed()?;
    whp::available()?;
    has_a_disk(settings)?;
    let disk = &settings.disk;
    // A snapshot cut short by a crash is finished or undone first, as before a start.
    snapshots::repair(disk, &RealDisks)?;
    let record = may_move(disk)?;
    let is_windows = record.guest == Guest::Windows;
    if is_windows && !WINDOWS_MAY_MOVE {
        let refused = "A Windows machine can't be moved to Guesthouse's own VMM yet. It stays on Hyper-V.";
        return Err(refused.into());
    }
    // As the machine will be there. A start would refuse it for the rest.
    let launch = Launch {
        start,
        held: Held::Own,
        tpm: Some(Tpm::Full),
        can_have_hyper_vs_devices: whp::has_hyper_vs_devices(),
        can_bridge: switch.is_some(),
        no_nesting: whp::can_nest().err(),
        has_few_rights: true,
        console_log: disk.with_extension("console.log"),
    };
    let missing = missing(settings, &record, &launch);
    if !missing.is_empty() {
        let missing = missing.join("; ");
        return Err(format!(
            "Guesthouse's own VMM can't run this machine yet: {missing}. It stays on Hyper-V."
        ));
    }
    let Some(Start::Firmware(firmware)) = &launch.start else {
        return Err("The firmware that starts a machine isn't there.".into());
    };
    let first = firmware.first_variables(record.guest);
    #[allow(clippy::disallowed_methods)] // the host's own file, which the installer brings
    let variables = fs::read(first).map_err(|error| format!("{}: {error}", first.display()))?;
    let has_bitlocker = is_windows && any_has_bitlocker(disk)?;
    let new = New { variables, make_tpm: &state::make_tpm };
    moving_over::move_over(disk, has_bitlocker, is_ready, new, now, &RealDisks)
}

/// Whether any partition on a Windows guest's disk has it. One that can't be read may, so that is an error. The disk
/// is attached to this PC only while this runs, and nothing can write to it.
fn any_has_bitlocker(disk: &Path) -> Result<bool, String> {
    let mut attached = open_machine_disk(disk)?;
    attached.attach_to_read().map_err(|error| error.to_string())?;
    volumes(&attached)?;
    let drive = attached.device_number().and_then(partitions::drive).map_err(|error| error.to_string())?;
    for part in &drive.partitions {
        let head = partitions::read_head(&drive, part, HEAD_BYTES).map_err(|error| error.to_string())?;
        if has_bitlocker(&head) {
            return Ok(true);
        }
    }
    Ok(false)
}
