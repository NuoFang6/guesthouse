// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A port's end on a Windows host: a named pipe of this user's with one client at a time. Who comes while
//! another is there finds the pipe busy, and tries again.
//!
//! A pipe says that its client has left only to one who reads, and nobody does while the guest doesn't. So a
//! client whose words wait for the guest is looked at once a second, and one that left gives its place up soon
//! after, read or not.
//!
//! What a client says while no program in the guest has the port open is dropped as it comes.

use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::{Duration, Instant};

use super::guest::HostEnd;
use crate::os::{EventPoller, PipeEnd, PollEvent, serve_pipe};

// Named, as this file is in the place of another.
#[cfg(test)]
#[path = "socket_windows/tests.rs"]
mod tests;

/// How often a client that isn't read is looked at, how long the words of one that left wait for the guest, and
/// when a pipe that Windows refused to listen on is tried again.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// The most that one look drops of what a client said to nobody.
const DROPPED_AT_ONCE: usize = 1 << 20;

struct Client {
    /// It hung up. What it wrote before is still the guest's to read, for a moment.
    gone: Option<Instant>,
    readable: bool,
    writable: bool,
}

pub(super) struct PortSocket {
    end: PipeEnd,
    client: Option<Client>,
    /// The pipe doesn't wait for a client, although there is none.
    is_lost: bool,
    retry: Option<Instant>,
    /// What the poller watches: the pipe's input, a new client included, and room for output. Nothing before
    /// the first [`Self::watch`].
    watched: Option<(bool, bool)>,
}

/// The poller's name for the input or the output of the port at `at`.
fn token(at: usize, output: bool) -> u64 {
    2 * at as u64 + u64::from(output)
}

impl PortSocket {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let end = serve_pipe(path.as_os_str(), 1)?.pop().ok_or(ErrorKind::NotFound)?;
        Ok(Self { end, client: None, is_lost: false, retry: None, watched: None })
    }

    pub fn has_client(&self) -> bool {
        self.client.is_some()
    }

    /// Whether the client only waits for the guest to read its last words.
    pub fn client_is_gone(&self) -> bool {
        self.client.as_ref().is_some_and(|client| client.gone.is_some())
    }

    /// Whether a client that has gone has kept its place for long enough. Nobody else can come before.
    pub fn is_overdue(&self) -> bool {
        let gone = self.client.as_ref().and_then(|client| client.gone);
        gone.is_some_and(|gone| gone.elapsed() >= LOOK_AGAIN)
    }

    /// Drops all that the client has said, by way of `chunk`. False if there may be more than one look takes.
    pub fn drop_input(&mut self, chunk: &mut [u8]) -> bool {
        let mut dropped = 0;
        while let Some(read) = self.read(chunk) {
            dropped += read;
            if dropped >= DROPPED_AT_ONCE {
                return false;
            }
        }
        true
    }

    /// When to look at the pipe again without an event.
    pub fn retry(&self) -> Option<Instant> {
        self.retry
    }

    pub fn hang_up(&mut self, _poller: &EventPoller) {
        self.next_client();
    }

    /// Sends the client away, if there is one, and waits for another.
    fn next_client(&mut self) {
        self.client = None;
        self.is_lost = self.end.disconnect().is_err();
        self.retry = self.is_lost.then(|| Instant::now() + LOOK_AGAIN);
    }

    /// Takes note of what the poller saw at the port's client.
    pub fn client_event(&mut self, event: &PollEvent, at: usize) {
        let Some(client) = &mut self.client else { return };
        if event.token == token(at, false) {
            client.readable = true;
            if client.gone.is_none() && self.end.client_left() {
                client.gone = Some(Instant::now());
            }
        } else if event.token == token(at, true) {
            client.writable = true;
        }
    }

    /// Whether a new client may be waiting.
    pub fn is_called(&self, event: &PollEvent, at: usize) -> bool {
        event.token == token(at, false) && self.client.is_none() && !self.is_lost
    }

    /// Takes the client that has come, if it's still there.
    pub fn accept(&mut self, _poller: &EventPoller, _at: usize) {
        match self.end.accept() {
            Ok(true) => self.client = Some(Client { gone: None, readable: false, writable: true }),
            Ok(false) => {}
            Err(_) => self.next_client(),
        }
    }

    /// Has the poller watch what can move the port on. The input is watched whether or not the guest would
    /// `read`, as it also tells of a client that leaves, but only until it has something: its event stays
    /// signaled from then on.
    pub fn watch(&mut self, poller: &EventPoller, at: usize, _read: bool, write: bool) -> io::Result<()> {
        if self.retry.is_some_and(|retry| retry <= Instant::now()) {
            self.retry = None;
            if self.is_lost {
                self.next_client();
            }
        }
        let watched = match &mut self.client {
            None => (!self.is_lost, false),
            Some(client) => {
                if client.readable && client.gone.is_none() && self.end.client_left() {
                    client.gone = Some(Instant::now());
                }
                if client.readable && self.retry.is_none() {
                    self.retry = Some(Instant::now() + LOOK_AGAIN);
                } else if !client.readable {
                    self.retry = None;
                }
                (!client.readable, write && !client.writable)
            }
        };
        if self.watched != Some(watched) {
            let (input, output) = (self.end.input_event(), self.end.output_event());
            if self.watched.is_none() {
                poller.register(input, token(at, false), watched.0, false)?;
                poller.register(output, token(at, true), false, watched.1)?;
            } else {
                poller.modify(input, token(at, false), watched.0, false)?;
                poller.modify(output, token(at, true), false, watched.1)?;
            }
            self.watched = Some(watched);
        }
        Ok(())
    }
}

impl HostEnd for PortSocket {
    fn listens(&self) -> bool {
        self.client.as_ref().is_some_and(|client| client.gone.is_none())
    }

    fn write(&mut self, bytes: &[u8]) -> Option<usize> {
        let client = self.client.as_mut().filter(|client| client.writable && client.gone.is_none())?;
        match self.end.write(bytes) {
            Ok(taken) => Some(taken),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                client.writable = false;
                None
            }
            Err(_) => {
                client.gone = Some(Instant::now());
                client.readable = true;
                None
            }
        }
    }

    fn has_input(&self) -> bool {
        self.client.as_ref().is_some_and(|client| client.readable)
    }

    fn read(&mut self, bytes: &mut [u8]) -> Option<usize> {
        let client = self.client.as_mut()?;
        match self.end.read(bytes) {
            Ok(read) if read != 0 => return Some(read),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                client.readable = false;
                // Nothing more can come from one that is gone.
                client.gone?;
            }
            _ => {}
        }
        self.next_client();
        None
    }
}
