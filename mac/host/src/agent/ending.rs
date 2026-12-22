// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How a machine's QEMU ended, from what the agent can know of it.
//!
//! - Its own child: the wait status. Exit status 0 is a guest that powered off (or QEMU told to
//!   quit), unless QEMU's last words are that it was ended by a signal: QEMU leaves with 0 after a
//!   SIGTERM from outside too, and says so first ("terminating on signal 15 from pid …").
//!   `NATIVE_RESTART_STATUS` is a guest that restarts.
//! - A QEMU found running after the agent restarted is not its child, so there is no status. What
//!   it left tells: QEMU removes its own pid file (`launch::QEMU_PID_FILE`) on its way out, so a
//!   file left behind means it crashed or was killed; and what it printed after it was found.
//!   When neither tells, the end is said as not known, never as a clean stop.

use super::diagnostics;
use crate::process;
use crate::state::Ending;
use crate::vmm::{FoundProcess, NATIVE_RESTART_LINE, NATIVE_RESTART_STATUS, VmmKind};
use std::fs;
use std::io;
use std::path::Path;
use std::process::ExitStatus;

/// What a VMM prints when it leaves because of SIGTERM, SIGINT or SIGHUP (`qemu_kill_report`).
const SIGNALLED: &str = "terminating on signal";

/// How our own VMM child ended, with the run folder it ran in.
pub(super) fn of_child(run_dir: &Path, status: io::Result<ExitStatus>) -> Ending {
    crate::vmm::backend_for_run_dir(run_dir).diagnose_child_exit(run_dir, status)
}

/// Backend-generalized child exit diagnosis using `kind`'s display name and log filename.
pub(crate) fn diagnose_child_exit(kind: VmmKind, run_dir: &Path, status: io::Result<ExitStatus>) -> Ending {
    let name = kind.display_name();
    let log = run_dir.join(kind.log_file_name());
    let mut ending = match status {
        Ok(status) if status.success() => Ending::new(true, ""),
        Ok(status) if status.code() == Some(NATIVE_RESTART_STATUS) => restarts(),
        Ok(status) => Ending::new(false, process::how_ended(name, &status)),
        Err(error) => Ending::new(false, format!("cannot wait for {name}: {error}")),
    };
    ending.first_line = diagnostics::first(&log);
    ending.last_line = diagnostics::last(&log, 0, None, "");
    if ending.clean && ending.last_line.as_deref().is_some_and(|line| line.contains(SIGNALLED)) {
        ending.clean = false;
        ending.how = format!("{name} was ended from outside");
    }
    ending.log = log.is_file().then_some(log);
    ending
}

/// The end of a VMM whose guest restarts.
fn restarts() -> Ending {
    Ending { restarts: true, ..Ending::new(true, "") }
}

/// Captures run-folder state for an adopted VMM process of `kind`.
pub(crate) fn snapshot_found(kind: VmmKind, run_dir: &Path) -> FoundProcess {
    let log_len = fs::metadata(run_dir.join(kind.log_file_name())).map(|meta| meta.len()).unwrap_or(0);
    let own_pid_file = run_dir.join(kind.pid_file_name()).is_file();
    FoundProcess::new(kind, log_len, own_pid_file)
}

/// Backend-generalized exit diagnosis for an adopted VMM process.
pub(crate) fn diagnose_found_exit(found: &FoundProcess, run_dir: &Path) -> Ending {
    let kind = found.kind();
    let name = kind.display_name();
    let log = run_dir.join(kind.log_file_name());
    let last = diagnostics::last(&log, found.log_len, None, "");
    let left_pid_file = run_dir.join(kind.pid_file_name()).is_file();
    let mut ending = match (&last, found.own_pid_file, left_pid_file) {
        (Some(line), _, _) if line.contains(SIGNALLED) => {
            Ending::new(false, format!("{name} was ended from outside"))
        }
        (_, true, true) => Ending::new(
            false,
            format!(
                "{name} ended without being asked and without its own way out, as when it crashes or is killed"
            ),
        ),
        (Some(line), true, false) if line == NATIVE_RESTART_LINE => restarts(),
        // Removing its pid file is evidence of a normal exit. Only an explicit fatal
        // diagnostic overrides it, since harmless warnings may be hours old.
        (Some(line), true, false) if fatal_error(line) => {
            Ending::new(false, format!("{name} ended without being asked"))
        }
        (_, true, false) => Ending::new(true, ""),
        (_, false, _) => Ending::new(
            false,
            format!("{name} ended without being asked; how is not known, as the agent found it running"),
        ),
    };
    ending.last_line = last;
    ending.log = log.is_file().then_some(log);
    ending
}

