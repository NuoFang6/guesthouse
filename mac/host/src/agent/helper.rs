// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A helper program of a machine, written once. The decoder (`vdec`) and `swtpm` (`tpm`) are
//! records of this kind; each says what differs and the rest is done here:
//!
//! - **Start.** The program is asked of the lookup at every start, a start in another's place
//!   too, so a signed agent runs its bundle's copy whatever was run before (`tools::Programs`).
//!   Its output goes to its log in the run folder, its pid and start time to its pid file
//!   (`process`). It may get the run folder as its working folder, a process group of its own,
//!   and a socket it has to open in a time limit; if it ends first, the start fails with its
//!   last words.
//! - **Its end.** What it means when it ends by itself while its machine runs: nothing but being
//!   collected, or another in its place, at most a number of times in a window; past that it is
//!   left ended with one line, and the machine runs on.
//! - **Stop.** By what the slot holds and what its pid file names, with the grace it has.
//! - **Adoption.** A new agent finds it by its pid file and watches it as the last agent
//!   watched its child.
//! - **A leftover.** One whose QEMU is gone, found when the agent starts, is ended.

use super::{Agent, Slot, lock};
use crate::process::{self, Pid};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// How often a starting helper's socket is looked for.
const POLL: Duration = Duration::from_millis(50);
/// How the agent's own lines begin, in its log and in a helper's: they are not the helper's words.
const AGENT_SAYS: &str = "guesthouse-agent: ";

/// Where a helper's program is. Asked at every start.
pub(super) type Lookup = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// What a machine's slot holds of one of its helpers.
#[derive(Debug, Default)]
pub(super) struct Tracked {
    /// The one running now.
    pub(super) pid: Option<Pid>,
    /// When another was started in the place of one that ended, for the limit.
    pub(super) restarts: Vec<Instant>,
    /// Counts fresh starts and stops: a watcher or a start in another's place from before one
    /// does nothing.
    pub(super) epoch: u64,
}

/// How a helper is ended: given `leave` to go by itself, then sent SIGTERM, and if
/// `kill_after` is set, SIGKILL when it is still there after that long.
#[derive(Debug, Clone, Copy)]
pub(super) struct Grace {
    pub(super) leave: Duration,
    pub(super) kill_after: Option<Duration>,
}

impl Grace {
    /// SIGTERM, and no more.
    pub(super) const TERM: Grace = Grace { leave: Duration::ZERO, kill_after: None };
}

/// What it means when a helper ends by itself.
#[derive(Debug, Clone, Copy)]
pub(super) enum Ends {
    /// It is collected and nothing more happens.
    Collected,
    /// While its machine runs, another is started in its place, at most `most` in `window`.
    /// Past that it is left ended with one line, and the machine runs on.
    Replaced { most: usize, window: Duration },
}

/// One helper program of one machine.
#[derive(Clone)]
pub(super) struct Helper {
    /// What the agent's lines call it.
    pub(super) name: &'static str,
    /// The machine it belongs to.
    pub(super) machine: String,
    pub(super) run_dir: PathBuf,
    pub(super) program: Lookup,
    pub(super) args: Vec<OsString>,
    /// Its output, in the run folder: made anew at a start, added to at a start in another's place.
    pub(super) log: &'static str,
    /// Its pid and start time, in the run folder.
    pub(super) pid_file: &'static str,
    /// The socket it has to open before its start counts, and how long it has.
    pub(super) socket: Option<(PathBuf, Duration)>,
    /// Files that go with it when it is stopped, beside its pid file.
    pub(super) leaves: Vec<PathBuf>,
    /// The run folder is its working folder; else it has the agent's.
    pub(super) in_run_dir: bool,
    /// A process group of its own, so a signal meant for the agent does not reach it.
    pub(super) own_group: bool,
    pub(super) grace: Grace,
    pub(super) ends: Ends,
    /// Where the machine's slot keeps it, if it does.
    pub(super) slot: Option<fn(&mut Slot) -> &mut Tracked>,
}

/// Why a start failed.
#[derive(Debug)]
pub(super) enum Failed {
    /// The lookup found no program.
    NotFound,
    /// Its log could not be made.
    Log(PathBuf, io::Error),
    /// The program could not be run.
    Spawn(PathBuf, io::Error),
    /// It ended before its socket was there, with its last words if it left any.
    Ended(ExitStatus, Option<String>),
    /// Its socket was not there in time, so it was killed.
    NoSocket,
}

impl Helper {
    fn path(&self, file: &str) -> PathBuf {
        self.run_dir.join(file)
    }

