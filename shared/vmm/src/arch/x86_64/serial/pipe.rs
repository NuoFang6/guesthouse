// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! COM1 on a named pipe. Only this thread touches the pipe.

use super::*;
use crate::devices::pl011::MAX_SERIAL_CLIENTS;
use crate::os::{EventPoller, PipeEnd, PollEvent};
use std::io::ErrorKind;

/// One more than is served: when a client that left still has a place, for what it typed, the next one has
/// to be able to knock.
pub const SERIAL_PIPE_ENDS: usize = MAX_SERIAL_CLIENTS + 1;

const WAKE: u64 = u64::MAX;

struct Client {
    end: PipeEnd,
    input: u64,
    output: u64,
    /// Otherwise the pipe's end waits for one.
    here: bool,
    /// Its number among all that came.
    number: u64,
    /// Not read until the guest reads, so what the client typed waits in the pipe.
    paused: bool,
    /// It hung up. There may still be something of it to read.
    gone: bool,
    queue: VecDeque<u8>,
    /// What the poller looks at: the input, and room for output.
    watched: (bool, bool),
}

impl Client {
    fn new(end: PipeEnd, index: usize, poller: &EventPoller) -> io::Result<Self> {
        let (input, output) = (2 * index as u64, 2 * index as u64 + 1);
        poller.register(end.input_event(), input, true, false)?;
        poller.register(end.output_event(), output, false, false)?;
        let watched = (true, false);
        Ok(Self {
            end,
            input,
            output,
            here: false,
            number: 0,
            paused: false,
            gone: false,
            queue: VecDeque::new(),
            watched,
        })
    }

    fn receive(&mut self, serial: &Com1Serial) -> io::Result<()> {
        let mut input = [0u8; RX_CAP];
        let room = serial.rx_room();
        self.paused = room == 0;
        if self.paused {
            return Ok(());
        }
        match self.end.read(&mut input[..room]) {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                serial.inject_rx(&input[..n]);
                Ok(())
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn send(&mut self, tx: &VecDeque<u8>) -> io::Result<()> {
        if self.gone {
            return Ok(());
        }
        let discard = (self.queue.len() + tx.len()).saturating_sub(MAX_CLIENT_TX_BUF);
        self.queue.drain(..discard);
        self.queue.extend(tx);
        while !self.queue.is_empty() {
            match self.end.write(self.queue.as_slices().0) {
                Ok(n) => {
                    self.queue.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                // Reading comes to its end too, once all that it typed is read.
                Err(e) if e.kind() == ErrorKind::BrokenPipe => {
                    self.gone = true;
                    self.queue.clear();
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Make room for the next client.
    fn leave(&mut self) {
        (self.here, self.paused, self.gone) = (false, false, false);
        self.queue.clear();
        if self.end.disconnect().is_err() {
            // This end is lost, and its event may be signaled for good.
            self.paused = true;
        }
    }

    fn watch(&mut self, poller: &EventPoller) {
        let watched = (!self.paused, !self.queue.is_empty());
        if watched != self.watched {
            let _ = poller.modify(self.end.input_event(), self.input, watched.0, false);
            let _ = poller.modify(self.end.output_event(), self.output, false, watched.1);
            self.watched = watched;
        }
    }
}

fn let_in(clients: &mut [Client], index: usize, number: u64) {
    match clients[index].end.accept() {
        Ok(true) => {}
        Ok(false) => return,
        Err(_) => return clients[index].leave(),
    }
    if clients.iter().filter(|client| client.here).count() == MAX_SERIAL_CLIENTS {
        // Of those that left, the one whose words have waited longest for the guest.
        let left = clients.iter_mut().filter(|client| client.here && client.end.client_left());
        match left.min_by_key(|client| client.number) {
            Some(gone) => gone.leave(),
            None => return clients[index].leave(),
        }
    }
    (clients[index].here, clients[index].number) = (true, number);
}

fn pipe_loop(serial: &Com1Serial, hub: &SocketHub, mut clients: Vec<Client>, poller: &EventPoller) {
    let mut events = [PollEvent::default(); 2 * SERIAL_PIPE_ENDS + 1];
    let mut tx = VecDeque::new();
    let mut came = 0;
    while let Ok(count) = poller.wait(&mut events, None) {
        let mut last = false;
        let ready = |token: u64| events[..count].iter().any(|e| e.token == token);
        tx.clear();
        if ready(WAKE) {
            hub.wake.drain();
            // After that, as it may have wiped out the signal for this too. Before what the guest said is
            // taken, so that its last words are sent.
            last = hub.stopped.load(Ordering::Acquire);
            std::mem::swap(&mut tx, &mut hub.pending.lock().unwrap());
        }
        for client in clients.iter_mut().filter(|client| client.here) {
            let received = if client.paused || ready(client.input) { client.receive(serial) } else { Ok(()) };
            if received.and_then(|()| client.send(&tx)).is_err() {
                client.leave();
            }
        }
        // A new client hears what the guest says from here on.
        for index in 0..clients.len() {
            if !clients[index].here && ready(clients[index].input) {
                came += 1;
                let_in(&mut clients, index, came);
            }
        }
        hub.clients.store(clients.iter().filter(|client| client.here).count(), Ordering::Release);
        for client in &mut clients {
            client.watch(poller);
        }
        if last {
            break;
        }
    }
    hub.clients.store(0, Ordering::Release);
}

/// Keep this handle while the pipe is in use. Dropping it ends the thread and the pipe.
pub struct Com1SerialPipe {
    serial: Arc<Com1Serial>,
    hub: Arc<SocketHub>,
    thread: Option<JoinHandle<()>>,
}

impl Com1SerialPipe {
    pub fn client_count(&self) -> usize {
        self.hub.clients.load(Ordering::Acquire)
    }
}

impl Drop for Com1SerialPipe {
    fn drop(&mut self) {
        self.hub.stopped.store(true, Ordering::Release);
        self.hub.wake.force_wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.serial.uart.lock().unwrap().socket = None;
    }
}

impl Com1Serial {
    /// Serve COM1 on the [`SERIAL_PIPE_ENDS`] ends of a pipe.
    pub fn attach_pipe(self: &Arc<Self>, ends: Vec<PipeEnd>) -> io::Result<Com1SerialPipe> {
        let hub = Arc::new(SocketHub {
            clients: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
            pending: Mutex::default(),
            wake: WakePipe::new()?,
        });
        let poller = EventPoller::new()?;
        poller.register(hub.wake.read_raw(), WAKE, true, false)?;
        let clients = ends.into_iter().enumerate().map(|(index, end)| Client::new(end, index, &poller));
        let clients = clients.collect::<io::Result<Vec<_>>>()?;
        let mut st = self.uart.lock().unwrap();
        if st.socket.is_some() {
            return Err(io::Error::new(ErrorKind::AlreadyExists, "COM1 already has a pipe"));
        }
        st.socket = Some(Arc::clone(&hub));
        drop(st);
        let mut pipe = Com1SerialPipe { serial: Arc::clone(self), hub: Arc::clone(&hub), thread: None };
        let serial = Arc::clone(self);
        let serve = move || pipe_loop(&serial, &hub, clients, &poller);
        pipe.thread = Some(thread::Builder::new().name("com1-pipe".into()).spawn(serve)?);
        Ok(pipe)
    }
}

#[cfg(test)]
mod tests;
