// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Automatic rest after the last Osmose window closes: who started or continued the machine,
//! what `on-close` means once no window is open, and the state machine that paces idle checks
//! and keeps a pause out of the middle of a program opening.

use crate::store::{self, OnClose};
use guesthouse_idle_core::Limits;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long no Osmose window must be open (and no program opened) before checking whether
/// Windows is quiet.
pub const EMPTY_FOR: Duration = Duration::from_secs(60);
/// How long to wait before looking again when Windows is still busy.
pub const LOOK_AGAIN: Duration = Duration::from_secs(60);
/// A viewer that stops refreshing its empty report (for example, after a crash) expires after
/// this long so the agent never pauses without a live viewer.
pub const STALE_AFTER: Duration = Duration::from_secs(45);
/// The last click closed the window, so a little less than [`EMPTY_FOR`] counts as quiet.
pub const INPUT_QUIET_SECONDS: u64 = 45;
/// Windows' own housekeeping with no window left to draw.
pub const QUIET_CORES: f64 = 0.25;
/// File in a machine's run folder noting that this run was started or continued for an app.
pub const NOTE_FILE: &str = "for-apps";
/// Debug-build override for [`EMPTY_FOR`] and [`LOOK_AGAIN`], in milliseconds.
pub const REST_WAIT_ENV: &str = "GUESTHOUSE_REST_WAIT_MS";
const PRIVATE: u32 = 0o600;

/// What becomes of the machine once its last Osmose window has closed and Windows is quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// It runs on.
    Nothing,
    Pause,
    Shutdown,
}

/// Why a paused machine is being continued, for automatic rest tracking.
#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContinueFor {
    /// A program was opened from Guesthouse, the Dock menu or a Mac shortcut.
    OpenApp,
    /// A click or key in a paused Osmose window woke the machine: keep whichever note it had.
    WakeWindow,
}

/// Wait before checking idleness (and between checks), shortened only in debug builds via
/// [`REST_WAIT_ENV`].
pub fn wait_from_env() -> Duration {
    crate::environment::text(REST_WAIT_ENV)
        .and_then(|text| text.parse::<u64>().ok())
        .map(|ms| Duration::from_millis(ms.max(100)))
        .unwrap_or(EMPTY_FOR)
}

/// Idle thresholds for resting after the last Osmose window closes.
pub fn limits(wait: Duration) -> Limits {
    let input_quiet_seconds = if wait >= EMPTY_FOR {
        INPUT_QUIET_SECONDS
    } else {
        (wait.as_secs().saturating_mul(3) / 4).min(INPUT_QUIET_SECONDS)
    };
    Limits { input_quiet_seconds, vcpu_cores: QUIET_CORES, ..Limits::default() }
}

/// What closing the last Osmose window means for a machine with these settings and state.
pub fn after_last_window(on_close: OnClose, for_apps: bool, installing: bool, can_pause: bool) -> After {
    if installing {
        return After::Nothing;
    }
    let wanted = match on_close {
        OnClose::Keep => After::Nothing,
        OnClose::Pause => After::Pause,
        OnClose::Shutdown => After::Shutdown,
        OnClose::Default if for_apps => After::Pause,
        OnClose::Default => After::Nothing,
    };
    if wanted == After::Pause && !can_pause { After::Nothing } else { wanted }
}

/// How the `for_apps` ownership note changes when a machine starts.
/// A guest's own restart (`again == true`) keeps whatever note the run had.
pub fn note_on_start(current: bool, for_apps: bool, again: bool) -> bool {
    if again { current } else { for_apps }
}

/// How the `for_apps` ownership note changes when a machine is continued.
/// - `None` (the user clicked Continue, or an older client): clears the note.
/// - `OpenApp`: sets the note only if this actually continued a paused machine; opening a
///   program on a machine that was already running leaves a user-started machine alone.
/// - `WakeWindow`: preserves the existing note.
pub fn note_on_continue(current: bool, was_paused: bool, why: Option<ContinueFor>) -> bool {
    match why {
        None => false,
        Some(ContinueFor::OpenApp) => was_paused || current,
        Some(ContinueFor::WakeWindow) => current,
    }
}

/// Opening Show Screen makes the machine the user's own, so it stays on.
pub fn note_on_show_screen() -> bool {
    false
}