    fn command(&self, program: &Path, out: File, err: File) -> Command {
        let mut command = crate::environment::Child::Helper.command(program);
        command.args(&self.args).stdin(Stdio::null()).stdout(out).stderr(err);
        if self.in_run_dir {
            command.current_dir(&self.run_dir);
        }
        if self.own_group {
            command.process_group(0);
        }
        command
    }

    /// A line in the agent's log, and in the helper's beside what it said itself.
    fn say(&self, line: &str) {
        eprintln!("{AGENT_SAYS}{}: {line}", self.machine);
        if let Ok(mut log) = crate::agent_log::output(&self.path(self.log), true) {
            let _ = writeln!(log, "{AGENT_SAYS}{line}");
        }
    }
}

impl Agent {
    /// Starts `helper` in place of any it had: ends what the slot and the pid file name, removes
    /// what an earlier one left, and waits for its socket if it has one. From then on its end
    /// is watched for.
    pub(super) fn start_helper(&self, helper: &Helper) -> Result<Pid, Failed> {
        self.end_named(helper);
        let (log_path, pid_path) = (helper.path(helper.log), helper.path(helper.pid_file));
        let waited = helper.socket.as_ref().map(|(socket, _)| socket);
        for stale in [Some(&pid_path), Some(&log_path), waited].into_iter().flatten() {
            let _ = fs::remove_file(stale);
        }
        let program = (helper.program)().ok_or(Failed::NotFound)?;
        let log = crate::agent_log::output(&log_path, false)
            .map_err(|error| Failed::Log(log_path.clone(), error))?;
        let out = log.try_clone().map_err(|error| Failed::Log(log_path.clone(), error))?;
        let mut child =
            helper.command(&program, out, log).spawn().map_err(|error| Failed::Spawn(program, error))?;
        let pid = identified(&child);
        let _ = process::write_file(&pid_path, &pid);
        let (run, epoch) = self.track(helper, &pid);
        if let Some((socket, limit)) = &helper.socket
            && let Err(failed) = wait_for_socket(&mut child, socket, *limit, &log_path)
        {
            let _ = fs::remove_file(&pid_path);
            self.untrack(helper, &pid);
            return Err(failed);
        }
        self.watch_helper(helper.clone(), run, epoch, pid.clone(), Some(child));
        Ok(pid)
    }

    /// Stops `helper` with its grace, and removes its pid file and what goes with it.
    pub(super) fn stop_helper(&self, helper: &Helper) {
        self.end_named(helper);
        let _ = fs::remove_file(helper.path(helper.pid_file));
        for file in &helper.leaves {
            let _ = fs::remove_file(file);
        }
    }

    /// Finds `helper` of a machine found running again by its pid file, and watches it if its
    /// end means anything. `None` if it is not there.
    pub(super) fn adopt_helper(&self, helper: &Helper) -> Option<Pid> {
        let pid_path = helper.path(helper.pid_file);
        let pid = process::read_file(&pid_path)?;
        if !process::is_running(&pid) {
            let _ = fs::remove_file(&pid_path);
            return None;
        }
        eprintln!("{AGENT_SAYS}{}: found {} again, pid {}", helper.machine, helper.name, pid.pid);
        let (run, epoch) = self.track(helper, &pid);
        if matches!(helper.ends, Ends::Replaced { .. }) {
            self.watch_helper(helper.clone(), run, epoch, pid.clone(), None);
        }
        Some(pid)
    }

    /// Ends `helper` of a machine whose QEMU is gone, found when the agent starts.
    pub(super) fn end_leftover_helper(&self, helper: &Helper) {
        let pid_path = helper.path(helper.pid_file);
        if let Some(pid) = process::read_file(&pid_path)
            && process::is_running(&pid)
        {
            eprintln!("{AGENT_SAYS}{}: ending a {} left without its QEMU", helper.machine, helper.name);
            end(&pid, helper.grace);
        }
        let _ = fs::remove_file(pid_path);
    }

    /// Ends the one the slot holds and the one the pid file names, each once. The slot's record
    /// begins a new epoch, so the watcher of the one ended does nothing.
    fn end_named(&self, helper: &Helper) {
        let held = self.take_held(helper);
        let named = process::read_file(&helper.path(helper.pid_file));
        let mut ended: Option<Pid> = None;
        for pid in held.into_iter().chain(named) {
            if ended.as_ref() != Some(&pid) {
                end(&pid, helper.grace);
            }
            ended = Some(pid);
        }
    }

    /// Ends the one the slot holds and nothing else: the run folder is another run's by now.
    pub(super) fn end_held(&self, helper: &Helper) {
        if let Some(pid) = self.take_held(helper) {
            end(&pid, helper.grace);
        }
    }

