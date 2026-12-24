// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Locates, spawns, and tracks standalone `Guesthouse.app/Contents/Helpers/guesthouse-screen`.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;

use guesthouse_core::{process, store, tools};

use super::crash::ScreenClosed;
use super::message::AppMsg;

/// The viewer's output in its machine's run folder.
pub const SCREEN_LOG: &str = "screen.log";
/// The output before it, once `SCREEN_LOG` grew past `SCREEN_LOG_CAP`.
pub const SCREEN_LOG_OLD: &str = "screen.old.log";
/// How large a viewer's log grows before it is moved aside and begun anew.
pub const SCREEN_LOG_CAP: u64 = 1024 * 1024;

/// Tracks spawned `guesthouse-screen` helper processes keyed by machine ID.
#[derive(Default)]
pub struct ScreenManager {
    children: HashMap<String, Viewer>,
}

struct Viewer {
    child: Child,
    /// Its machine's run folder.
    run: PathBuf,
    /// Only the log this child actually writes to.
    log: Option<PathBuf>,
    tx: Sender<AppMsg>,
}

impl Viewer {
    fn spawn(cmd: &mut Command, run: PathBuf, tx: &Sender<AppMsg>) -> io::Result<Self> {
        let log = run.join(SCREEN_LOG);
        let log = match open_log(&log).and_then(|file| Ok((file.try_clone()?, file))) {
            Ok((out, err)) => {
                cmd.stdout(out).stderr(err);
                Some(log)
            }
            Err(_) => {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
                None
            }
        };
        Ok(Self { child: cmd.spawn()?, run, log, tx: tx.clone() })
    }

    /// Both the periodic check and a request to reopen may see the exit first.
    fn still_open(&mut self, id: &str) -> bool {
        let status = match self.child.try_wait() {
            Ok(None) => return true,
            Ok(status) => status,
            Err(_) => None,
        };
        // Here, where no other viewer was started for this machine yet: the mark is this one's.
        // A viewer that crashed could not take it along.
        let _ = fs::remove_file(self.run.join("apps.active"));
        if let Some(status) = status.filter(|status| !status.success()) {
            let closed = ScreenClosed {
                machine: id.to_owned(),
                how: process::how_ended("it", &status),
                log: self.log.take(),
            };
            let _ = self.tx.send(AppMsg::ScreenClosed(closed));
        }
        false
    }
}

impl ScreenManager {
    pub(super) fn has_children(&self) -> bool {
        !self.children.is_empty()
    }

    /// Returns true if a previously launched viewer child for `machine_id` is still alive.
    pub fn is_open(&mut self, machine_id: &str) -> bool {
        let Some(viewer) = self.children.get_mut(machine_id) else { return false };
        if viewer.still_open(machine_id) {
            return true;
        }
        self.children.remove(machine_id);
        false
    }

    /// Launches `guesthouse-screen --machine <machine_id>` or brings an already-open viewer forward.
    pub fn open(
        &mut self,
        machine_id: &str,
        support_dir: &Path,
        force_socket: bool,
        shell: &dyn crate::shell::Shell,
        tx: &Sender<AppMsg>,
        program: Option<&str>,
    ) -> Result<(), String> {
        let run = store::run_folder(&support_dir.join("Machines"), machine_id);
        let sent = guesthouse_core::app_windows::send(&run, program.unwrap_or("desktop")).is_ok();
        if self.is_open(machine_id) {
            if !sent && program.is_some() {
                return Err("Viewer is starting. Try opening the program again.".into());
            }
            let _ = shell.activate_pid(self.children[machine_id].child.id());
            return Ok(());
        }
        if sent {
            return Ok(());
        }
        let bin = locate_screen_binary().ok_or_else(|| {
            "guesthouse-screen helper binary not found (checked beside app and GUESTHOUSE_SCREEN_BIN)"
                .to_string()
        })?;

        let mut cmd = guesthouse_core::environment::Child::Viewer {
            support: support_dir,
            socket: force_socket,
            program,
        }
        .command(&bin);
        cmd.args(["--machine", machine_id]).stdin(Stdio::null());
        let viewer = Viewer::spawn(&mut cmd, run, tx)
            .map_err(|e| format!("failed to start guesthouse-screen ({}): {e}", bin.display()))?;
        self.children.insert(machine_id.to_string(), viewer);
        Ok(())
    }

    /// Prunes exited `guesthouse-screen` children and returns whether any tracked state changed.
    /// One that ended other than by being closed is told, with where its log is; the logs of the
    /// others are kept under their cap.
    pub fn reap(&mut self) -> bool {
        let before = self.children.len();
        self.children.retain(|id, viewer| {
            if !viewer.still_open(id) {
                return false;
            }
            if let Some(log) = &viewer.log {
                let _ = keep_capped(log, SCREEN_LOG_CAP);
            }
            true
        });
        self.children.len() != before
    }
}

/// Opens a viewer's log to add to, moving one past its cap aside first.
pub fn open_log(log: &Path) -> io::Result<File> {
    if let Some(run_dir) = log.parent() {
        store::make_run_folder_private(run_dir)?;
    }
    if fs::metadata(log).is_ok_and(|meta| meta.len() > SCREEN_LOG_CAP) {
        fs::rename(log, log.with_file_name(SCREEN_LOG_OLD))?;
    }
    OpenOptions::new().create(true).append(true).open(log)
}

/// Keeps the log of a running viewer under `cap`: past it, what it holds is copied aside and the
/// file begun anew. The viewer writes at the end of the file whatever its length, so it carries on.
pub fn keep_capped(log: &Path, cap: u64) -> io::Result<()> {
    if fs::metadata(log)?.len() <= cap {
        return Ok(());
    }
    fs::copy(log, log.with_file_name(SCREEN_LOG_OLD))?;
    OpenOptions::new().write(true).open(log)?.set_len(0)
}

