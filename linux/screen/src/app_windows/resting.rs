//! A paused machine's windows, and the pause that comes once the last window has closed.
//!
//! Which machines rest is `guesthouse_app_core::app_windows::rest`'s to say. Here the windows are
//! counted: once there has been none for [`EMPTY_FOR`], and no program was opened in that time, the
//! machine is read for work it still does (a download, a call, someone connected to it), and paused
//! if there is none. A busy one is looked at again after [`LOOK_AGAIN`].
//!
//! The windows of a machine that is paused with some open stay, and say so in their titles. A click
//! or a key in one lets the machine go on.

use super::hub::AppWindowsHub;
use super::view::ViewRole;
use guesthouse_app_core::actions::{CONTINUE_TASK, KEEP_WORD, PAUSE_TASK};
use guesthouse_app_core::app_windows::Desktop;
use guesthouse_app_core::app_windows::rest::{After, after_last_window, hold_for_rest, since_opening};
use guesthouse_app_core::context::Context;
use guesthouse_app_core::idle::{Limits, Verdict, describe, judge, take};
use guesthouse_app_core::log::write_log;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::tasks::{State, launch, status};
use guesthouse_daemon::slot::Slot;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long the machine has to have had no window. A program closed and opened again soon should not
/// find it asleep, and one that closes its window to open another has the time for it.
pub const EMPTY_FOR: Duration = Duration::from_secs(60);
pub const LOOK_AGAIN: Duration = Duration::from_secs(60);
/// The last click counts as input. It closed the window, so a little less than [`EMPTY_FOR`] is quiet.
const INPUT_QUIET: u64 = 45;
/// With no window left to draw, Windows' own housekeeping takes up to this much of a core.
const QUIET_CORES: f64 = 0.25;
const PAUSED_TITLE: &str = " (Paused)";

/// When to look whether the machine can rest. Told of each look what there is, it says when one is due.
#[derive(Debug, Default)]
pub struct Rest {
    empty_since: Option<Instant>,
    looked: Option<Instant>,
}

impl Rest {
    pub fn due(&mut self, windows: usize, since_opening: Option<Duration>, now: Instant) -> bool {
        if windows > 0 {
            *self = Self::default();
            return false;
        }
        let since = *self.empty_since.get_or_insert(now);
        if now.duration_since(since) < EMPTY_FOR
            || since_opening.is_some_and(|since| since < EMPTY_FOR)
            || self.looked.is_some_and(|at| now.duration_since(at) < LOOK_AGAIN)
        {
            return false;
        }
        self.looked = Some(now);
        true
    }
}

/// The look itself, and the pause, on a thread of its own: Windows takes seconds to answer.
pub struct Resting {
    pub rest: Rest,
    /// No window is open. The thread asks once more before it acts.
    empty: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Default for Resting {
    fn default() -> Self {
        Self { rest: Rest::default(), empty: Arc::new(AtomicBool::new(false)), worker: None }
    }
}

fn put_to_rest(context: &Context, machine: &Machine, slot: Slot, empty: &AtomicBool) {
    let after = after_last_window(context, machine, slot);
    let found = status(context, machine);
    let Some(qemu) = found.qemu.filter(|_| found.state == State::Running && !found.busy) else { return };
    if after == After::Nothing {
        return;
    }
    let reading = take(context, machine, slot.number(), qemu.pid);
    let limits = Limits { input_quiet_seconds: INPUT_QUIET, vcpu_cores: QUIET_CORES, ..Limits::default() };
    let verdict = judge(&reading, &limits);
    let note = |text: &str| {
        let _ = write_log(context, &format!("app windows: {}: {text}", machine.name));
    };
    if verdict != Verdict::Idle {
        let said = describe(&reading, &limits, &machine.name);
        let why = on_one_line(&said);
        note(&format!("no window is open, and it is not quiet yet. {why}"));
        return;
    }
    let Some(_resting) = hold_for_rest(context, slot) else { return };
    if !empty.load(Ordering::Acquire) || since_opening(context, slot).is_some_and(|since| since < EMPTY_FOR) {
        return;
    }
    let (task, text) = match after {
        After::Nothing => return,
        After::Pause => (PAUSE_TASK, "its last app window has closed, so it is paused"),
        After::Shutdown => ("stop", "its last app window has closed, so it is asked to shut down"),
    };
    match launch(context, task, machine, &[], Some(slot)) {
        Ok(mut child) => {
            note(text);
            // The lock is let go of once it is done, so an opening finds it paused and not half way.
            if after == After::Pause {
                let _ = child.wait();
            }
        }
        Err(failure) => {
            note(&format!("its last app window has closed, but it was not put to rest: {failure}"))
        }
    }
}

impl AppWindowsHub {
    /// Every two seconds, with the machine running.
    pub(super) fn look_at_rest(&mut self) {
        if self.resting.worker.as_ref().is_some_and(|worker| worker.is_finished())
            && let Some(worker) = self.resting.worker.take()
        {
            let _ = worker.join();
        }
        let model = self.link.client.model();
        // Without the helper's word nothing is known of the windows, and its own desktop has them all.
        let known = self.link_up && model.seq().is_some() && model.desktop_now() == Desktop::Normal;
        let windows = if known { model.windows().count() } else { usize::MAX };
        self.resting.empty.store(windows == 0, Ordering::Release);
        let since = since_opening(&self.context, self.run_slot);
        if !self.resting.rest.due(windows, since, Instant::now()) || self.resting.worker.is_some() {
            return;
        }
        let (context, machine, slot) = (self.context.clone(), self.machine.clone(), self.run_slot);
        let empty = self.resting.empty.clone();
        self.resting.worker = Some(std::thread::spawn(move || put_to_rest(&context, &machine, slot, &empty)));
    }

