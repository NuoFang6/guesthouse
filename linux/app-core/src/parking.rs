//! The daemon's part in a pause: parked, it lets none of the guest's deadlines run out while QEMU
//! holds the guest (`guesthouse_daemon::park`). The app asks it through [`Parking`], which a test fills
//! with a stand-in as it does QEMU's monitor, so no test needs a daemon.

use crate::context::Context;
use crate::daemon::is_own_daemon;
use guesthouse_daemon::park::{self, Op, State};
use guesthouse_daemon::slot::Slot;
use std::io;
use std::path::Path;
use std::time::Duration;

/// How long the app waits for the daemon's answer, in all. The daemon answers from its main loop,
/// which a run on the card can hold for a moment.
pub const PATIENCE: Duration = Duration::from_secs(5);
/// The same as the guest goes on. The daemon brings its video memory back first on a card where it
/// copies it, which takes about a second for each 9 GiB on a fast slot, and longer on a slow one.
pub const UNPARK_PATIENCE: Duration = Duration::from_secs(15);

/// Asks the daemon of a run folder to park, unpark or say how it stands.
pub trait Parking: Send + Sync {
    fn ask(&self, run_folder: &Path, op: Op) -> io::Result<State>;
}

/// The daemon's control socket, in the control folder beside the run folder.
pub struct ControlSocket;

impl Parking for ControlSocket {
    fn ask(&self, run_folder: &Path, op: Op) -> io::Result<State> {
        park::ask(run_folder, op, if op == Op::Unpark { UNPARK_PATIENCE } else { PATIENCE })
    }
}

impl Context {
    /// Asks the daemon in this slot, or in this process's own. An answer whose state is not the one
    /// asked for is an error too, as only a daemon that did what it was asked has done it.
    pub fn ask_daemon(&self, slot: Option<Slot>, op: Op) -> io::Result<State> {
        let state = self.parking.ask(&self.run_folder(slot), op)?;
        match op {
            Op::Park if !state.parked => Err(io::Error::other("the daemon is not parked")),
            Op::Unpark if state.parked => Err(io::Error::other("the daemon is still parked")),
            _ => Ok(state),
        }
    }

    /// Whether the daemon in this slot has left its note that it is parked, and is still that slot's
    /// daemon. A daemon that ended while parked leaves its note behind, and one that starts takes it
    /// away.
    pub fn daemon_parked(&self, slot: Option<Slot>) -> bool {
        let Some(pid) = park::read_note(&self.run_folder(slot)) else { return false };
        is_own_daemon(self, &pid.to_string(), slot.unwrap_or(self.slot))
    }
}

#[cfg(test)]
pub mod stand_in {
    //! A daemon that does as it is asked, and leaves its note as the real one does, or fails what it is
    //! told to.

    use super::*;
    use crate::processes::stand_in::fake_process;
    use guesthouse_daemon::slot::{PARKED_NOTE, control_beside};
    use std::fs;
    use std::sync::Mutex;

    /// The pid a stand-in daemon has, among the test's pretend processes.
    pub const DAEMON_PID: u32 = 30;

    /// The daemon of this slot among the test's pretend processes, as [`is_own_daemon`] knows it.
    pub fn fake_daemon(context: &Context, slot: Slot) {
        let program = context.paths.binary(crate::daemon::DAEMON_PROGRAM).display().to_string();
        let base = context.paths.runtime.display().to_string();
        let environment = format!("{}={}", crate::context::SLOT_VARIABLE, slot.number());
        fake_process(context, DAEMON_PID, &[&program, &base], &[&environment], "");
    }

    #[derive(Default)]
    pub struct RecordingDaemon {
        asked: Mutex<Vec<Op>>,
        /// What it fails, as a daemon with no socket would.
        failing: Vec<Op>,
    }

    impl RecordingDaemon {
        pub fn failing(ops: &[Op]) -> Self {
            Self { failing: ops.to_vec(), ..Self::default() }
        }

        /// What it was asked since the last look.
        pub fn asked(&self) -> Vec<Op> {
            std::mem::take(&mut *self.asked.lock().unwrap())
        }
    }

    impl Parking for RecordingDaemon {
        /// Does as it is asked and leaves its note, with [`DAEMON_PID`], as the daemon does.
        fn ask(&self, run_folder: &Path, op: Op) -> io::Result<State> {
            self.asked.lock().unwrap().push(op);
            if self.failing.contains(&op) {
                return Err(io::ErrorKind::ConnectionRefused.into());
            }
            let note = control_beside(run_folder).join(PARKED_NOTE);
            fs::create_dir_all(control_beside(run_folder))?;
            match op {
                Op::Park => fs::write(&note, format!("{DAEMON_PID}\n"))?,
                Op::Unpark => {
                    let _ = fs::remove_file(&note);
                }
                Op::Status => {}
            }
            Ok(State { parked: note.exists(), settled: true })
        }
    }
}
