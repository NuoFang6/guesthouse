// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The control server on a named pipe, which Windows has in place of a Unix socket. What is said on it is the
//! same.
//!
//! A pipe differs in two ways. A client that finds all [`MAX_CLIENTS`] places taken isn't let in and sent
//! away: Windows tells it that the pipe is busy, and it may wait for a place. And to end a connection throws
//! away what the client has not read yet, so after the last answer it is the client that hangs up, within the
//! time an idle one has.

use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::MAX_CLIENTS;
use super::client::{CLIENT_IDLE_TIMEOUT, ClientConn, append_checked_input, process_buffered_lines};
use super::held::InputTarget;
use super::worker::{OpSender, PendingReply, spawn_op_worker};
use crate::os::{EventPoller, PipeEnd, PollEvent, RawObject, WakePipe, serve_pipe};
use crate::traits::VmControlTarget;

#[cfg(test)]
mod tests;

const WAKE: u64 = u64::MAX;

/// What the last operation gets to end in, once the server does. It may be at a file on a network share that is
/// gone, and nobody waits for its answer any more.
const LAST_OP: Duration = Duration::from_secs(2);

/// The pipe has its name, and clients may come. They are served once the machine is there.
pub struct BoundControlServer(Vec<PipeEnd>);

impl BoundControlServer {
    pub fn start(self, target: Arc<dyn VmControlTarget>) -> io::Result<ControlServer> {
        self.start_with_idle_timeout(target, CLIENT_IDLE_TIMEOUT)
    }

    fn start_with_idle_timeout(
        self,
        target: Arc<dyn VmControlTarget>,
        idle_timeout: Duration,
    ) -> io::Result<ControlServer> {
        let wake = Arc::new(WakePipe::new()?);
        let poller = EventPoller::new()?;
        poller.register(wake.read_raw(), WAKE, true, false)?;
        let places = self.0.into_iter().enumerate().map(|(index, end)| Place::new(end, index, &poller));
        let places = places.collect::<io::Result<Vec<_>>>()?;

        let stop = Arc::new(AtomicBool::new(false));
        let replies = Arc::new(Mutex::new(Vec::new()));
        let answered = Arc::clone(&wake);
        let (op_tx, op_thread) =
            spawn_op_worker(Arc::clone(&target), Arc::clone(&stop), Arc::clone(&replies), move || {
                answered.wake();
            })?;
        // From here on dropping it ends the worker, whose other end the closure below takes along.
        let (theirs, wakes) = (Arc::clone(&stop), Arc::clone(&wake));
        let mut server = ControlServer { stop: theirs, wake: wakes, server: None, ops: Some(op_thread) };
        let serve = move || {
            let vm = InputTarget::new(target.as_ref());
            Server { places, poller, wake, stop, vm, op_tx, replies, idle_timeout }.run();
        };
        server.server = Some(thread::Builder::new().name("vmm-control".into()).spawn(serve)?);
        Ok(server)
    }
}

/// Dropping it ends the server and gives the name back.
pub struct ControlServer {
    stop: Arc<AtomicBool>,
    wake: Arc<WakePipe>,
    server: Option<JoinHandle<()>>,
    ops: Option<JoinHandle<()>>,
}

