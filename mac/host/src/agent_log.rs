// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The agent's own log, `Run/agent.log` in the support folder. launchd gives a signed agent no
//! output of its own, so what it says about the machines (each start, stop and failure, with its
//! reason) went nowhere; the agent now writes it here, and the problem report and the log window
//! read it from here.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Past this the log starts again, the last one kept beside it as `agent.old.log`.
const MOST_BYTES: u64 = 1024 * 1024;

/// The agent's log in `support`.
pub fn path(support: &Path) -> PathBuf {
    support.join("Run").join("agent.log")
}

/// Start a fresh log, or keep the earlier output when replacing a helper.
pub(crate) fn output(path: &Path, append: bool) -> std::io::Result<fs::File> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(std::io::Error::other("expected a regular log file with one name"));
    }
    // Older runs used the default mode. Check the opened file before truncating it.
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    if !append {
        file.set_len(0)?;
    }
    Ok(file)
}

/// Opens the log for appending, moving a full one aside first, and writes a line that says when the
/// agent started and which build it is.
pub fn open(support: &Path, build: &str) -> std::io::Result<fs::File> {
    let log = path(support);
    if let Some(folder) = log.parent() {
        // The agent's log is the first thing in `Run` when launchd starts the agent.
        crate::store::make_private_folder(folder)?;
    }
    if fs::metadata(&log).is_ok_and(|meta| meta.len() > MOST_BYTES) {
        let _ = fs::rename(&log, log.with_file_name("agent.old.log"));
    }
    let mut file = output(&log, true)?;
    let now = guesthouse_report_core::clock::now();
    writeln!(file, "guesthouse-agent: started {}, build {build}", guesthouse_report_core::clock::utc(now))?;
    Ok(file)
}

/// Sends the process's standard output and error to the log. False when it could not be opened,
/// and then they stay as they were.
pub fn take_output(support: &Path, build: &str) -> bool {
    let Ok(file) = open(support, build) else {
        return false;
    };
    let fd = file.as_raw_fd();
    // SAFETY: dup2 on descriptors this process owns; `file` stays open until both are copied.
    unsafe { libc::dup2(fd, libc::STDOUT_FILENO) >= 0 && libc::dup2(fd, libc::STDERR_FILENO) >= 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("gh-agent-log-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn the_agent_s_log_makes_its_folder_private_when_it_is_the_first_thing_in_it() {
        let dir = tempfile::tempdir().unwrap();
        open(dir.path(), "test").unwrap();
        let run = dir.path().join("Run");
        assert_eq!(fs::metadata(&run).unwrap().mode() & 0o777, 0o700);
        // One an older build made with the default mode is closed too.
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
        open(dir.path(), "test").unwrap();
        assert_eq!(fs::metadata(&run).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn new_and_reopened_logs_are_private_and_restarts_keep_the_earlier_output() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("helper.log");
        writeln!(output(&log, false).unwrap(), "first").unwrap();
        assert_eq!(fs::metadata(&log).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
        writeln!(output(&log, true).unwrap(), "second").unwrap();
        assert_eq!(fs::metadata(&log).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&log).unwrap(), "first\nsecond\n");
        assert_eq!(output(&log, false).unwrap().metadata().unwrap().len(), 0);
    }

    #[test]
    fn log_output_requires_a_regular_file_with_one_name() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("agent.log");
        let other = dir.path().join("other");
        fs::write(&other, "keep").unwrap();
        std::os::unix::fs::symlink(&other, &log).unwrap();
        assert!(output(&log, true).is_err());
        fs::remove_file(&log).unwrap();
        fs::hard_link(&other, &log).unwrap();
        assert!(output(&log, false).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "keep");
    }

    #[test]
    fn the_log_is_in_the_run_folder_and_says_when_it_started() {
        let support = scratch("start");
        drop(open(&support, "0.1.20261213").unwrap());
        drop(open(&support, "0.1.20261213").unwrap());
        let text = fs::read_to_string(path(&support)).unwrap();
        assert_eq!(text.matches("guesthouse-agent: started ").count(), 2, "{text}");
        assert!(text.contains("build 0.1.20261213"));
        let _ = fs::remove_dir_all(&support);
    }

    #[test]
    fn a_full_log_is_moved_aside() {
        let support = scratch("full");
        fs::create_dir_all(support.join("Run")).unwrap();
        fs::write(path(&support), vec![b'x'; (MOST_BYTES + 1) as usize]).unwrap();
        drop(open(&support, "b").unwrap());
        assert!(fs::metadata(path(&support)).unwrap().len() < 200);
        assert!(support.join("Run/agent.old.log").exists());
        let _ = fs::remove_dir_all(&support);
    }
}
