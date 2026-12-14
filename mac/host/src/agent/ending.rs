// SPDX-License-Identifier: GPL-2.0-or-later
//! How a machine's QEMU ended, from what the agent can know of it.
//!
//! - Its own child: the wait status. Exit status 0 is a guest that powered off (or QEMU told to
//!   quit), unless QEMU's last words are that it was ended by a signal: QEMU leaves with 0 after a
//!   SIGTERM from outside too, and says so first ("terminating on signal 15 from pid …").
//! - A QEMU found running after the agent restarted is not its child, so there is no status. What
//!   it left tells: QEMU removes its own pid file (`launch::QEMU_PID_FILE`) on its way out, so a
//!   file left behind means it crashed or was killed; and what it printed after it was found.
//!   When neither tells, the end is said as not known, never as a clean stop.

use super::{LOG_FILE, REASON_LIMIT, first_line};
use crate::launch::QEMU_PID_FILE;
use crate::process;
use crate::state::Ending;
use std::fs;
use std::io;
use std::path::Path;
use std::process::ExitStatus;

/// What QEMU prints when it leaves because of SIGTERM, SIGINT or SIGHUP (`qemu_kill_report`).
const SIGNALLED: &str = "terminating on signal";

/// How our own QEMU child ended, with the run folder it ran in.
pub(super) fn of_child(run_dir: &Path, status: io::Result<ExitStatus>) -> Ending {
    let log = run_dir.join(LOG_FILE);
    let mut ending = match status {
        Ok(status) if status.success() => Ending::new(true, ""),
        Ok(status) => Ending::new(false, process::how_ended("QEMU", &status)),
        Err(error) => Ending::new(false, format!("cannot wait for QEMU: {error}")),
    };
    ending.first_line = first_line(&log);
    ending.last_line = last_line(&fs::read_to_string(&log).unwrap_or_default());
    if ending.clean && ending.last_line.as_deref().is_some_and(|line| line.contains(SIGNALLED)) {
        ending.clean = false;
        ending.how = "QEMU was ended from outside".into();
    }
    ending.log = log.is_file().then_some(log);
    ending
}

/// What the agent saw of a QEMU it found running, to judge its end by.
#[derive(Debug, Clone, Default)]
pub(super) struct Found {
    /// How long QEMU's log was then: what comes after was said since.
    log_len: u64,
    /// QEMU's own pid file was there, so its absence later means QEMU took its own way out.
    own_pid_file: bool,
}

impl Found {
    /// What the run folder `run_dir` holds now.
    pub(super) fn now(run_dir: &Path) -> Found {
        Found {
            log_len: fs::metadata(run_dir.join(LOG_FILE)).map(|meta| meta.len()).unwrap_or(0),
            own_pid_file: run_dir.join(QEMU_PID_FILE).is_file(),
        }
    }

    /// How the QEMU found then ended, by what it left in `run_dir`.
    pub(super) fn ending(&self, run_dir: &Path) -> Ending {
        let log = run_dir.join(LOG_FILE);
        let said = fs::read(&log)
            .map(|bytes| {
                let start = usize::try_from(self.log_len).unwrap_or(0);
                // A log shorter than before was started anew: all of it is new.
                let new = bytes.get(start..).unwrap_or(&bytes);
                String::from_utf8_lossy(new).into_owned()
            })
            .unwrap_or_default();
        let last = last_line(&said);
        let left_pid_file = run_dir.join(QEMU_PID_FILE).is_file();
        let mut ending = match (&last, self.own_pid_file, left_pid_file) {
            (Some(line), _, _) if line.contains(SIGNALLED) => {
                Ending::new(false, "QEMU was ended from outside")
            }
            (_, true, true) => Ending::new(
                false,
                "QEMU ended without being asked and without its own way out, as when it crashes or is killed",
            ),
            // Removing its pid file is evidence of a normal exit. Only an explicit fatal
            // diagnostic overrides it, since harmless warnings may be hours old.
            (Some(line), true, false) if fatal_error(line) => {
                Ending::new(false, "QEMU ended without being asked")
            }
            (_, true, false) => Ending::new(true, ""),
            (_, false, _) => Ending::new(
                false,
                "QEMU ended without being asked; how is not known, as the agent found it running",
            ),
        };
        ending.last_line = last;
        ending.log = log.is_file().then_some(log);
        ending
    }
}

/// A QEMU diagnostic can start with the program and device names, e.g. "qemu: hvf: fatal error".
fn fatal_error(line: &str) -> bool {
    line.split(": ")
        .take_while(|part| !part.eq_ignore_ascii_case("warning"))
        .any(|part| part.eq_ignore_ascii_case("fatal error") || part.eq_ignore_ascii_case("fatal"))
}