    fn take_held(&self, helper: &Helper) -> Option<Pid> {
        let mut slots = lock(&self.shared.slots);
        let tracked = (helper.slot?)(slots.get_mut(&helper.machine)?);
        tracked.epoch += 1;
        tracked.pid.take()
    }

    /// Puts `pid` in the slot's record of `helper` as a fresh start: a new epoch, no restarts
    /// counted. Returns the slot's run and the epoch.
    fn track(&self, helper: &Helper, pid: &Pid) -> (u64, u64) {
        let mut slots = lock(&self.shared.slots);
        let Some(slot) = slots.get_mut(&helper.machine) else { return (0, 0) };
        let run = slot.run;
        let Some(of) = helper.slot else { return (run, 0) };
        let tracked = of(slot);
        tracked.epoch += 1;
        tracked.restarts.clear();
        tracked.pid = Some(pid.clone());
        (run, tracked.epoch)
    }

    fn untrack(&self, helper: &Helper, pid: &Pid) {
        let mut slots = lock(&self.shared.slots);
        if let (Some(of), Some(slot)) = (helper.slot, slots.get_mut(&helper.machine)) {
            let tracked = of(slot);
            if tracked.pid.as_ref() == Some(pid) {
                tracked.pid = None;
            }
        }
    }

    /// Waits for the end of `pid`, its child or, found running, by looking, and says what it
    /// means.
    fn watch_helper(&self, helper: Helper, run: u64, epoch: u64, pid: Pid, child: Option<Child>) {
        let agent = self.clone();
        thread::spawn(move || {
            match child {
                Some(mut child) => {
                    let _ = child.wait();
                }
                None => process::wait_for_exit(&pid),
            }
            agent.helper_ended(&helper, run, epoch, &pid);
        });
    }

    /// `pid` of `helper` ended. If it was stopped, or its machine is going, that is all; else
    /// another takes its place if its record says so and the limit allows.
    fn helper_ended(&self, helper: &Helper, run: u64, epoch: u64, pid: &Pid) {
        let (Ends::Replaced { most, window }, Some(of)) = (helper.ends, helper.slot) else {
            return;
        };
        let replace = {
            let mut slots = lock(&self.shared.slots);
            let Some(slot) = slots.get_mut(&helper.machine).filter(|slot| slot.run == run) else {
                return;
            };
            let machine_runs = slot.pid.as_ref().is_some_and(process::is_running);
            let tracked = of(slot);
            if tracked.epoch != epoch || tracked.pid.as_ref() != Some(pid) {
                return;
            }
            tracked.pid = None;
            if !machine_runs {
                // Its QEMU is gone or going: the stop that follows clears up.
                return;
            }
            may_replace(&mut tracked.restarts, Instant::now(), most, window)
        };
        let words = last_words(&helper.path(helper.log)).unwrap_or_else(|| "it ended".into());
        let name = helper.name;
        if !replace {
            let _ = fs::remove_file(helper.path(helper.pid_file));
            let secs = window.as_secs();
            helper.say(&format!(
                "{name} ended {} times in {secs} s ({words}): not started again; the machine runs on without it",
                most + 1
            ));
            return;
        }
        match self.replace_helper(helper, run, epoch) {
            Ok(new) => helper.say(&format!(
                "{name} ended while the machine runs ({words}): another takes its place, pid {}",
                new.pid
            )),
            Err(why) => {
                let _ = fs::remove_file(helper.path(helper.pid_file));
                helper.say(&format!(
                    "{name} ended while the machine runs ({words}) and cannot be started again: {why}"
                ));
            }
        }
    }

    /// Starts another `helper` in the place of one that ended, its program asked of the lookup
    /// again and its output added to the log. If the helper was stopped meanwhile, the new one
    /// is ended at once.
    fn replace_helper(&self, helper: &Helper, run: u64, epoch: u64) -> Result<Pid, String> {
        let program = (helper.program)().ok_or("it is not found")?;
        let log_path = helper.path(helper.log);
        let log = crate::agent_log::output(&log_path, true)
            .map_err(|error| format!("cannot write {}: {error}", log_path.display()))?;
        let out = log.try_clone().map_err(|error| error.to_string())?;
        let mut child = helper
            .command(&program, out, log)
            .spawn()
            .map_err(|error| format!("cannot run {}: {error}", program.display()))?;
        let pid = identified(&child);
        let pid_path = helper.path(helper.pid_file);
        let _ = process::write_file(&pid_path, &pid);
        let kept = {
            let mut slots = lock(&self.shared.slots);
            let slot = slots.get_mut(&helper.machine).filter(|slot| slot.run == run);
            match helper.slot.zip(slot).map(|(of, slot)| of(slot)) {
                Some(tracked) if tracked.epoch == epoch => {
                    tracked.pid = Some(pid.clone());
                    true
                }
                _ => false,
            }
        };
        if !kept {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&pid_path);
            return Err("it was stopped meanwhile".into());
        }
        self.watch_helper(helper.clone(), run, epoch, pid.clone(), Some(child));
        Ok(pid)
    }
}

