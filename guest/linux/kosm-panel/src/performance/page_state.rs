//! Pure state helpers for the Performance page with no GPUI dependency so every rule is tested on
//! every system: `LookState` tracks generation counters and completion of the parallel looks
//! (`Copy results`, `Look again`, `Forget my results`), and `RunFacts` captures the chip and
//! active driver from the fresh look taken right before a benchmark run starts.

use super::format;
use super::model::System;

/// Generations returned when starting a look, used to drop stale background completions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LookTokens {
    pub look: u64,
    pub results: u64,
}

/// Which parts of a completed local lookup (`gravitymark::find` + `results::load`) are still fresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalAccept {
    pub apply_install: bool,
    pub apply_results: bool,
}

/// Chip and bare driver captured by the fresh `system::look()` run right before a benchmark queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunFacts {
    pub chip: Option<String>,
    pub driver: Option<String>,
}

impl RunFacts {
    /// Captures chip and bare driver strictly from `sys`, never guessing a chip when unknown.
    pub(crate) fn from_system(sys: &System) -> Self {
        Self {
            chip: sys.chip.clone().filter(|c| !c.is_empty()),
            driver: sys.driver.as_deref().and_then(format::bare_driver_version),
        }
    }
}

/// Tracks in-flight Performance page looks and decides when `probing`, `Copy results` and
/// `Look again` are active.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LookState {
    look_generation: u64,
    results_generation: u64,
    local_looking: bool,
    system_looking: bool,
    supports_looking: bool,
    has_system: bool,
    has_supports: bool,
}

impl LookState {
    /// Starts a new look if neither a benchmark nor another look is already running.
    pub(crate) fn begin(&mut self, running: bool) -> Option<LookTokens> {
        if !self.can_refresh(running) {
            return None;
        }
        self.look_generation += 1;
        self.results_generation += 1;
        self.local_looking = true;
        self.system_looking = true;
        self.supports_looking = true;
        Some(LookTokens { look: self.look_generation, results: self.results_generation })
    }

    /// True while either the system look or the graphics driver probes are still running.
    pub(crate) fn probing(&self) -> bool {
        self.system_looking || self.supports_looking
    }

    /// True while graphics API driver probes are still streaming in.
    pub(crate) fn supports_looking(&self) -> bool {
        self.supports_looking
    }

    /// True while any part of a look is running.
    pub(crate) fn is_looking(&self) -> bool {
        self.local_looking || self.system_looking || self.supports_looking
    }

    /// True when "Look again" may start a new look.
    pub(crate) fn can_refresh(&self, running: bool) -> bool {
        !running && !self.is_looking()
    }

    /// True once both system facts and driver answers are present and no look is still probing.
    pub(crate) fn can_copy(&self) -> bool {
        !self.probing() && self.has_system && self.has_supports
    }

    /// True if `look_gen` still matches the active look generation.
    pub(crate) fn is_current(&self, look_gen: u64) -> bool {
        self.look_generation == look_gen
    }

    /// Finishes the fast local task (`gravitymark::find` + `results::load`), telling the caller
    /// whether install and saved results are still current.
    pub(crate) fn finish_local(&mut self, tokens: LookTokens) -> LocalAccept {
        if self.look_generation != tokens.look {
            return LocalAccept { apply_install: false, apply_results: false };
        }
        self.local_looking = false;
        LocalAccept { apply_install: true, apply_results: self.results_generation == tokens.results }
    }

    /// Finishes the `system::look()` task. Returns `true` if its result should be applied.
    pub(crate) fn finish_system(&mut self, look_gen: u64) -> bool {
        if self.look_generation != look_gen {
            return false;
        }
        self.system_looking = false;
        self.has_system = true;
        true
    }

    /// Finishes the graphics API probe stream. Returns `true` if its answers should be applied.
    pub(crate) fn finish_supports(&mut self, look_gen: u64) -> bool {
        if self.look_generation != look_gen {
            return false;
        }
        self.supports_looking = false;
        self.has_supports = true;
        true
    }