/// Persists that the run in `run_dir` belongs to `machine_id` and came up only for an app.
pub fn write_note(run_dir: &Path, machine_id: &str) -> io::Result<()> {
    store::make_run_folder_private(run_dir)?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(PRIVATE)
        .open(run_dir.join(NOTE_FILE))?;
    file.write_all(machine_id.as_bytes())
}

/// Whether `run_dir` carries an app-only note for `machine_id`.
pub fn read_note(run_dir: &Path, machine_id: &str) -> bool {
    fs::read_to_string(run_dir.join(NOTE_FILE)).is_ok_and(|noted| noted.trim() == machine_id)
}

/// Removes any app-only note from `run_dir`.
pub fn remove_note(run_dir: &Path) {
    let _ = fs::remove_file(run_dir.join(NOTE_FILE));
}

/// Writes or removes the persisted note in `run_dir` to match `for_apps`.
pub fn sync_note(run_dir: &Path, machine_id: &str, for_apps: bool) {
    if for_apps {
        let _ = write_note(run_dir, machine_id);
    } else {
        remove_note(run_dir);
    }
}

/// Formats `guesthouse_idle_core::describe` lines into one compact log line.
pub fn on_one_line(lines: &[String]) -> String {
    let words = |line: &String| line.split_whitespace().collect::<Vec<_>>().join(" ");
    lines.iter().map(words).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("; ")
}

/// Pure per-machine state machine for pacing rest checks and cancelling them on races.
///
/// An idle check runs off the slots lock for a couple of seconds. Any event that invalidates
/// resting (a window appearing, a program opening, Show Screen, viewer close, or a state change)
/// advances `epoch`, so a finishing check from an older epoch cannot commit a pause or shutdown.
#[derive(Debug, Default, Clone)]
pub struct Tracker {
    empty_since: Option<Instant>,
    last_empty_seen: Option<Instant>,
    last_opening: Option<Instant>,
    looked: Option<Instant>,
    checking: Option<u64>,
    epoch: u64,
}

impl Tracker {
    /// The viewer reports Osmose is live on the normal desktop with zero open windows and no
    /// pending launches.
    pub fn report_empty(&mut self, now: Instant) {
        self.empty_since.get_or_insert(now);
        self.last_empty_seen = Some(now);
    }

    /// The viewer reports at least one open window, a non-normal desktop, or a pending launch.
    pub fn report_active(&mut self) {
        self.clear();
    }

    /// A program is being opened now (from Guesthouse, the Dock menu or a Mac shortcut).
    /// Resets the empty timer, starts a fresh grace window, and cancels any in-flight check.
    pub fn record_opening(&mut self, now: Instant) {
        self.last_opening = Some(now);
        self.clear();
    }

    /// Clears empty tracking and bumps the epoch (Show Screen, viewer closed, stale heartbeat).
    pub fn clear(&mut self) {
        self.empty_since = None;
        self.last_empty_seen = None;
        self.looked = None;
        self.epoch += 1;
    }

    /// The machine is no longer in `Running` (paused, stopping, starting, off).
    pub fn not_running(&mut self) {
        self.checking = None;
        self.clear();
    }

    /// The run ended completely.
    pub fn reset(&mut self) {
        let next = self.epoch + 1;
        *self = Self { epoch: next, ..Self::default() };
    }

    /// Whether an idle check is due at `now`. Returns the epoch token to pass to
    /// [`Self::finish_check`] when the check completes.
    pub fn due(
        &mut self,
        now: Instant,
        wait: Duration,
        look_again: Duration,
        stale_after: Duration,
    ) -> Option<u64> {
        if self.last_empty_seen.is_some_and(|seen| now.saturating_duration_since(seen) > stale_after) {
            self.clear();
            return None;
        }
        if self.checking.is_some() {
            return None;
        }
        let since = self.empty_since?;
        if now.saturating_duration_since(since) < wait
            || self.last_opening.is_some_and(|at| now.saturating_duration_since(at) < wait)
            || self.looked.is_some_and(|at| now.saturating_duration_since(at) < look_again)
        {
            return None;
        }
        self.looked = Some(now);
        self.checking = Some(self.epoch);
        Some(self.epoch)
    }

