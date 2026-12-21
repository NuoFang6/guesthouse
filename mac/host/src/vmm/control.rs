// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Runtime control trait shared across VMM backends (QEMU QMP and native `guesthouse-vmm`).

use crate::control::Stop;
use crate::playback::Output;
use std::io;

/// Runtime control plane for a running VM, independent of the underlying VMM wire protocol.
pub trait VmmControl: Send + Sync {
    /// Verifies that the VMM control socket accepts connections and answers a handshake/status.
    fn ping(&self) -> io::Result<()>;

    /// Returns whether the guest CPUs are currently running (`Some(true)`), paused (`Some(false)`),
    /// or `None` if the VMM replied without a boolean running flag.
    fn is_running(&self) -> io::Result<Option<bool>>;

    /// Pauses the guest CPUs and drains outstanding disk I/O.
    fn stop(&self) -> io::Result<Stop>;

    /// Resumes a paused guest.
    fn cont(&self) -> io::Result<()>;

    /// Sends an ACPI power-button press so the guest can shut down cleanly.
    fn powerdown(&self) -> io::Result<()>;

    /// Immediately resets the virtual machine hardware.
    fn reset(&self) -> io::Result<()>;

    /// Asks the VMM process to terminate immediately.
    fn quit(&self) -> io::Result<()>;

    /// Injects a key press and release identified by its QKeyCode (`qcode`, e.g. `"spc"`).
    fn send_key(&self, qcode: &str) -> io::Result<()>;

    /// Total bytes written to the main system drive (`hd`), if reported.
    fn bytes_written(&self) -> io::Result<Option<u64>>;

    /// Total bytes read from the installer disc (`cd`), if reported.
    fn disc_bytes_read(&self) -> io::Result<Option<u64>>;

    /// Reads (when `desired` is `None`) or updates `(level, muted)` on the VM's host audio mixer.
    fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<Output, String>;

    /// Inserts, swaps, or ejects the live removable disc (`path: None` ejects).
    fn change_disc(&self, path: Option<&str>, force: bool) -> Result<(), String>;

    /// Requests the guest OS to unlock and open its optical tray, then removes the medium.
    fn ask_guest_to_eject(&self) -> Result<(), String>;
}
