// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Level-triggered readiness with independent read and write tags for each socket, as on the other hosts,
//! and for a few events beside them.
//!
//! Windows waits for at most 64 objects, so all sockets share one event, which Winsock sets when one of them
//! may have become ready. Which one that was is asked of all of them in one call that doesn't wait. The event
//! only ends the sleep, and what is ready is always what that call says.

use crate::fd::RawFd;
use crate::shm::{drain_doorbell_fd, new_event};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
use windows_sys::Win32::Networking::WinSock::{
    FD_ACCEPT, FD_CLOSE, FD_CONNECT, FD_READ, FD_WRITE, POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, POLLWRNORM,
    SOCKET, SOCKET_ERROR, WSAEventSelect, WSAGetLastError, WSAPOLLFD, WSAPoll,
};
use windows_sys::Win32::System::Threading::{INFINITE, WaitForMultipleObjects, WaitForSingleObject};

/// What `WaitForMultipleObjects` takes, less the sockets' event.
const MOST_EVENTS: usize = 63;

#[derive(Clone, Copy, Default)]
pub(crate) struct Event {
    pub(crate) tag: usize,
    pub(crate) writable: bool,
}

#[derive(Clone, Copy)]
struct Interests {
    socket: SOCKET,
    read: Option<usize>,
    write: Option<usize>,
}

#[derive(Default)]
struct Watched {
    sockets: Vec<Interests>,
    /// Where in `sockets` each one is.
    index: HashMap<SOCKET, usize>,
    /// The handle of each event, and its tag.
    events: Vec<(isize, usize)>,
    /// The socket that is looked at first, so that with more ready ones than fit none is left out for good.
    first: usize,
    /// Kept for its memory. The second number is the place in `sockets`.
    polled: Vec<WSAPOLLFD>,
    places: Vec<usize>,
}

pub(crate) struct Poller {
    news: OwnedHandle,
    watched: RefCell<Watched>,
}