    /// Completes the idle check started under `epoch`. Returns `true` only if `quiet` is true and
    /// nothing has invalidated resting since `due` fired.
    pub fn finish_check(
        &mut self,
        epoch: u64,
        now: Instant,
        wait: Duration,
        stale_after: Duration,
        quiet: bool,
    ) -> bool {
        if self.checking == Some(epoch) {
            self.checking = None;
        }
        if !quiet || self.epoch != epoch || self.empty_since.is_none() {
            return false;
        }
        if self.last_empty_seen.is_none_or(|seen| now.saturating_duration_since(seen) > stale_after) {
            self.clear();
            return false;
        }
        self.last_opening.is_none_or(|at| now.saturating_duration_since(at) >= wait)
    }

    #[cfg(test)]
    pub fn is_checking(&self) -> bool {
        self.checking.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_machine_started_or_continued_for_a_program_rests_by_default() {
        assert_eq!(after_last_window(OnClose::Default, false, false, true), After::Nothing);
        assert_eq!(after_last_window(OnClose::Default, true, false, true), After::Pause);
        assert_eq!(after_last_window(OnClose::Keep, true, false, true), After::Nothing);
        assert_eq!(after_last_window(OnClose::Pause, false, false, true), After::Pause);
        assert_eq!(after_last_window(OnClose::Shutdown, false, false, true), After::Shutdown);
        assert_eq!(after_last_window(OnClose::Shutdown, true, false, true), After::Shutdown);
    }

    #[test]
    fn installing_or_unpausable_machines_stay_running() {
        assert_eq!(after_last_window(OnClose::Default, true, true, true), After::Nothing);
        assert_eq!(after_last_window(OnClose::Pause, true, true, true), After::Nothing);
        assert_eq!(after_last_window(OnClose::Shutdown, true, true, true), After::Nothing);
        assert_eq!(after_last_window(OnClose::Default, true, false, false), After::Nothing);
        assert_eq!(after_last_window(OnClose::Pause, false, false, false), After::Nothing);
        // Shutdown does not need pause support.
        assert_eq!(after_last_window(OnClose::Shutdown, false, false, false), After::Shutdown);
    }

    #[test]
    fn ownership_note_transitions_follow_who_started_or_continued_the_machine() {
        // User start vs app start, and guest self-restart preservation.
        assert!(!note_on_start(true, false, false));
        assert!(note_on_start(false, true, false));
        assert!(note_on_start(true, false, true));
        assert!(!note_on_start(false, true, true));

        // User Continue clears the note.
        assert!(!note_on_continue(true, true, None));
        assert!(!note_on_continue(true, false, None));

        // Opening a program sets the note only if it continued a paused machine.
        assert!(note_on_continue(false, true, Some(ContinueFor::OpenApp)));
        assert!(!note_on_continue(false, false, Some(ContinueFor::OpenApp)));
        assert!(note_on_continue(true, false, Some(ContinueFor::OpenApp)));

        // Waking a paused window preserves whichever note the machine had.
        assert!(note_on_continue(true, true, Some(ContinueFor::WakeWindow)));
        assert!(!note_on_continue(false, true, Some(ContinueFor::WakeWindow)));

        // Show Screen always clears the note.
        assert!(!note_on_show_screen());
    }

    #[test]
    fn persisted_note_matches_only_its_own_machine_id() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("Run/win");
        assert!(!read_note(&run, "win"));
        write_note(&run, "win").unwrap();
        assert!(read_note(&run, "win"));
        assert!(!read_note(&run, "other"));
        sync_note(&run, "win", false);
        assert!(!read_note(&run, "win"));
        sync_note(&run, "win", true);
        assert!(read_note(&run, "win"));
        remove_note(&run);
        assert!(!read_note(&run, "win"));
    }

    #[test]
    fn tracker_waits_empty_for_a_minute_and_rechecks_every_minute_when_busy() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut tracker = Tracker::default();