/// What the agent saw of a VMM it found running, to judge its end by.
#[derive(Debug, Clone, Default)]
pub(crate) struct Found(FoundProcess);

impl Found {
    /// What the run folder `run_dir` holds now.
    pub(crate) fn now(run_dir: &Path) -> Found {
        Found(crate::vmm::backend_for_run_dir(run_dir).snapshot_found(run_dir))
    }

    /// How the VMM found then ended, by what it left in `run_dir`.
    pub(crate) fn ending(&self, run_dir: &Path) -> Ending {
        crate::vmm::backend_for_kind(self.0.kind()).diagnose_found_exit(&self.0, run_dir)
    }
}

/// A QEMU diagnostic can start with the program and device names, e.g. "qemu: hvf: fatal error".
fn fatal_error(line: &str) -> bool {
    line.split(": ")
        .take_while(|part| !part.eq_ignore_ascii_case("warning"))
        .any(|part| part.eq_ignore_ascii_case("fatal error") || part.eq_ignore_ascii_case("fatal"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::LOG_FILE;
    use crate::state::{Event, Stage, Status, next};
    use crate::vmm::NATIVE_PID_FILE;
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
        fs::write(dir.0.join(LOG_FILE), "guesthouse-vmm: warning: early\n").unwrap();
        let status = after_running(of_child(&dir.0, signal(libc::SIGKILL)));
        assert_eq!(status.stage(), Some(Stage::Run));
        assert_eq!(
            status.reason(),
            Some(
                "guesthouse-vmm was ended by signal 9 (SIGKILL). Its log ends: guesthouse-vmm: warning: early"
            )
        );
        assert_eq!(status.log(), Some(dir.0.join(LOG_FILE).as_path()));
        let crashed = after_running(of_child(&dir.0, signal(libc::SIGSEGV)));
        assert!(
            crashed.reason().unwrap().starts_with("guesthouse-vmm crashed (signal 11, SIGSEGV)"),
            "{crashed:?}"
        );
        let status = after_running(of_child(&dir.0, exit(1)));
        assert!(status.reason().unwrap().starts_with("guesthouse-vmm exited with status 1"), "{status:?}");
    }

    #[test]
    fn a_child_that_left_with_status_0_is_stopped_unless_it_said_a_signal_ended_it() {
        let dir = scratch();
        assert_eq!(after_running(of_child(&dir.0, exit(0))), Status::Stopped);
        fs::write(dir.0.join(LOG_FILE), "guesthouse-vmm: terminating on signal 15 from pid 77 (kill)\n")
            .unwrap();
        let status = after_running(of_child(&dir.0, exit(0)));
        assert_eq!(status.stage(), Some(Stage::Run));
        assert_eq!(
            status.reason(),
            Some(
                "guesthouse-vmm was ended from outside. Its log ends: guesthouse-vmm: terminating on signal 15 from pid 77 (kill)"
            )
        );
    }

    #[test]
    fn a_vmm_whose_guest_restarts_is_told_from_one_that_powered_off() {
        let dir = scratch();
        assert!(of_child(&dir.0, exit(NATIVE_RESTART_STATUS)).restarts);
        assert!(!of_child(&dir.0, exit(0)).restarts);
        assert!(!of_child(&dir.0, exit(1)).restarts);

        // One found running gives no status, so its last words tell.
        let (log, own_pid) = (dir.0.join(LOG_FILE), dir.0.join(NATIVE_PID_FILE));
        fs::write(&log, "guesthouse-vmm: sandbox=applied\n").unwrap();
        fs::write(&own_pid, "123\n").unwrap();
        let found = Found::now(&dir.0);
        fs::write(&log, format!("guesthouse-vmm: sandbox=applied\n{NATIVE_RESTART_LINE}\n")).unwrap();
        // With its pid file still there it did not get to leave its own way.
        assert!(!found.ending(&dir.0).restarts);
        fs::remove_file(&own_pid).unwrap();
        assert_eq!(after_running(found.ending(&dir.0)), Status::Starting);
    }

    #[test]
    fn a_bad_byte_in_the_middle_does_not_hide_a_signal_or_the_start_message() {
        let dir = scratch();
        let log = dir.0.join(LOG_FILE);
        fs::write(&log, b"guesthouse-vmm: starting\n\xff\nguesthouse-vmm: terminating on signal 15\n")
            .unwrap();
        let ending = of_child(&dir.0, exit(0));
        assert_eq!(ending.first_line.as_deref(), Some("guesthouse-vmm: starting"));
        assert!(!ending.clean);
        assert_eq!(ending.last_line.as_deref(), Some("guesthouse-vmm: terminating on signal 15"));
    }

    #[test]
    fn a_child_that_fails_its_start_says_its_first_line() {
        let dir = scratch();
        fs::write(dir.0.join(LOG_FILE), "guesthouse-vmm: cannot open disk\nmore\n").unwrap();
        let status = next(&Status::Starting, &Event::Exited(of_child(&dir.0, exit(1)))).unwrap();
        assert_eq!(status.stage(), Some(Stage::Start));
        assert_eq!(status.reason(), Some("guesthouse-vmm: cannot open disk"));
    }

    #[test]
    fn a_found_vmm_that_left_its_pid_file_behind_crashed_or_was_killed() {
        let dir = scratch();
        fs::write(dir.0.join(LOG_FILE), "guesthouse-vmm: warning: from before\n").unwrap();
        fs::write(dir.0.join(NATIVE_PID_FILE), "123\n").unwrap();
        let found = Found::now(&dir.0);
        let status = after_running(found.ending(&dir.0));
        assert_eq!(status.stage(), Some(Stage::Run));
        // Its words from before it was found are not its last words.
        assert_eq!(
            status.reason(),
            Some(
                "guesthouse-vmm ended without being asked and without its own way out, as when it crashes or is killed"
            )
        );
    }

    #[test]
    fn a_found_vmm_that_removed_its_pid_file_is_stopped_even_after_a_warning() {
        let dir = scratch();
        fs::write(dir.0.join(LOG_FILE), "guesthouse-vmm: warning: from before\n").unwrap();
        fs::write(dir.0.join(NATIVE_PID_FILE), "123\n").unwrap();
        let found = Found::now(&dir.0);
        fs::remove_file(dir.0.join(NATIVE_PID_FILE)).unwrap();
        assert_eq!(after_running(found.ending(&dir.0)), Status::Stopped);
        fs::write(
            dir.0.join(LOG_FILE),
            "guesthouse-vmm: warning: from before\nguesthouse-vmm: warning: audio unavailable\n",
        )
        .unwrap();
        assert_eq!(after_running(found.ending(&dir.0)), Status::Stopped);
        // A fatal error or termination by signal is still a failure.
        fs::write(
            dir.0.join(LOG_FILE),
            "guesthouse-vmm: warning: from before\nguesthouse-vmm: hvf: fatal error\n",
        )
        .unwrap();
        let status = after_running(found.ending(&dir.0));
        assert_eq!(
            status.reason(),
            Some("guesthouse-vmm ended without being asked. Its log ends: guesthouse-vmm: hvf: fatal error")
        );
        fs::write(
            dir.0.join(LOG_FILE),
            "guesthouse-vmm: warning: from before\nguesthouse-vmm: terminating on signal 15\n",
        )
        .unwrap();
        let status = after_running(found.ending(&dir.0));
        assert!(status.reason().unwrap().starts_with("guesthouse-vmm was ended from outside"), "{status:?}");
    }

    #[test]
    fn a_found_vmm_without_its_own_pid_file_ends_as_not_known_never_as_stopped() {
        let dir = scratch();
        let found = Found::now(&dir.0);
        let status = after_running(found.ending(&dir.0));
        assert_eq!(status.stage(), Some(Stage::Run));
        assert_eq!(
            status.reason(),
            Some("guesthouse-vmm ended without being asked; how is not known, as the agent found it running")
        );
    }

    #[test]
    fn native_vmm_backend_diagnoses_child_and_found_exits_with_its_own_files_and_name() {
        let dir = scratch();
        fs::write(dir.0.join(crate::vmm::NATIVE_LOG_FILE), "guesthouse-vmm: warning: early\n").unwrap();
        fs::write(dir.0.join(crate::vmm::NATIVE_PID_FILE), "456\n").unwrap();
        let status = after_running(of_child(&dir.0, signal(libc::SIGKILL)));
        assert_eq!(status.stage(), Some(Stage::Run));
        assert_eq!(
            status.reason(),
            Some(
                "guesthouse-vmm was ended by signal 9 (SIGKILL). Its log ends: guesthouse-vmm: warning: early"
            )
        );
        assert_eq!(status.log(), Some(dir.0.join(crate::vmm::NATIVE_LOG_FILE).as_path()));

        let found = Found::now(&dir.0);
        let crashed = after_running(found.ending(&dir.0));
        assert_eq!(
            crashed.reason(),
            Some(
                "guesthouse-vmm ended without being asked and without its own way out, as when it crashes or is killed"
            )
        );
        fs::remove_file(dir.0.join(crate::vmm::NATIVE_PID_FILE)).unwrap();
        assert_eq!(after_running(found.ending(&dir.0)), Status::Stopped);
    }
}
