//! How often a guest may restart that hardly comes up.

use std::time::Duration;

/// A guest that restarts sooner than this after its start has hardly come up.
pub(super) const QUICK_RESTART: Duration = Duration::from_secs(30);
/// After so many of them in a row each next pause is twice the one before, up to so many times the first. An
/// installer or a big update can restart often and go on all the same, and one that never comes up leaves this PC
/// alone for most of the time.
const QUICK_RESTARTS_WITHOUT_A_WAIT: u32 = 5;
const LONGEST_PAUSE: u32 = 16;
/// How many such restarts in a row there may be.
pub(super) const MOST_QUICK_RESTARTS: u32 = 20;

/// The restarts of a guest that hardly came up in between. One that does nothing else would keep this PC
/// busy forever.
#[derive(Default)]
pub(super) struct Restarts {
    quick: u32,
}

impl Restarts {
    /// Counts one after the guest ran for `ran`, and gives how many times the usual pause comes before the next
    /// start, or says that it was one too many.
    pub(super) fn again_after(&mut self, ran: Duration) -> Result<u32, String> {
        self.quick = if ran < QUICK_RESTART { self.quick + 1 } else { 0 };
        if self.quick <= MOST_QUICK_RESTARTS {
            let doubled = self.quick.saturating_sub(QUICK_RESTARTS_WITHOUT_A_WAIT);
            return Ok((1 << doubled).min(LONGEST_PAUSE));
        }
        Err(format!(
            "The guest restarted {} times in a row, each time within {} seconds, so it isn't started again.",
            self.quick,
            QUICK_RESTART.as_secs()
        ))
    }
}
