//! The helper that plays the sound of a machine on Guesthouse's own VMM.

use super::{Vmm, each_line, start_in};
use crate::events::Sink;
use crate::native_vmm::Pipes;
use guesthouse_hcs::named_pipe;
use guesthouse_hcs::process::Process;
use std::os::windows::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// How long it may take to be there for the VMM, which looks for it once.
const PATIENCE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);

/// What plays the sound of one VMM, and ends with it.
pub(super) struct SoundHelper(pub(super) Process);

impl SoundHelper {
    pub(super) fn start(
        program: &Path,
        name: &str,
        pipes: &Pipes,
        vmm: &Vmm,
        sink: &Arc<dyn Sink>,
    ) -> Result<Self, String> {
        let (process, errors) = start_in(vmm, program, &pipes.sound_helper_line(name))?;
        let helper = Self(process);
        let sink = Arc::clone(sink);
        thread::spawn(move || each_line(errors, |line| sink.note(line)));
        helper.wait_for_place(&pipes.sound).map_err(|error| format!("{} {error}", program.display()))?;
        Ok(helper)
    }

    /// Waits until `pipe` is served while it runs. Of one that has ended the pipe isn't, whoever serves it.
    pub(super) fn wait_for_place(&self, pipe: &str) -> Result<(), String> {
        let started = Instant::now();
        loop {
            // Asked first, so that the helper is known to have run after it.
            let has_place = named_pipe::has_place(pipe);
            if let Some(code) = self.0.try_wait().map_err(|error| error.to_string())? {
                return Err(format!("ended ({})", ExitStatus::from_raw(code)));
            }
            if has_place {
                return Ok(());
            }
            if started.elapsed() > PATIENCE {
                return Err("wasn't ready in time".into());
            }
            thread::sleep(POLL);
        }
    }
}

impl Drop for SoundHelper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        // What is ended is gone soon, and its job ends it with the machine if not.
        let _ = self.0.ended_within(PATIENCE);
    }
}