/// The child as a pid with its start time; one gone before it could be looked at gets none,
/// and its watcher is about to say so.
fn identified(child: &Child) -> Pid {
    let pid = child.id() as i32;
    process::identify(pid).unwrap_or(Pid { pid, started: "0.000000".into() })
}

fn wait_for_socket(child: &mut Child, socket: &Path, limit: Duration, log: &Path) -> Result<(), Failed> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if is_socket(socket) {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(Failed::Ended(status, last_words(log)));
        }
        thread::sleep(POLL);
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(Failed::NoSocket)
}

fn is_socket(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

/// Ends `pid` with `grace`; nothing is sent once it is gone or its pid names another process.
fn end(pid: &Pid, grace: Grace) {
    wait_gone(pid, grace.leave);
    if !process::terminate(pid) {
        return;
    }
    if let Some(limit) = grace.kill_after {
        wait_gone(pid, limit);
        if process::is_running(pid) {
            // SAFETY: kill has no memory effects; the pid was checked just above.
            unsafe { libc::kill(pid.pid, libc::SIGKILL) };
        }
    }
}

fn wait_gone(pid: &Pid, limit: Duration) {
    let deadline = Instant::now() + limit;
    while process::is_running(pid) && Instant::now() < deadline {
        thread::sleep(POLL);
    }
}

/// The last line in a helper's log that is not blank and not the agent's.
fn last_words(path: &Path) -> Option<String> {
    super::diagnostics::last(path, 0, Some(AGENT_SAYS), "")
}

/// Whether another may take the place of one that ended `now`, at most `most` in `window`; if
/// so it is counted.
pub(super) fn may_replace(restarts: &mut Vec<Instant>, now: Instant, most: usize, window: Duration) -> bool {
    restarts.retain(|at| now.duration_since(*at) < window);
    if restarts.len() >= most {
        return false;
    }
    restarts.push(now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_in_a_window_and_then_none_until_the_first_is_out_of_it() {
        let window = Duration::from_secs(60);
        let start = Instant::now();
        let mut restarts = Vec::new();
        for second in [0, 1, 2] {
            assert!(may_replace(&mut restarts, start + Duration::from_secs(second), 3, window));
        }
        assert!(!may_replace(&mut restarts, start + Duration::from_secs(59), 3, window));
        assert_eq!(restarts.len(), 3);
        assert!(may_replace(&mut restarts, start + Duration::from_secs(60), 3, window));
        assert_eq!(restarts.len(), 3);
    }

    #[test]
    fn a_long_helper_diagnostic_is_shortened_on_a_character_boundary() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), "ä".repeat(300)).unwrap();
        assert_eq!(last_words(file.path()).unwrap().chars().count(), 200);
    }

    #[test]
    fn the_last_words_are_the_helpers_not_the_agents() {
        let file = std::env::temp_dir().join(format!("gh-helper-words-{}", std::process::id()));
        fs::write(&file, "guesthouse-vdec: decode failed\n\n  \nguesthouse-agent: another takes its place\n")
            .unwrap();
        assert_eq!(last_words(&file).as_deref(), Some("guesthouse-vdec: decode failed"));
        fs::write(&file, "guesthouse-agent: only the agent\n").unwrap();
        assert_eq!(last_words(&file), None);
        let _ = fs::remove_file(&file);
        assert_eq!(last_words(&file), None);
    }

    #[test]
    fn a_term_grace_sends_sigterm_and_nothing_more() {
        // A child that ignores SIGTERM is still there after a TERM grace, and gone after a
        // grace that kills.
        let mut child = Command::new("sh").args(["-c", "trap '' TERM; sleep 30"]).spawn().unwrap();
        thread::sleep(Duration::from_millis(200));
        let pid = identified(&child);
        end(&pid, Grace::TERM);
        thread::sleep(Duration::from_millis(200));
        assert!(process::is_running(&pid));
        end(&pid, Grace { leave: Duration::ZERO, kill_after: Some(Duration::from_millis(300)) });
        child.wait().unwrap();
        assert!(!process::is_running(&pid));
    }
}
