// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Runtime control trait shared across VMM backends (QEMU QMP and native `guesthouse-vmm`).
//!
//! Every host can say whether a VM runs and ask its guest to shut down. The rest depends on what runs
//! the VM, so a host leaves out what it has no way to do, and that answers as not supported.

use std::io;
use std::time::Duration;

#[derive(Debug)]
pub enum Stop {
    Held,
    /// The command reached the socket but we could not establish whether the VMM stopped, or that everything its
    /// disks had to write was written. The error says which. `is_running` tells whether the guest is held.
    Unconfirmed(io::Error),
}

/// A distinct refusal the app can offer to override on a second click.
pub const DISC_LOCKED: &str = "The guest has locked the disc. Unmount it in the guest or choose Force Eject.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Mixer { level: u8, muted: bool },
    LegacyCoreAudio,
}

/// Runtime control plane for a running VM, independent of the underlying VMM wire protocol.
pub trait VmmControl: Send + Sync {
    /// Verifies that the VMM control socket accepts connections and answers a handshake/status.
    fn ping(&self) -> io::Result<()> {
        self.is_running().map(drop)
    }

    /// Returns whether the guest CPUs are currently running (`Some(true)`), paused (`Some(false)`),
    /// or `None` if the VMM replied without a boolean running flag.
    fn is_running(&self) -> io::Result<Option<bool>>;

    /// Pauses the guest CPUs and drains outstanding disk I/O.
    fn stop(&self) -> io::Result<Stop> {
        Err(unsupported("hold a running VM"))
    }

    /// Pauses the guest CPUs and drains outstanding disk I/O, keeping any error reported alongside a
    /// held guest (such as a disk that failed to flush while the vCPUs stayed paused).
    fn stop_with_warning(&self) -> io::Result<(Stop, Option<io::Error>)> {
        self.stop().map(|stop| (stop, None))
    }

    /// Resumes a paused guest.
    fn cont(&self) -> io::Result<()> {
        Err(unsupported("let a held VM go on"))
    }

    /// Sends an ACPI power-button press so the guest can shut down cleanly.
    fn powerdown(&self) -> io::Result<()>;

    /// Asks the guest to shut down and to end programs that don't want to go, with what isn't saved in them. A
    /// host that can't say that to a guest only asks it once more.
    fn powerdown_by_force(&self) -> io::Result<()> {
        self.powerdown()
    }

    /// Immediately resets the virtual machine hardware.
    fn reset(&self) -> io::Result<()> {
        Err(unsupported("reset a running VM"))
    }

    /// Asks the VMM process to terminate immediately.
    fn quit(&self) -> io::Result<()> {
        Err(unsupported("end a running VM"))
    }

    /// Injects a key press and release identified by its QKeyCode (`qcode`, e.g. `"spc"`).
    fn send_key(&self, qcode: &str) -> io::Result<()> {
        Err(unsupported(&format!("press {qcode} in a running VM")))
    }

    /// How long ago a person last pressed a key in the VM, if one ever did and the VMM says so.
    fn last_key(&self) -> io::Result<Option<Duration>> {
        Ok(None)
    }

    /// Whether the guest's own system has written to the serial port. What its firmware and a boot loader show there
    /// doesn't count. `None` if the VMM can't tell.
    fn system_said(&self) -> io::Result<Option<bool>> {
        Ok(None)
    }

    /// Total bytes written to the main system drive (`hd`), if reported.
    fn bytes_written(&self) -> io::Result<Option<u64>> {
        Ok(None)
    }

    /// Total bytes read from the installer disc (`cd`), if reported.
    fn disc_bytes_read(&self) -> io::Result<Option<u64>> {
        Ok(None)
    }

    /// Reads (when `desired` is `None`) or updates `(level, muted)` on the VM's host audio mixer.
    fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<Output, String> {
        let doing = if desired.is_some() { "set" } else { "read" };
        Err(unsupported(&format!("{doing} a running VM's volume")).to_string())
    }

    /// Inserts, swaps, or ejects the live removable disc (`path: None` ejects).
    fn change_disc(&self, path: Option<&str>, force: bool) -> Result<(), String> {
        let _ = (path, force);
        Err(unsupported("change a running VM's disc").to_string())
    }

    /// Requests the guest OS to unlock and open its optical tray, then removes the medium.
    fn ask_guest_to_eject(&self) -> Result<(), String> {
        Err(unsupported("ask a guest for its disc").to_string())
    }
}

/// What a host answers when it has no way to do something to a running VM.
pub fn unsupported(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("This host can't {what}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host with only what every host has.
    struct Least(io::ErrorKind);

    impl VmmControl for Least {
        fn is_running(&self) -> io::Result<Option<bool>> {
            Err(self.0.into())
        }

        fn powerdown(&self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn what_a_host_leaves_out_says_so_and_never_seems_to_work() {
        let vm = Least(io::ErrorKind::NotConnected);
        let refusals = [vm.stop().map(drop), vm.cont(), vm.reset(), vm.quit(), vm.send_key("spc")];
        for refusal in refusals {
            assert_eq!(refusal.unwrap_err().kind(), io::ErrorKind::Unsupported);
        }
        assert_eq!(vm.change_disc(None, true).unwrap_err(), "This host can't change a running VM's disc.");
        assert!(vm.ask_guest_to_eject().is_err());
        assert!(vm.audio_mixer(None).is_err());
        assert!(vm.audio_mixer(Some((50, false))).is_err());
        assert_eq!(vm.bytes_written().unwrap(), None, "a count nobody keeps isn't zero");
        assert_eq!(vm.disc_bytes_read().unwrap(), None);
        assert_eq!(vm.last_key().unwrap(), None);
        assert_eq!(vm.system_said().unwrap(), None);
    }

    #[test]
    fn a_vm_that_can_be_asked_whether_it_runs_answers_a_ping() {
        assert_eq!(
            Least(io::ErrorKind::NotConnected).ping().unwrap_err().kind(),
            io::ErrorKind::NotConnected
        );
    }
}
