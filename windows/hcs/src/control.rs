//! A running machine asked through HCS, by the trait every host asks its own through ([`VmmControl`]).
//!
//! HCS has no reset, no keys and no counters for a machine, and Guesthouse never holds one here, so
//! those are left out and answer as not supported.

use crate::error::Error;
use crate::system::ComputeSystem;
pub use guesthouse_vm_control_core::{Stop, VmmControl};
use std::io;

/// The machine HCS knows by this name. It's opened anew for each question, so a call that waits for
/// the guest holds up nobody else's handle.
pub struct HcsControl {
    id: String,
}

impl HcsControl {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }

    /// `NotFound` for a machine HCS doesn't have, or won't open, which no failed call answers with.
    fn open(&self) -> io::Result<ComputeSystem> {
        ComputeSystem::open(&self.id).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("HCS has no machine {}.", self.id))
        })
    }
}

/// HCS's own words for what failed, kept whole.
fn said(error: Error) -> io::Error {
    io::Error::other(error)
}

impl VmmControl for HcsControl {
    fn is_running(&self) -> io::Result<Option<bool>> {
        let properties = self.open()?.properties().map_err(said)?;
        Ok((properties.running() || properties.stopped()).then(|| properties.running()))
    }

    /// Needs the guest's shutdown service to be running, and waits for the guest to answer.
    fn powerdown(&self) -> io::Result<()> {
        self.open()?.shut_down().map_err(said)
    }

    /// As pulling its plug would.
    fn quit(&self) -> io::Result<()> {
        self.open()?.terminate().map_err(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_hcs_does_not_have_is_told_apart_from_a_call_that_failed() {
        let gone = HcsControl::new("guesthouse-test-no-such-machine");
        for answer in [gone.ping(), gone.powerdown(), gone.quit()] {
            assert_eq!(answer.unwrap_err().kind(), io::ErrorKind::NotFound);
        }
        // ERROR_NOT_FOUND, which a guest with no shutdown service gives, is a failed call.
        let refused = said(Error::new("Shutting down the machine m", 0x8007_0490_u32 as i32, None));
        assert_ne!(refused.kind(), io::ErrorKind::NotFound);
        assert_eq!(refused.to_string(), "Shutting down the machine m: error 0x80070490");
    }

    #[test]
    fn what_hcs_has_no_way_to_do_is_not_supported() {
        let machine = HcsControl::new("guesthouse-test-no-such-machine");
        assert_eq!(machine.reset().unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(machine.send_key("spc").unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