impl ControlServer {
    /// Take `name`, the full name of a pipe, `\\.\pipe\...`.
    pub fn bind(name: &OsStr) -> io::Result<BoundControlServer> {
        serve_pipe(name, MAX_CLIENTS).map(BoundControlServer)
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.force_wake();
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
        let Some(ops) = self.ops.take() else { return };
        let asked = Instant::now();
        while !ops.is_finished() {
            if asked.elapsed() >= LAST_OP {
                // All that it uses is its own share of, so it may go on until the process ends.
                eprintln!("guesthouse-vmm: a request on the control pipe has not ended, and is left behind");
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let _ = ops.join();
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One of the pipe's ends. It outlives its clients.
struct Place {
    end: PipeEnd,
    client: Option<ClientConn<()>>,
    index: usize,
    wants_room: bool,
}

impl Place {
    fn new(end: PipeEnd, index: usize, poller: &EventPoller) -> io::Result<Self> {
        let place = Self { end, client: None, index, wants_room: false };
        poller.register(place.end.input_event(), place.token(), true, false)?;
        poller.register(place.end.output_event(), place.token(), false, false)?;
        Ok(place)
    }

    fn token(&self) -> u64 {
        self.index as u64
    }

    /// How long the client may stay as it is, if that has an end.
    fn time_left(&self, idle_timeout: Duration) -> Option<Duration> {
        let client = self.client.as_ref()?;
        let may_stay = client.in_flight || (client.is_idle_exempt() && !client.close_after_write);
        (!may_stay).then(|| idle_timeout.saturating_sub(client.last_activity.elapsed()))
    }
}

struct Server<'a> {
    places: Vec<Place>,
    poller: EventPoller,
    wake: Arc<WakePipe>,
    stop: Arc<AtomicBool>,
    vm: InputTarget<'a>,
    op_tx: OpSender,
    replies: Arc<Mutex<Vec<PendingReply>>>,
    idle_timeout: Duration,
}

impl Server<'_> {
    fn run(&mut self) {
        let mut events = [PollEvent::default(); 2 * MAX_CLIENTS + 1];
        let mut next_id = 1;
        while !self.stop.load(Ordering::Acquire) {
            for index in 0..self.places.len() {
                if self.places[index].time_left(self.idle_timeout) == Some(Duration::ZERO) {
                    self.send_away(index);
                }
            }
            self.vm.settle();
            let idle = self.places.iter().filter_map(|place| place.time_left(self.idle_timeout));
            let timeout = idle.chain(self.vm.next_try()).min();
            let Ok(count) = self.poller.wait(&mut events, timeout) else { break };
            if events[..count].iter().any(|event| event.token == WAKE) {
                self.wake.drain();
                if self.stop.load(Ordering::Acquire) {
                    break;
                }
                self.deliver_replies();
            }
            for index in 0..self.places.len() {
                if events[..count].iter().any(|event| event.token == index as u64) {
                    self.serve(index, &mut next_id);
                }
            }
        }
        for place in &mut self.places {
            if let Some(client) = place.client.take() {
                self.vm.let_go(client.held);
            }
        }
    }

    fn serve(&mut self, index: usize, next_id: &mut u64) {
        let place = &mut self.places[index];
        if place.client.is_none() {
            match place.end.accept() {
                Ok(true) => {
                    place.client = Some(ClientConn::new(*next_id, ()));
                    *next_id = next_id.wrapping_add(1);
                }
                Ok(false) => return,
                Err(_) => return self.send_away(index),
            }
        }
        let stays = self.receive(index);
        self.flush(index, stays);
    }

    /// Whether the client is still there.
    fn receive(&mut self, index: usize) -> bool {
        let Place { end, client: Some(client), .. } = &mut self.places[index] else { return true };
        // Once, as the others want their turn. If there is more, the event stays signaled.
        let mut chunk = [0u8; 4096];
        match end.read(&mut chunk) {
            Ok(0) => {
                client.eof = true;
                process_buffered_lines(index as RawObject, client, &self.vm, &self.op_tx);
                false
            }
            // Nothing it says is heard any more, but it has to be read to learn that it hung up.
            Ok(_) if client.close_after_write => true,
            Ok(len) => {
                client.last_activity = Instant::now();
                if append_checked_input(client, &chunk[..len]) {
                    process_buffered_lines(index as RawObject, client, &self.vm, &self.op_tx);
                }
                true
            }
            Err(e) => e.kind() == ErrorKind::WouldBlock,
        }
    }

    fn deliver_replies(&mut self) {
        let replies = std::mem::take(&mut *self.replies.lock().unwrap_or_else(|e| e.into_inner()));
        for reply in replies {
            let index = reply.fd as usize;
            // The one who asked may be gone, and another in its place.
            let Some(client) = self.places[index].client.as_mut().filter(|c| c.id == reply.client_id) else {
                continue;
            };
            client.in_flight = false;
            client.last_activity = Instant::now();
            let stays = client.queue_bytes(&reply.bytes);
            if stays {
                process_buffered_lines(index as RawObject, client, &self.vm, &self.op_tx);
            }
            self.flush(index, stays);
        }
    }

    /// Write what can be written, and end the connection unless the client `stays`.
    fn flush(&mut self, index: usize, mut stays: bool) {
        let place = &mut self.places[index];
        let Some(client) = &mut place.client else { return };
        while stays && !client.write_buf.is_empty() {
            match place.end.write(client.write_buf.as_slices().0) {
                Ok(len) => {
                    client.write_buf.drain(..len);
                    client.last_activity = Instant::now();
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => stays = false,
            }
        }
        // Its answer is on its way, or nobody waits for it.
        let quit = client.quit_after_write && (!stays || client.write_buf.is_empty());
        if quit {
            client.quit_after_write = false;
        }
        let wants_room = !client.write_buf.is_empty();
        if stays && wants_room != place.wants_room {
            let (event, token) = (place.end.output_event(), place.token());
            stays = self.poller.modify(event, token, false, wants_room).is_ok();
            place.wants_room = wants_room;
        }
        if !stays {
            self.send_away(index);
        }
        if quit {
            self.vm.vm.quit();
        }
    }

    /// End the connection, and make the place free for the next client.
    fn send_away(&mut self, index: usize) {
        let place = &mut self.places[index];
        if let Some(client) = place.client.take() {
            self.vm.let_go(client.held);
        }
        let token = place.token();
        if std::mem::take(&mut place.wants_room) {
            let _ = self.poller.modify(place.end.output_event(), token, false, false);
        }
        if let Err(err) = place.end.disconnect() {
            eprintln!("guesthouse-vmm: one of the control pipe's places is lost: {err}");
            let _ = self.poller.modify(place.end.input_event(), token, false, false);
        }
    }
}
