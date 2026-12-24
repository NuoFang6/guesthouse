//! How often a guest may restart that hardly comes up.

use std::time::Duration;

/// A guest that restarts sooner than this after its start has hardly come up.
pub(super) const QUICK_RESTART: Duration = Duration::from_secs(30);
/// How many such restarts in a row there may be.
pub(super) const MOST_QUICK_RESTARTS: u32 = 5;

/// The restarts of a guest that hardly came up in between. One that does nothing else would keep this PC
/// busy forever.
#[derive(Default)]
pub(super) struct Restarts {
    quick: u32,
}

impl Restarts {
    /// Counts one after the guest ran for `ran`, or says that it was one too many.
    pub(super) fn again_after(&mut self, ran: Duration) -> Result<(), String> {
        self.quick = if ran < QUICK_RESTART { self.quick + 1 } else { 0 };
        if self.quick <= MOST_QUICK_RESTARTS {
            return Ok(());
        }
        Err(format!(
            "The guest restarted {} times in a row, each time within {} seconds, so it isn't started again.",
            self.quick,
            QUICK_RESTART.as_secs()
        ))
    }
}