        assert_eq!(tracker.due(at(0), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);
        tracker.report_empty(at(100));
        assert_eq!(tracker.due(at(130), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);
        tracker.report_empty(at(130)); // heartbeat
        assert_eq!(tracker.due(at(159), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);

        // First look due at t = 160.
        let epoch = tracker.due(at(160), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER).unwrap();
        // While checking, no second look fires.
        assert_eq!(tracker.due(at(161), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);
        // Machine was busy: finish with quiet=false.
        assert!(!tracker.finish_check(epoch, at(162), EMPTY_FOR, STALE_AFTER, false));

        // Not looked at again until LOOK_AGAIN after t = 160.
        tracker.report_empty(at(190));
        assert_eq!(tracker.due(at(219), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);
        let epoch2 = tracker.due(at(220), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER).unwrap();
        assert!(tracker.finish_check(epoch2, at(222), EMPTY_FOR, STALE_AFTER, true));
    }

    #[test]
    fn a_window_or_program_opening_cancels_an_in_flight_check_and_resets_the_wait() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut tracker = Tracker::default();

        tracker.report_empty(at(0));
        tracker.report_empty(at(30));
        let epoch = tracker.due(at(60), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER).unwrap();

        // A program opens while the idle check is running.
        tracker.record_opening(at(61));
        assert!(!tracker.finish_check(epoch, at(62), EMPTY_FOR, STALE_AFTER, true));

        // Even if the viewer reports empty right away before the new window appears, the opening
        // grace window holds off resting for a full EMPTY_FOR.
        tracker.report_empty(at(62));
        tracker.report_empty(at(90));
        assert_eq!(tracker.due(at(120), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);
        let epoch2 = tracker.due(at(122), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER).unwrap();

        // A window appearing cancels the check and resets empty_since too.
        tracker.report_active();
        assert!(!tracker.finish_check(epoch2, at(123), EMPTY_FOR, STALE_AFTER, true));
        tracker.report_empty(at(200));
        tracker.report_empty(at(230));
        assert_eq!(tracker.due(at(259), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);
        assert!(tracker.due(at(260), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER).is_some());
    }

    #[test]
    fn a_stale_viewer_report_expires_and_never_pauses() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut tracker = Tracker::default();

        tracker.report_empty(at(0));
        // No heartbeat after t = 0: by t = 60 the viewer may have crashed.
        assert_eq!(tracker.due(at(60), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);

        // Even if a check started while fresh, an expired heartbeat at finish refuses to commit.
        tracker.report_empty(at(100));
        tracker.report_empty(at(130));
        let epoch = tracker.due(at(160), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER).unwrap();
        assert!(!tracker.finish_check(epoch, at(180), EMPTY_FOR, STALE_AFTER, true));
    }

    #[test]
    fn a_late_finish_from_an_older_check_cannot_clear_a_newer_check() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut tracker = Tracker::default();

        tracker.report_empty(at(0));
        tracker.report_empty(at(30));
        let old = tracker.due(at(60), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER).unwrap();

        // Machine paused for sleep and resumed; a new empty period begins.
        tracker.not_running();
        tracker.report_empty(at(100));
        tracker.report_empty(at(130));
        let fresh = tracker.due(at(160), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER).unwrap();
        assert_ne!(old, fresh);

        // Old worker finishes late: must not commit and must not clear `fresh`'s checking state.
        assert!(!tracker.finish_check(old, at(161), EMPTY_FOR, STALE_AFTER, true));
        tracker.report_empty(at(161));
        assert_eq!(tracker.due(at(162), EMPTY_FOR, LOOK_AGAIN, STALE_AFTER), None);
        // Fresh worker can still commit while fresh.
        assert!(tracker.finish_check(fresh, at(163), EMPTY_FOR, STALE_AFTER, true));
    }

    #[test]
    fn shortened_debug_wait_scales_input_quiet_window_proportionally() {
        assert_eq!(limits(EMPTY_FOR).input_quiet_seconds, INPUT_QUIET_SECONDS);
        assert_eq!(limits(EMPTY_FOR).vcpu_cores, QUIET_CORES);
        assert_eq!(limits(Duration::from_secs(8)).input_quiet_seconds, 6);
        assert_eq!(limits(Duration::from_secs(4)).input_quiet_seconds, 3);
    }

    #[test]
    fn one_line_joins_non_empty_trimmed_lines() {
        let lines = ["Last input       2 minutes ago", "", "Busy: the guest is using 117% of a core."];
        assert_eq!(
            on_one_line(&lines.map(str::to_owned)),
            "Last input 2 minutes ago; Busy: the guest is using 117% of a core."
        );
    }
}
