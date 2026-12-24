//! An MCP client's texts for the clipboard of a Windows guest on Guesthouse's own VMM. The client's viewer writes them
//! into a pipe, and this passes them on to the guest's screen helper, the way that the viewer's socket to it goes on
//! Hyper-V. Neither the viewer nor any other program can call the guest, and nothing that the guest says gets to the
//! viewer: it's told only whether the helper is there and whether a text was passed on ([`HelperSays`]).
//! The helper serves one connection at a time, the last that came. A machine on the own VMM has one such viewer at a
//! time ([`super::shown`]), so no two of these take it from each other.

use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::windows::io::AsHandle;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use guesthouse_frames_core::wire::{Packet, Reassembly};
use guesthouse_hcs::handles::{Rights, give};
use guesthouse_hcs::hvsock::handoff::HelperSays;
use guesthouse_host_windows::ssh::{Dial, GuestSocket};

/// The pause between two connections. The helper may be there only long after the viewer, once Windows is up.
const BETWEEN_CALLS: Duration = Duration::from_secs(1);

#[derive(Default)]
struct State {
    /// The viewer has gone.
    over: bool,
    /// The connection, once a text would get to the helper.
    call: Option<Box<dyn GuestSocket>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the viewer is still there after that long.
    fn waits(&self, pause: Duration) -> bool {
        let waited = self.changed.wait_timeout_while(self.lock(), pause, |state| !state.over);
        !waited.unwrap_or_else(PoisonError::into_inner).0.over
    }
}

/// Calls `helper` for as long as the viewer with the ID `process` keeps its ends of the two pipes, whose numbers
/// there this gives, as [`guesthouse_hcs::hvsock::handoff::OwnVmm::Open`] has them.
pub(super) fn start(helper: impl Dial, process: u32) -> io::Result<[u64; 2]> {
    let (says, tells) = io::pipe()?;
    let (texts, writes) = io::pipe()?;
    let given =
        [give(says.as_handle(), process, Rights::Same)?, give(writes.as_handle(), process, Rights::Same)?];
    let shared = Arc::<Shared>::default();
    let its = Arc::clone(&shared);
    let answers = tells.try_clone()?;
    thread::Builder::new().name("helper caller".into()).spawn(move || call(&helper, &tells, &its))?;
    thread::Builder::new().name("helper texts".into()).spawn(move || {
        // It ends with the viewer, or with one that says something else than texts.
        let _ = pass_on(&texts, &answers, &shared);
        let call = {
            let mut state = shared.lock();
            state.over = true;
            state.call.take()
        };
        shared.changed.notify_all();
        call.inspect(|call| call.close());
    })?;
    Ok(given)
}

fn say(mut to: &PipeWriter, said: HelperSays) -> bool {
    to.write_all(&[said as u8]).is_ok()
}

/// One connection to the helper after another.
fn call(helper: &impl Dial, tells: &PipeWriter, shared: &Shared) {
    loop {
        if let Ok(mut call) = helper.dial() {
            let goes_on = has(call.as_mut(), tells, shared);
            call.close();
            if !goes_on {
                return;
            }
        }
        if !shared.waits(BETWEEN_CALLS) {
            return;
        }
    }
}

/// Lets texts go to `call` until it ends. Whether the viewer is still there.
fn has(call: &mut dyn GuestSocket, tells: &PipeWriter, shared: &Shared) -> bool {
    let Ok(other) = call.try_clone() else { return true };
    {
        let mut state = shared.lock();
        if state.over {
            return false;
        }
        state.call = Some(other);
    }
    let is_told = say(tells, HelperSays::There);
    if is_told {
        // The helper has nothing to say. So this is the connection's end, or one that isn't the helper's.
        let _ = call.read(&mut [0]);
    }
    shared.lock().call = None;
    is_told && say(tells, HelperSays::Gone)
}

/// Passes on the viewer's texts and nothing else, and answers each.
fn pass_on(mut texts: &PipeReader, answers: &PipeWriter, shared: &Shared) -> io::Result<()> {
    let (mut incoming, mut bytes) = (Reassembly::default(), vec![0; 64 << 10]);
    loop {
        let read = texts.read(&mut bytes)?;
        if read == 0 {
            return Ok(());
        }
        incoming.feed(&bytes[..read]);
        while let Some(packet) = incoming.take().map_err(|error| io::Error::other(error.to_string()))? {
            if !matches!(packet, Packet::Clipboard(_)) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // Not with the lock held, as the guest may take its time.
            let call = shared.lock().call.as_ref().and_then(|call| call.try_clone().ok());
            let is_passed = call.is_some_and(|mut call| call.write_all(&packet.encode()).is_ok());
            if !say(answers, if is_passed { HelperSays::Passed } else { HelperSays::NotPassed }) {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests;