    /// The machine was paused, or goes on: its windows say which.
    pub(super) fn follow_pause(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.waking = None;
        for view in self.views.values() {
            if let ViewRole::Toplevel { toplevel, .. } = &view.role {
                toplevel.set_title(title(&view.cell.title, paused));
            }
        }
    }

    /// A click or a key in a window. Says whether it was one of a paused machine: it lets the machine go
    /// on and does nothing else, as the guest can't take it.
    pub(super) fn wake_paused(&mut self) -> bool {
        if !self.paused {
            return false;
        }
        if self.waking.is_none_or(|at| at.elapsed() > Duration::from_secs(5)) {
            self.waking = Some(Instant::now());
            match launch(
                &self.context,
                CONTINUE_TASK,
                &self.machine,
                &[KEEP_WORD.to_owned()],
                Some(self.run_slot),
            ) {
                Ok(mut child) => {
                    self.log("app windows: a window of the paused machine was used, so it goes on");
                    std::thread::spawn(move || child.wait());
                }
                Err(failure) => self.log(&format!("app windows: the machine could not go on: {failure}")),
            }
        }
        true
    }
}

/// What `guesthouse-vm idle` prints as a table, for the log.
fn on_one_line(lines: &[String]) -> String {
    let words = |line: &String| line.split_whitespace().collect::<Vec<_>>().join(" ");
    lines.iter().map(words).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("; ")
}

/// A window's title on the host.
pub fn title(cell: &str, paused: bool) -> String {
    if paused { format!("{cell}{PAUSED_TITLE}") } else { cell.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_is_due_once_there_has_been_no_window_for_a_while() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut rest = Rest::default();
        assert!(!rest.due(1, None, at(0)));
        assert!(!rest.due(0, None, at(100)), "the last has just closed");
        assert!(!rest.due(0, None, at(159)));
        assert!(rest.due(0, None, at(160)));
        assert!(!rest.due(0, None, at(162)), "one look, and the next a while later");
        assert!(rest.due(0, None, at(220)));
        assert!(!rest.due(2, None, at(282)), "a window came");
        assert!(!rest.due(0, None, at(300)));
        assert!(rest.due(0, None, at(360)));
    }

    #[test]
    fn a_program_that_was_just_opened_has_the_time_to_show_its_window() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut rest = Rest::default();
        assert!(!rest.due(0, Some(Duration::from_secs(900)), at(0)));
        assert!(!rest.due(0, Some(Duration::from_secs(10)), at(70)), "one is being opened");
        assert!(rest.due(0, Some(Duration::from_secs(60)), at(120)));
    }

    #[test]
    fn a_table_is_one_line_in_the_log() {
        let lines = ["Last input       2 minutes ago", "", "Busy: the guest is using 117% of a core."];
        let line = on_one_line(&lines.map(str::to_owned));
        assert_eq!(line, "Last input 2 minutes ago; Busy: the guest is using 117% of a core.");
    }

    #[test]
    fn a_paused_machines_windows_say_so() {
        assert_eq!(title("Untitled - Paint", true), "Untitled - Paint (Paused)");
        assert_eq!(title("Untitled - Paint", false), "Untitled - Paint");
    }
}