fn last_socket_error() -> io::Error {
    // SAFETY: it only reads this thread's last error.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

/// Milliseconds, rounded up so that a short wait isn't a busy one.
fn timeout_ms(timeout: Option<Duration>) -> u32 {
    match timeout {
        None => INFINITE,
        Some(d) => d.as_nanos().div_ceil(1_000_000).min(u128::from(INFINITE - 1)) as u32,
    }
}

impl Poller {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self { news: new_event()?, watched: RefCell::default() })
    }

    /// Has Winsock set the shared event for `events` of the socket. It also makes the socket non-blocking.
    fn associate(&self, socket: SOCKET, events: u32) -> io::Result<()> {
        let event = if events == 0 { 0 } else { self.news.as_raw_handle() as isize };
        // SAFETY: no memory is passed, the event is ours, and Winsock checks the socket.
        if unsafe { WSAEventSelect(socket, event, events as i32) } == SOCKET_ERROR {
            return Err(last_socket_error());
        }
        Ok(())
    }

    fn change(&self, socket: SOCKET, write: bool, tag: Option<usize>) -> io::Result<()> {
        let mut watched = self.watched.borrow_mut();
        let at = match watched.index.get(&socket) {
            Some(&at) => at,
            None if tag.is_none() => return Ok(()),
            None => {
                self.associate(socket, FD_READ | FD_WRITE | FD_ACCEPT | FD_CONNECT | FD_CLOSE)?;
                let at = watched.sockets.len();
                watched.sockets.push(Interests { socket, read: None, write: None });
                watched.index.insert(socket, at);
                at
            }
        };
        let interests = &mut watched.sockets[at];
        *if write { &mut interests.write } else { &mut interests.read } = tag;
        Ok(())
    }

    fn forget_if_unused(&self, socket: SOCKET) {
        let mut watched = self.watched.borrow_mut();
        let Some(&at) = watched.index.get(&socket) else { return };
        if watched.sockets[at].read.is_some() || watched.sockets[at].write.is_some() {
            return;
        }
        watched.index.remove(&socket);
        watched.sockets.swap_remove(at);
        if let Some(moved) = watched.sockets.get(at).map(|moved| moved.socket) {
            watched.index.insert(moved, at);
        }
        let _ = self.associate(socket, 0);
    }

    pub(crate) fn add_read(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        let handle = match fd {
            RawFd::Socket(socket) => return self.change(socket, false, Some(tag)),
            RawFd::Handle(handle) => handle,
        };
        let events = &mut self.watched.borrow_mut().events;
        if let Some(known) = events.iter_mut().find(|(known, _)| *known == handle) {
            known.1 = tag;
        } else if events.len() == MOST_EVENTS {
            return Err(io::Error::other("one poller can't wait on more than 63 events"));
        } else {
            events.push((handle, tag));
        }
        Ok(())
    }

    /// The socket stays known, as this is for one that will be read again soon.
    pub(crate) fn disable_read(&self, fd: RawFd, _tag: usize) {
        if let RawFd::Socket(socket) = fd {
            let _ = self.change(socket, false, None);
        }
    }

    /// To be called before what `fd` names is closed, as Windows may give its number to another one.
    pub(crate) fn delete_read(&self, fd: RawFd) {
        match fd {
            RawFd::Socket(socket) => {
                let _ = self.change(socket, false, None);
                self.forget_if_unused(socket);
            }
            RawFd::Handle(handle) => self.watched.borrow_mut().events.retain(|(known, _)| *known != handle),
        }
    }

    pub(crate) fn add_write(&self, fd: RawFd, tag: usize) -> io::Result<()> {
        match fd {
            RawFd::Socket(socket) => self.change(socket, true, Some(tag)),
            RawFd::Handle(_) => Err(io::Error::from(io::ErrorKind::InvalidInput)),
        }
    }

    pub(crate) fn delete_write(&self, fd: RawFd) {
        if let RawFd::Socket(socket) = fd {
            let _ = self.change(socket, true, None);
            self.forget_if_unused(socket);
        }
    }

    /// Waits for events up to `timeout` (`None` = sleep until there is one).
    pub(crate) fn wait<const N: usize>(
        &self,
        out: &mut [Event; N],
        timeout: Option<Duration>,
    ) -> io::Result<usize> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut watched = self.watched.borrow_mut();
        loop {
            // Taken back before the look: what comes after that ends the wait below.
            drain_doorbell_fd(RawFd::Handle(self.news.as_raw_handle() as isize));
            let count = watched.look(out)?;
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if count > 0 || left == Some(Duration::ZERO) {
                return Ok(count);
            }
            let mut handles = [std::ptr::null_mut(); MOST_EVENTS + 1];
            handles[0] = self.news.as_raw_handle().cast();
            for (slot, (handle, _)) in handles[1..].iter_mut().zip(&watched.events) {
                *slot = *handle as HANDLE;
            }
            let used = 1 + watched.events.len();
            // SAFETY: the first `used` of the handles are set, which are at most 64.
            let ended = unsafe { WaitForMultipleObjects(used as u32, handles.as_ptr(), 0, timeout_ms(left)) };
            if ended == WAIT_FAILED {
                return Err(io::Error::last_os_error());
            }
        }
    }
}

