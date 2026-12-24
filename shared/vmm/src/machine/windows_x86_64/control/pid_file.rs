// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The file that says which process runs the machine of a run folder, and keeps a second one out of it.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crate::os::{keep_private, make_private, make_removable, remove_opened};
use crate::storage::open_own;

/// Windows refuses everybody a file that is just being removed, as the last machine's may be. That is over in
/// no time, but looks the same as a file this user has no right to.
const REMOVAL: Duration = Duration::from_secs(1);

/// It stays open for as long as the machine runs, and Windows lets nobody else write to or remove a file that
/// is open like this. It closes it when the process ends, whichever way. So one that is still there after a
/// crash, or after a Ctrl-C while the machine was being made, is in nobody's way: the next VMM takes it over.
///
/// It's opened with the right to remove it, as the VMM has confined itself by the machine's end.
pub(super) struct PidFile(Option<File>);

impl PidFile {
    /// Fails while another VMM has it. One that is just ending gets a moment to let go.
    pub(super) fn take(path: PathBuf) -> Result<Self, String> {
        let failed = |e| format!("write --pid-file {}: {e}", path.display());
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        let mut options = OpenOptions::new();
        make_removable(make_private(options.create(true).write(true).truncate(false)));
        let started = Instant::now();
        let mut file = loop {
            match open_own(&mut options, &path) {
                Err(e) if e.kind() == ErrorKind::PermissionDenied && started.elapsed() < REMOVAL => {
                    thread::sleep(Duration::from_millis(1));
                }
                opened => break opened.map_err(failed)?,
            }
        };
        if !file.metadata().map_err(failed)?.is_file() {
            return Err(format!("--pid-file {} must be a regular file", path.display()));
        }
        keep_private(&file).map_err(failed)?;
        file.set_len(0).map_err(failed)?;
        writeln!(file, "{}", std::process::id()).map_err(failed)?;
        Ok(Self(Some(file)))
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        // Before it's closed, so a file that another VMM makes in its place right after is never the one to go.
        if let Some(file) = self.0.take() {
            let _ = remove_opened(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;

    fn number(path: &std::path::Path) -> Option<u32> {
        fs::read_to_string(path).ok().map(|text| text.trim().parse().unwrap())
    }

    #[test]
    fn a_pid_file_has_one_machine_at_a_time() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("above").join("run").join("vmm.pid");
        let first = PidFile::take(path.clone()).unwrap();
        let err = PidFile::take(path.clone()).err().unwrap();
        assert!(err.contains("vmm.pid") && err.contains("in use"), "{err}");
        // The one that came too late took nothing away, and nobody else can either.
        assert_eq!(number(&path), Some(std::process::id()));
        assert!(fs::remove_file(&path).is_err() && fs::write(&path, "1").is_err());
        // The folders above keep their names too, and so nobody puts another in their place.
        assert!(fs::rename(folder.path().join("above"), folder.path().join("other")).is_err());
        drop(first);
        assert!(!path.exists());
        // One that a crash left behind, with a longer number.
        fs::write(&path, "4294967295\n").unwrap();
        let next = PidFile::take(path.clone()).unwrap();
        assert_eq!(number(&path), Some(std::process::id()));
        drop(next);
        assert!(!path.exists());
    }

    /// As in a quick restart.
    #[test]
    fn a_machine_that_ends_leaves_the_next_ones_file_alone() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("vmm.pid");
        // The next one comes at another moment of the last one's end each time, and before it too.
        let wait = |micros: u32| {
            let started = Instant::now();
            while started.elapsed() < Duration::from_micros(micros.into()) {
                std::hint::spin_loop();
            }
        };
        for round in 0..150u32 {
            let last = PidFile::take(path.clone()).unwrap();
            let both = Barrier::new(2);
            let next = thread::scope(|scope| {
                scope.spawn(|| {
                    both.wait();
                    wait(50u32.saturating_sub(round) * 10);
                    drop(last);
                });
                both.wait();
                wait(round.saturating_sub(50) * 4);
                let next = PidFile::take(path.clone()).unwrap();
                assert_eq!(number(&path), Some(std::process::id()));
                next
            });
            // Also once the last one is through with it.
            assert_eq!(number(&path), Some(std::process::id()), "round {round}");
            drop(next);
            assert!(!path.exists());
        }
    }
}
