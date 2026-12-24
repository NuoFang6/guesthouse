// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `--input-sock` on Windows, where it is a named pipe: the keyboard and pointer of the VM's window. What is
//! said is in `qmp_words`, the same as on Linux.
//!
//! A few clients can be there at once, and one of them has the input, so two never type at once: the window that
//! the person is in ([`Turn`]), or else the one that came first. The others can go on asking and are told that
//! it isn't theirs. Keys and buttons that a client holds are let go when it loses the input or goes.

use std::ffi::OsStr;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};

use super::held::InputTarget;
use super::qmp_words::{Talk, Turn};
use crate::os::{EventPoller, PipeEnd, PollEvent, RawObject, WakePipe, serve_pipe};
use crate::traits::VmControlTarget;

#[cfg(test)]
mod tests;

/// How many clients can be there. Windows tells any more that the pipe is busy.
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
        let places = self.0.into_iter().map(|end| Place { end, client: None }).collect();
        let mut server = Server { places, poller, shared: Arc::clone(&shared), count: 0, told: 0 };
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
    /// The guest restarted. Whoever is there hears of it.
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

struct Client {
    talk: Talk,
    /// When it came or last asked for the input, by [`Server::count`].
    since: u64,
}

struct Place {
    end: PipeEnd,
    client: Option<Client>,
}

struct Server {
    places: Vec<Place>,
    poller: EventPoller,
    shared: Arc<Shared>,
    /// Counts who came and who asked for the input.
    count: u64,
    /// The resets that a client needn't hear of any more.
    told: u32,
}

impl Server {
    fn register(&self) -> io::Result<()> {
        let mut events = vec![self.shared.wake.read_raw()];
        events
            .extend(self.places.iter().flat_map(|place| [place.end.input_event(), place.end.output_event()]));
        events.into_iter().try_for_each(|event| self.poller.register(event, event as u64, false, false))
    }

    /// Wait only for what there is something to do about.
    fn watch(&self) -> io::Result<()> {
        let set = |event: RawObject, watched| self.poller.modify(event, event as u64, watched, false);
        set(self.shared.wake.read_raw(), true)?;
        for Place { end, client } in &self.places {
            set(end.input_event(), true)?;
            set(end.output_event(), client.as_ref().is_some_and(|client| client.talk.waits_to_send()))?;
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
            let came: Vec<u64> = events[..count].iter().map(|seen| seen.token).collect();
            if came.contains(&(self.shared.wake.read_raw() as u64)) {
                self.shared.wake.drain();
            }
            let resets = self.shared.resets.load(Ordering::Acquire);
            // From the last, as a place that is lost goes out of the list.
            for index in (0..self.places.len()).rev() {
                let has_input = came.contains(&(self.places[index].end.input_event() as u64));
                self.serve(index, has_input, resets - self.told, target);
                // Before the next one's words, which may be the first that it has the input for.
                self.give_input(target);
            }
            self.told = resets;
        }
        (0..self.places.len()).rev().for_each(|index| self.send_away(index, target));
    }

    fn serve(&mut self, index: usize, has_input: bool, resets: u32, target: &InputTarget<'_>) {
        let Place { end, client } = &mut self.places[index];
        if client.is_none() && has_input && matches!(end.accept(), Ok(true)) {
            self.count += 1;
            let mut talk = Talk::new();
            talk.has_input = false;
            // One that has gone already is noticed when it is read from.
            let _ = talk.flush(end);
            *client = Some(Client { talk, since: self.count });
        } else if let Some(Client { talk, .. }) = client {
            (0..resets).for_each(|_| talk.tell_reset());
            let heard = !has_input || talk.read(end, target, &self.shared.stop).is_ok();
            if !heard || talk.flush(end).is_err() {
                self.send_away(index, target);
            }
        }
    }

    /// Gives the input to whose turn it is. Whoever had it lets go of all it holds first.
    fn give_input(&mut self, target: &InputTarget<'_>) {
        for client in self.places.iter_mut().filter_map(|place| place.client.as_mut()) {
            if std::mem::take(&mut client.talk.asked_now) {
                self.count += 1;
                client.since = self.count;
            }
        }
        let next = self.places.iter().enumerate().filter_map(|(index, place)| {
            let client = place.client.as_ref().filter(|client| client.talk.greeted)?;
            Some((rank(client.talk.turn, client.since), index))
        });
        let next = next.max().map(|(_, index)| index);
        for (index, place) in self.places.iter_mut().enumerate() {
            if let Some(Client { talk, .. }) = &mut place.client
                && talk.has_input
                && next != Some(index)
            {
                take_input(talk, target);
            }
        }
        if let Some(client) = next.and_then(|index| self.places[index].client.as_mut()) {
            client.talk.has_input = true;
        }
    }

    /// The window closed, or crashed, or said something that no window says.
    fn send_away(&mut self, index: usize, target: &InputTarget<'_>) {
        let Some(mut gone) = self.places[index].client.take() else { return };
        take_input(&mut gone.talk, target);
        // A place that can take no more clients goes, and the others stay.
        if self.places[index].end.disconnect().is_err() {
            let Place { end, .. } = self.places.remove(index);
            for event in [end.input_event(), end.output_event()] {
                let _ = self.poller.deregister(event);
            }
        }
    }
}

/// The highest has the input: the last to say that a person types in it, or else the first that came.
fn rank(turn: Turn, since: u64) -> (Turn, u64) {
    (turn, if turn == Turn::Now { since } else { u64::MAX - since })
}

/// Lets go of what the client holds. The next one starts at the tablet.
fn take_input(talk: &mut Talk, target: &InputTarget<'_>) {
    talk.has_input = false;
    target.let_go(std::mem::take(&mut talk.held));
    if std::mem::take(&mut talk.has_mouse) {
        let _ = target.vm.select_pointer(false);
    }
}
