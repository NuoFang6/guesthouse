//! Whether machines can run on Guesthouse's own VMM here.

use super::{Parts, bridge};
use crate::hyper_v::{platform_from, platform_refusal};
use crate::windows::hyper_v::KeptFeature;
use guesthouse_control::{HyperV, NativeVmm};
use guesthouse_hcs::whp;

/// Whether a machine of the app's may start on Guesthouse's own VMM. **This is the one place that switches it on.**
///
/// It's off until machines of the installed app have been seen on it from their making to their shutdown. The
/// service's checks of a machine's disk, for which it was off before, are there. Until it's on, nothing of it shows
/// in the app, and no machine starts.
pub(super) const MAY_START: bool = false;
pub(super) const NOT_YET: &str = "Guesthouse's own VMM isn't ready to run machines yet. Turn off Native \
                                  Backend on the machine's Hardware page, and Hyper-V runs it.";

/// Whether this PC can run a machine on it: all of its parts are here, and Windows has what it runs on. There is no
/// reason while it's switched off for every PC, as nobody could do anything about that.
pub fn available(platform: &KeptFeature) -> NativeVmm {
    if !MAY_START {
        return NativeVmm::default();
    }
    can_run_with(Parts::installed(), || platform_from(whp::available(), || platform.reading()))
}

/// Whether a machine can be put on a network of this PC's.
pub fn can_bridge() -> bool {
    bridge::installed().is_some()
}

/// Whether this PC can run a machine with these parts, or the first thing that it lacks for that. `platform` is where
/// Windows' feature stands, which is only asked with every part there.
pub(super) fn can_run_with(parts: Result<Parts, String>, platform: impl FnOnce() -> HyperV) -> NativeVmm {
    if let Err(reason) = parts.and_then(|parts| parts.are_there()) {
        return NativeVmm { available: false, reason: Some(reason), platform: HyperV::Unsaid };
    }
    let platform = platform();
    let reason = platform_refusal(&platform);
    NativeVmm { available: reason.is_none(), reason, platform }
}
