// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `--input-sock` on Windows, where it is a named pipe: the keyboard and pointer of the VM's window. What is
//! said is in `qmp_words`, the same as on Linux.
//!
//! One client is served at a time, so two windows never type at once. The next one can connect already, and
//! hears the greeting when its turn comes. Keys and buttons a client leaves held are let go when it goes.

use std::ffi::OsStr;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};

use super::held::InputTarget;
use super::qmp_words::Talk;
use crate::os::{EventPoller, PipeEnd, PollEvent, RawObject, WakePipe, serve_pipe};
use crate::traits::VmControlTarget;

#[cfg(test)]
mod tests;

/// The one that is served, and those that wait. Windows tells any more that the pipe is busy.
const PLACES: usize = 4;

struct Shared {
    stop: AtomicBool,
    resets: AtomicU32,
    wake: WakePipe,
}

/// The pipe has its name, and clients may come. They are served once the machine is there.
pub struct BoundInputPipe(Vec<PipeEnd>);

impl BoundInputPipe {
    /// Take `name`, the full name of a pipe, `\\.\pipe\...`.
    pub fn bind(name: &OsStr) -> io::Result<Self> {
        serve_pipe(name, PLACES).map(Self)
    }

    pub fn start(self, target: Arc<dyn VmControlTarget>) -> io::Result<InputPipe> {
        let (stop, resets, wake) = (AtomicBool::new(false), AtomicU32::new(0), WakePipe::new()?);
        let shared = Arc::new(Shared { stop, resets, wake });
        let poller = EventPoller::new()?;
        let mut server = Server { ends: self.0, poller, shared: Arc::clone(&shared), served: None, told: 0 };
        server.register()?;
        let thread = thread::Builder::new()
            .name("vmm-input".into())
            .spawn(move || server.run(&InputTarget::new(target.as_ref())))?;
        Ok(InputPipe { shared, thread: Some(thread) })
    }
}

/// The pipe at work. Dropping it ends that and gives the name back.
pub struct InputPipe {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl InputPipe {
    /// The guest restarted. Whoever is served hears of it.
    pub fn guest_reset(&self) {
        self.shared.resets.fetch_add(1, Ordering::Release);
        self.shared.wake.force_wake();
    }
}

impl Drop for InputPipe {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake.force_wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Server {
    ends: Vec<PipeEnd>,
    poller: EventPoller,
    shared: Arc<Shared>,
    /// Which of the ends is served, and what was said on it.
    served: Option<(usize, Talk)>,
    /// The resets that a client needn't hear of any more.
    told: u32,
}

impl Server {
    fn register(&self) -> io::Result<()> {
        let mut events = vec![self.shared.wake.read_raw()];
        events.extend(self.ends.iter().flat_map(|end| [end.input_event(), end.output_event()]));
        events.into_iter().try_for_each(|event| self.poller.register(event, event as u64, false, false))
    }

    /// Wait only for what there is something to do about: the others' events stay signaled until their turn.
    fn watch(&self) -> io::Result<()> {
        let set = |event: RawObject, watched| self.poller.modify(event, event as u64, watched, false);
        set(self.shared.wake.read_raw(), true)?;
        for (index, end) in self.ends.iter().enumerate() {
            let talk = self.served.as_ref().and_then(|(served, talk)| (*served == index).then_some(talk));
            set(end.input_event(), self.served.is_none() || talk.is_some())?;
            set(end.output_event(), talk.is_some_and(Talk::waits_to_send))?;
        }
        Ok(())
    }

    fn run(&mut self, target: &InputTarget<'_>) {
        while !self.shared.stop.load(Ordering::Acquire) {
            target.settle();
            let mut events = [PollEvent::default(); 1 + 2 * PLACES];
            let Ok(count) = self.watch().and_then(|()| self.poller.wait(&mut events, target.next_try()))
            else {
                break;
            };
            let came = |event: RawObject| events[..count].iter().any(|seen| seen.token == event as u64);
            if came(self.shared.wake.read_raw()) {
                self.shared.wake.drain();
            }
            let resets = self.shared.resets.load(Ordering::Acquire);
            if let Some((index, talk)) = &mut self.served {
                (self.told..resets).for_each(|_| talk.tell_reset());
                let end = &mut self.ends[*index];
                let heard = !came(end.input_event()) || talk.read(end, target, &self.shared.stop).is_ok();
                if !heard || talk.flush(end).is_err() {
                    self.send_away(target);
                }
            } else {
                self.let_one_in();
            }
            self.told = resets;
        }
        self.send_away(target);
    }

    fn let_one_in(&mut self) {
        for (index, end) in self.ends.iter_mut().enumerate() {
            if matches!(end.accept(), Ok(true)) {
                let mut talk = Talk::new();
                // One that has gone already is noticed when it is read from.
                let _ = talk.flush(end);
                self.served = Some((index, talk));
                return;
            }
        }
    }

    /// The window closed, or crashed, with these held.
    fn send_away(&mut self, target: &InputTarget<'_>) {
        if let Some((index, talk)) = self.served.take() {
            target.let_go(talk.held);
            // A place that can take no more clients goes, and the others stay.
            if self.ends[index].disconnect().is_err() {
                let end = self.ends.remove(index);
                for event in [end.input_event(), end.output_event()] {
                    let _ = self.poller.deregister(event);
                }
            }
        }
    }
}