impl Watched {
    /// What is ready now, without a wait.
    fn look(&mut self, out: &mut [Event]) -> io::Result<usize> {
        let mut count = 0;
        for (handle, tag) in self.events.iter().take(out.len()) {
            // SAFETY: no memory is passed, and Windows checks the handle.
            if unsafe { WaitForSingleObject(*handle as HANDLE, 0) } == WAIT_OBJECT_0 {
                out[count] = Event { tag: *tag, writable: false };
                count += 1;
            }
        }

        self.polled.clear();
        self.places.clear();
        let all = self.sockets.len();
        for place in (0..all).map(|n| (self.first + n) % all) {
            let Interests { socket, read, write } = self.sockets[place];
            let events =
                if read.is_some() { POLLRDNORM } else { 0 } | if write.is_some() { POLLWRNORM } else { 0 };
            if events != 0 {
                self.polled.push(WSAPOLLFD { fd: socket, events, revents: 0 });
                self.places.push(place);
            }
        }
        if self.polled.is_empty() {
            return Ok(count);
        }
        // SAFETY: `polled` is writable for the number of entries given.
        let ready = unsafe { WSAPoll(self.polled.as_mut_ptr(), self.polled.len() as u32, 0) };
        if ready == SOCKET_ERROR {
            return Err(last_socket_error());
        }
        if ready == 0 {
            return Ok(count);
        }
        for (polled, &place) in self.polled.iter().zip(&self.places) {
            if polled.revents == 0 || polled.revents & POLLNVAL != 0 {
                continue;
            }
            if count + 2 > out.len() {
                self.first = place;
                break;
            }
            let Interests { read, write, .. } = self.sockets[place];
            if let Some(tag) = read
                && polled.revents & (POLLRDNORM | POLLHUP | POLLERR) != 0
            {
                out[count] = Event { tag, writable: false };
                count += 1;
            }
            // `POLLHUP` alone may be a peer that has only stopped sending, to which there is no room to
            // write yet.
            if let Some(tag) = write
                && polled.revents & (POLLWRNORM | POLLERR) != 0
            {
                out[count] = Event { tag, writable: true };
                count += 1;
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fd::{AsRawFd, OwnedFd};
    use crate::shm::kick_doorbell_fd;
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::os::windows::io::AsRawSocket;
    use std::thread;

    const SOON: Option<Duration> = Some(Duration::from_secs(10));
    const NOW: Option<Duration> = Some(Duration::ZERO);

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let near = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        near.set_nonblocking(true).unwrap();
        (near, listener.accept().unwrap().0)
    }

    fn fd(socket: &impl AsRawSocket) -> RawFd {
        RawFd::Socket(socket.as_raw_socket() as SOCKET)
    }

    /// Each event's tag, and whether it is about writing.
    fn wait(poller: &Poller, timeout: Option<Duration>) -> Vec<(usize, bool)> {
        let mut events = [Event::default(); 64];
        let count = poller.wait(&mut events, timeout).unwrap();
        events[..count].iter().map(|event| (event.tag, event.writable)).collect()
    }

    /// Writes until the peer's and this side's buffers are full.
    fn fill(socket: &mut TcpStream) -> usize {
        let mut sent = 0;
        let mut full = 0;
        // Windows moves data on for a moment after it first said that there is no room.
        while full < 5 {
            match socket.write(&[7; 65_536]) {
                Ok(count) => (sent, full) = (sent + count, 0),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    full += 1;
                    thread::sleep(Duration::from_millis(20));
                }
                Err(err) => panic!("{err}"),
            }
        }
        sent
    }

    #[test]
    fn a_wait_is_never_shorter_than_asked_for() {
        assert_eq!(timeout_ms(None), INFINITE);
        assert_eq!(timeout_ms(Some(Duration::ZERO)), 0);
        assert_eq!(timeout_ms(Some(Duration::from_nanos(1))), 1);
        assert_eq!(timeout_ms(Some(Duration::from_millis(12))), 12);
        assert_eq!(timeout_ms(Some(Duration::MAX)), INFINITE - 1);
        let started = Instant::now();
        assert!(wait(&Poller::new().unwrap(), Some(Duration::from_millis(30))).is_empty());
        assert!(started.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn read_and_write_tags_survive_flow_control() {
        let poller = Poller::new().unwrap();
        let (socket, mut peer) = pair();
        let fd = fd(&socket);
        poller.add_read(fd, 5).unwrap();
        assert!(wait(&poller, NOW).is_empty());
        poller.add_write(fd, 6).unwrap();
        assert_eq!(wait(&poller, SOON), [(6, true)]);
        peer.write_all(b"message").unwrap();
        while wait(&poller, SOON) != [(5, false), (6, true)] {}
        poller.disable_read(fd, 5);
        assert_eq!(wait(&poller, NOW), [(6, true)]);
        // It was there before anyone asked again, and has to be told of all the same.
        poller.add_read(fd, 7).unwrap();
        poller.delete_write(fd);
        assert_eq!(wait(&poller, SOON), [(7, false)]);
        assert_eq!(wait(&poller, SOON), [(7, false)], "until it is read");
        (&socket).read_exact(&mut [0; 7]).unwrap();
        assert!(wait(&poller, NOW).is_empty());
        poller.delete_read(fd);
        peer.write_all(b"more").unwrap();
        assert!(wait(&poller, Some(Duration::from_millis(50))).is_empty());
        assert!(poller.watched.borrow().sockets.is_empty());
    }

    #[test]
    fn what_comes_during_a_wait_ends_it() {
        let poller = Poller::new().unwrap();
        let (socket, mut peer) = pair();
        let event = OwnedFd::Handle(new_event().unwrap());
        poller.add_read(fd(&socket), 1).unwrap();
        poller.add_read(event.as_raw_fd(), 2).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(50));
                peer.write_all(b"x").unwrap();
            });
            assert_eq!(wait(&poller, SOON), [(1, false)]);
        });
        (&socket).read_exact(&mut [0; 1]).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(50));
                kick_doorbell_fd(event.as_raw_fd());
            });
            assert_eq!(wait(&poller, SOON), [(2, false)]);
        });
        assert_eq!(wait(&poller, NOW), [(2, false)], "until it is drained");
        assert!(drain_doorbell_fd(event.as_raw_fd()));
        assert!(wait(&poller, NOW).is_empty());
    }

    #[test]
    fn a_full_socket_waits_quietly_for_room_also_after_the_peer_stopped_sending() {
        let poller = Poller::new().unwrap();
        let (mut socket, mut peer) = pair();
        poller.add_write(fd(&socket), 3).unwrap();
        let sent = fill(&mut socket);
        assert!(wait(&poller, NOW).is_empty());
        peer.shutdown(Shutdown::Write).unwrap();
        assert!(wait(&poller, Some(Duration::from_millis(100))).is_empty(), "there is no room yet");
        thread::scope(|scope| {
            scope.spawn(|| peer.read_exact(&mut vec![0; sent]).unwrap());
            assert_eq!(wait(&poller, SOON), [(3, true)]);
        });
    }

    #[test]
    fn a_connection_that_is_refused_or_reset_is_told_of() {
        let poller = Poller::new().unwrap();
        let (mut socket, peer) = pair();
        poller.add_write(fd(&socket), 3).unwrap();
        fill(&mut socket);
        assert!(wait(&poller, NOW).is_empty());
        // Closing it with data nobody read is a reset.
        drop(peer);
        assert_eq!(wait(&poller, SOON), [(3, true)]);
        poller.delete_write(fd(&socket));

        // Taken by a listener that has gone, so that nobody else is likely to have it.
        let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let target = crate::net::test_tcp_client(port).unwrap();
        poller.add_write(target.as_raw_fd(), 4).unwrap();
        assert_eq!(wait(&poller, SOON), [(4, true)]);
    }

    #[test]
    fn many_ready_sockets_all_get_their_turn_and_only_63_events_fit() {
        let poller = Poller::new().unwrap();
        let mut pairs: Vec<_> = (0..100).map(|_| pair()).collect();
        for (tag, (near, far)) in pairs.iter_mut().enumerate() {
            poller.add_read(fd(near), tag).unwrap();
            far.write_all(b"x").unwrap();
        }
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..200 {
            seen.extend(wait(&poller, SOON).into_iter().map(|(tag, _)| tag));
        }
        assert_eq!(seen.len(), pairs.len());

        let events: Vec<_> = (0..64).map(|_| OwnedFd::Handle(new_event().unwrap())).collect();
        for event in &events[..63] {
            poller.add_read(event.as_raw_fd(), 1000).unwrap();
        }
        assert!(poller.add_read(events[63].as_raw_fd(), 1000).is_err());
        poller.delete_read(events[0].as_raw_fd());
        poller.add_read(events[63].as_raw_fd(), 1000).unwrap();
        for (near, _) in &pairs {
            poller.delete_read(fd(near));
        }
        kick_doorbell_fd(events[63].as_raw_fd());
        assert_eq!(wait(&poller, SOON), [(1000, false)]);
    }
}