/// The last line of `text` that is not blank, cut to a reasonable length.
fn last_line(text: &str) -> Option<String> {
    let line = text.lines().rev().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.chars().take(REASON_LIMIT).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Event, Stage, Status, next};
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "gh-ending-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    fn signal(number: i32) -> io::Result<ExitStatus> {
        Ok(ExitStatus::from_raw(number))
    }

    fn exit(code: i32) -> io::Result<ExitStatus> {
        Ok(ExitStatus::from_raw(code << 8))
    }

    /// The state a running machine is in after `ending`.
    fn after_running(ending: Ending) -> Status {
        next(&Status::Running, &Event::Exited(ending)).unwrap()
    }

    #[test]
    fn a_child_killed_mid_run_is_failed_with_the_signal_and_its_log() {
        let dir = scratch();
        fs::write(dir.0.join(LOG_FILE), "qemu: warning: early\n").unwrap();
        let status = after_running(of_child(&dir.0, signal(libc::SIGKILL)));
        assert_eq!(status.stage(), Some(Stage::Run));
        assert_eq!(
            status.reason(),
            Some("QEMU was ended by signal 9 (SIGKILL). Its log ends: qemu: warning: early")
        );
        assert_eq!(status.log(), Some(dir.0.join(LOG_FILE).as_path()));
        let crashed = after_running(of_child(&dir.0, signal(libc::SIGSEGV)));
        assert!(crashed.reason().unwrap().starts_with("QEMU crashed (signal 11, SIGSEGV)"), "{crashed:?}");
        let status = after_running(of_child(&dir.0, exit(1)));
        assert!(status.reason().unwrap().starts_with("QEMU exited with status 1"), "{status:?}");
    }

    #[test]
    fn a_child_that_left_with_status_0_is_stopped_unless_it_said_a_signal_ended_it() {
        let dir = scratch();
        assert_eq!(after_running(of_child(&dir.0, exit(0))), Status::Stopped);
        fs::write(dir.0.join(LOG_FILE), "qemu-system-aarch64: terminating on signal 15 from pid 77 (kill)\n")
            .unwrap();
        let status = after_running(of_child(&dir.0, exit(0)));
        assert_eq!(status.stage(), Some(Stage::Run));
        assert_eq!(
            status.reason(),
            Some(
                "QEMU was ended from outside. Its log ends: qemu-system-aarch64: terminating on signal 15 from pid 77 (kill)"
            )
        );
    }

    #[test]
    fn a_child_that_fails_its_start_says_its_first_line() {
        let dir = scratch();
        fs::write(dir.0.join(LOG_FILE), "qemu: cannot open disk\nmore\n").unwrap();
        let status = next(&Status::Starting, &Event::Exited(of_child(&dir.0, exit(1)))).unwrap();
        assert_eq!(status.stage(), Some(Stage::Start));
        assert_eq!(status.reason(), Some("qemu: cannot open disk"));
    }

    #[test]
    fn a_found_qemu_that_left_its_pid_file_behind_crashed_or_was_killed() {
        let dir = scratch();
        fs::write(dir.0.join(LOG_FILE), "qemu: warning: from before\n").unwrap();
        fs::write(dir.0.join(QEMU_PID_FILE), "123\n").unwrap();
        let found = Found::now(&dir.0);
        let status = after_running(found.ending(&dir.0));
        assert_eq!(status.stage(), Some(Stage::Run));
        // Its words from before it was found are not its last words.
        assert_eq!(
            status.reason(),
            Some(
                "QEMU ended without being asked and without its own way out, as when it crashes or is killed"
            )
        );
    }

    #[test]
    fn a_found_qemu_that_removed_its_pid_file_is_stopped_even_after_a_warning() {
        let dir = scratch();
        fs::write(dir.0.join(LOG_FILE), "qemu: warning: from before\n").unwrap();
        fs::write(dir.0.join(QEMU_PID_FILE), "123\n").unwrap();
        let found = Found::now(&dir.0);
        fs::remove_file(dir.0.join(QEMU_PID_FILE)).unwrap();
        assert_eq!(after_running(found.ending(&dir.0)), Status::Stopped);
        fs::write(dir.0.join(LOG_FILE), "qemu: warning: from before\nqemu: warning: audio unavailable\n")
            .unwrap();
        assert_eq!(after_running(found.ending(&dir.0)), Status::Stopped);
        // A fatal error or termination by signal is still a failure.
        fs::write(dir.0.join(LOG_FILE), "qemu: warning: from before\nqemu: hvf: fatal error\n").unwrap();
        let status = after_running(found.ending(&dir.0));
        assert_eq!(
            status.reason(),
            Some("QEMU ended without being asked. Its log ends: qemu: hvf: fatal error")
        );
        fs::write(dir.0.join(LOG_FILE), "qemu: warning: from before\nqemu: terminating on signal 15\n")
            .unwrap();
        let status = after_running(found.ending(&dir.0));
        assert!(status.reason().unwrap().starts_with("QEMU was ended from outside"), "{status:?}");
    }

    #[test]
    fn a_found_qemu_without_its_own_pid_file_ends_as_not_known_never_as_stopped() {
        let dir = scratch();
        let found = Found::now(&dir.0);
        let status = after_running(found.ending(&dir.0));
        assert_eq!(status.stage(), Some(Stage::Run));
        assert_eq!(
            status.reason(),
            Some("QEMU ended without being asked; how is not known, as the agent found it running")
        );
    }
}