/// Locates `guesthouse-screen` checking `GUESTHOUSE_SCREEN_BIN`, `<bundle>/Contents/Helpers/`, and sibling build dirs.
pub fn locate_screen_binary() -> Option<PathBuf> {
    if let Some(env) = guesthouse_core::environment::development("GUESTHOUSE_SCREEN_BIN") {
        let p = PathBuf::from(env);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(helpers) = tools::helpers_beside(&exe) {
            let in_helpers = helpers.join("guesthouse-screen");
            if in_helpers.is_file() {
                return Some(in_helpers);
            }
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("guesthouse-screen");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if guesthouse_core::environment::isolated() {
        return None;
    }
    let app_helper = PathBuf::from("/Applications/Guesthouse.app/Contents/Helpers/guesthouse-screen");
    app_helper.is_file().then_some(app_helper)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_viewers_log_is_kept_in_its_run_folder_under_its_cap() {
        let support = tempfile::tempdir().unwrap();
        let log = store::run_folder(&support.path().join("Machines"), "win").join(SCREEN_LOG);
        let mut file = open_log(&log).unwrap();
        writeln!(file, "first words").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "first words\n");

        // Past the cap while it runs: moved aside, and what it writes next lands in a short file.
        let big = vec![b'x'; 300];
        file.write_all(&big).unwrap();
        keep_capped(&log, 100).unwrap();
        writeln!(file, "after").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "after\n");
        assert!(fs::read_to_string(log.with_file_name(SCREEN_LOG_OLD)).unwrap().starts_with("first words"));
        keep_capped(&log, 100).unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "after\n");

        // Past the cap when it opens again: begun anew, the old one aside.
        drop(file);
        fs::write(&log, vec![b'y'; (SCREEN_LOG_CAP + 1) as usize]).unwrap();
        let mut file = open_log(&log).unwrap();
        writeln!(file, "new run").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "new run\n");
        assert_eq!(fs::metadata(log.with_file_name(SCREEN_LOG_OLD)).unwrap().len(), SCREEN_LOG_CAP + 1);
    }

    #[test]
    fn a_viewer_that_ends_by_itself_is_told_with_its_log_and_one_closed_is_not() {
        use std::sync::mpsc;
        let support = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut screens = ScreenManager::default();
        for (id, script) in [("crashed", "kill -SEGV $$"), ("closed", "exit 0")] {
            let run = store::run_folder(&support.path().join("Machines"), id);
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", &format!("echo said by {id} >&2; {script}")]);
            screens.children.insert(id.into(), Viewer::spawn(&mut cmd, run, &tx).unwrap());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !screens.children.is_empty() && std::time::Instant::now() < deadline {
            screens.reap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let told: Vec<ScreenClosed> = rx
            .try_iter()
            .map(|msg| match msg {
                AppMsg::ScreenClosed(closed) => closed,
                _ => panic!("only screens are told"),
            })
            .collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].machine, "crashed");
        assert_eq!(told[0].how, "it crashed (signal 11, SIGSEGV)");
        let log = told[0].log.clone().unwrap();
        assert_eq!(fs::read_to_string(log).unwrap(), "said by crashed\n");
        // A reopen starts from a clean slate: nothing of the old one is tracked.
        assert!(!screens.is_open("crashed"));
    }

    #[test]
    fn checking_before_reap_reports_each_failure_once_and_only_with_its_own_log() {
        let support = tempfile::tempdir().unwrap();
        let run = store::run_folder(&support.path().join("Machines"), "win");
        let log = run.join(SCREEN_LOG);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut screens = ScreenManager::default();
        for expected in [Some(log.clone()), None] {
            if expected.is_none() {
                // Force the second open to fail even when the tests run as root.
                fs::remove_file(&log).unwrap();
                fs::create_dir(&log).unwrap();
            }
            let mut viewer = Viewer::spawn(&mut Command::new("/usr/bin/false"), run.clone(), &tx).unwrap();
            viewer.child.wait().unwrap();
            screens.children.insert("win".into(), viewer);
            assert!(!screens.is_open("win"));
            let AppMsg::ScreenClosed(closed) = rx.try_recv().unwrap() else { panic!("missing exit") };
            assert_eq!(closed.machine, "win");
            assert_eq!(closed.log, expected);
            assert!(!screens.reap());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn a_viewer_that_ended_takes_its_osmose_mark_along_before_the_next_one_starts() {
        let support = tempfile::tempdir().unwrap();
        let run = store::run_folder(&support.path().join("Machines"), "win");
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut screens = ScreenManager::default();
        for (program, log_opens) in
            [("/usr/bin/true", true), ("/usr/bin/false", true), ("/usr/bin/true", false)]
        {
            fs::create_dir_all(&run).unwrap();
            if !log_opens {
                fs::remove_file(run.join(SCREEN_LOG)).unwrap();
                fs::create_dir(run.join(SCREEN_LOG)).unwrap();
            }
            let mut viewer = Viewer::spawn(&mut Command::new(program), run.clone(), &tx).unwrap();
            viewer.child.wait().unwrap();
            fs::write(run.join("apps.active"), b"").unwrap();
            screens.children.insert("win".into(), viewer);
            assert!(!screens.is_open("win"));
            assert!(!run.join("apps.active").exists(), "{program}, log {log_opens}");
            // The next viewer's own mark is left alone.
            fs::write(run.join("apps.active"), b"").unwrap();
            assert!(!screens.reap());
            assert!(run.join("apps.active").exists());
        }
    }
}