    /// Records that `system` was refreshed outside a full look (at the start of a benchmark run).
    pub(crate) fn mark_system_present(&mut self) {
        self.has_system = true;
    }

    /// Makes any running look's saved results stale without cancelling its system/driver probes.
    pub(crate) fn invalidate_results(&mut self) {
        self.results_generation += 1;
    }

    /// Invalidates all older looks (used when starting a benchmark queue).
    pub(crate) fn invalidate_all(&mut self) {
        self.look_generation += 1;
        self.results_generation += 1;
        self.local_looking = false;
        self.system_looking = false;
        self.supports_looking = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probing_and_copy_results_wait_for_both_system_and_supports() {
        let mut look = LookState::default();
        assert!(!look.can_copy());
        assert!(look.can_refresh(false));
        assert!(!look.can_refresh(true));

        // System finishes before supports: still probing, Copy disabled, Look again disabled.
        let tok = look.begin(false).unwrap();
        assert!(look.probing());
        assert!(!look.can_copy());
        assert!(!look.can_refresh(false));
        assert!(look.begin(false).is_none());

        assert!(look.finish_system(tok.look));
        assert!(look.probing(), "probing must stay true until supports also finish");
        assert!(!look.can_copy(), "Copy must wait for driver answers");
        assert!(!look.can_refresh(false));

        let local = look.finish_local(tok);
        assert_eq!(local, LocalAccept { apply_install: true, apply_results: true });
        assert!(look.probing());
        assert!(!look.can_copy());

        assert!(look.finish_supports(tok.look));
        assert!(!look.probing());
        assert!(look.can_copy());
        assert!(look.can_refresh(false));

        // Reverse order on a second look (supports finishes before system): probing stays true
        // until system finishes too, and Copy stays disabled until both are done.
        let tok2 = look.begin(false).unwrap();
        assert!(look.probing());
        assert!(!look.can_copy());
        assert!(look.finish_supports(tok2.look));
        assert!(look.probing(), "probing must stay true until system::look finishes");
        assert!(!look.can_copy());
        assert!(!look.can_refresh(false));
        assert!(look.finish_local(tok2).apply_results);
        assert!(look.finish_system(tok2.look));
        assert!(!look.probing());
        assert!(look.can_copy());
        assert!(look.can_refresh(false));
    }

    #[test]
    fn forget_makes_running_looks_saved_results_stale_without_stalling_probing() {
        let mut look = LookState::default();
        let tok = look.begin(false).unwrap();

        // User clicks "Forget my results" while the look is still running.
        look.invalidate_results();

        // The running look's `results::load()` is stale, while install/system/supports still finish.
        let local = look.finish_local(tok);
        assert_eq!(local, LocalAccept { apply_install: true, apply_results: false });
        assert!(look.finish_system(tok.look));
        assert!(look.finish_supports(tok.look));
        assert!(!look.probing());
        assert!(look.can_copy());
        assert!(look.can_refresh(false));
    }

    #[test]
    fn run_facts_takes_fresh_chip_and_driver_without_guessing_unknown_chip() {
        let active = System {
            chip: Some("Apple M5".to_owned()),
            chip_missing: None,
            guest: "Windows 11 Pro".to_owned(),
            processors: Some(8),
            memory_bytes: Some(18 * (1 << 30)),
            driver: Some("ruxnwddm 0.4.4.0".to_owned()),
        };
        assert_eq!(
            RunFacts::from_system(&active),
            RunFacts { chip: Some("Apple M5".to_owned()), driver: Some("0.4.4".to_owned()) }
        );

        let missing = System {
            chip: None,
            chip_missing: Some("the Mac's graphics process is not running".to_owned()),
            driver: None,
            ..active
        };
        assert_eq!(RunFacts::from_system(&missing), RunFacts { chip: None, driver: None });
    }
}
