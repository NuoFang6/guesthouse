// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Datagrams between a port of the guest and the process that started its net helper, over two pipes that only
//! those two have. No socket is open on this PC for them, so no other program can send any, and the helper needs
//! nothing that its container keeps it from.
//!
//! Each side drops what the other is too slow for, as a network would, so neither can hold the other up. The
//! helper may have been taken over, so what it says is checked here for its length and for whom it is.

use crate::fd::OwnedFd;
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::null;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::System::Pipes::CreatePipe;

/// What fits in one frame of a card with the usual MTU. The network that these come from has no larger ones.
pub(super) const MOST_DATA: usize = 1472;
/// Who it is from or for, the guest's port, and how long it is.
const HEADER: usize = 8;
/// About a burst of video, of 139 datagrams, for each of a few devices.
const MOST_WAITING: usize = 1024;
/// As much as that takes.
const PIPE_BYTES: u32 = 1 << 20;
/// More than the devices that a relay takes at once.
pub(super) const MOST_FLOWS: usize = 32;
/// Written at once when more than one waits.
const BATCH: usize = 64 * 1024;

/// A datagram for the guest's port, or one from there. Port 0 says that its flow is over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Datagram {
    pub(super) flow: u32,
    pub(super) port: u16,
    pub(super) data: Vec<u8>,
}

impl Datagram {
    fn append_to(&self, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&self.flow.to_le_bytes());
        bytes.extend_from_slice(&self.port.to_le_bytes());
        // Nobody makes one that is longer than `MOST_DATA`.
        bytes.extend_from_slice(&(self.data.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&self.data);
    }

    fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut header = [0u8; HEADER];
        from.read_exact(&mut header)?;
        let [a, b, c, d, port_low, port_high, len_low, len_high] = header;
        let len = usize::from(u16::from_le_bytes([len_low, len_high]));
        if len > MOST_DATA {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "a datagram that is too long"));
        }
        let mut data = vec![0u8; len];
        from.read_exact(&mut data)?;
        Ok(Self {
            flow: u32::from_le_bytes([a, b, c, d]),
            port: u16::from_le_bytes([port_low, port_high]),
            data,
        })
    }
}

/// A pipe that holds more than the few datagrams that the usual one does.
pub(super) fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: both are writable. Without attributes no child inherits them.
    if unsafe { CreatePipe(&raw mut read, &raw mut write, null(), PIPE_BYTES) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: two new handles that nothing else owns.
    Ok(unsafe { (OwnedHandle::from_raw_handle(read.cast()), OwnedHandle::from_raw_handle(write.cast())) })
}

/// Writes what comes until nobody can send any more, or nobody reads.
fn write_all_that_comes(from: &Receiver<Datagram>, mut to: File) {
    let mut bytes = Vec::with_capacity(BATCH + HEADER + MOST_DATA);
    while let Ok(first) = from.recv() {
        bytes.clear();
        first.append_to(&mut bytes);
        while bytes.len() < BATCH
            && let Ok(next) = from.try_recv()
        {
            next.append_to(&mut bytes);
        }
        if to.write_all(&bytes).is_err() {
            return;
        }
    }
}

/// The helper's ends. `arrived` is called for each datagram that its engine can take.
pub(super) fn in_the_helper(
    from: OwnedFd,
    to: OwnedFd,
    arrived: impl Fn() + Send + 'static,
) -> io::Result<(Receiver<Datagram>, SyncSender<Datagram>)> {
    let (OwnedFd::Handle(from), OwnedFd::Handle(to)) = (from, to) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let (incoming, for_guest) = sync_channel(MOST_WAITING);
    let (from_guest, outgoing) = sync_channel(MOST_WAITING);
    thread::Builder::new().name("net-datagrams-in".to_owned()).spawn(move || {
        let mut from = io::BufReader::with_capacity(BATCH, File::from(from));
        while let Ok(datagram) = Datagram::read(&mut from) {
            if incoming.send(datagram).is_err() {
                return;
            }
            arrived();
        }
    })?;
    thread::Builder::new()
        .name("net-datagrams-out".to_owned())
        .spawn(move || write_all_that_comes(&outgoing, File::from(to)))?;
    Ok((for_guest, from_guest))
}

/// Who waits for the guest's answers, by flow. None can be added once the helper has gone.
#[derive(Default)]
struct Flows {
    last: u32,
    open: HashMap<u32, SyncSender<Vec<u8>>>,
    over: bool,
}

struct Line {
    to_helper: SyncSender<Datagram>,
    flows: Arc<Mutex<Flows>>,
}

fn locked(flows: &Mutex<Flows>) -> MutexGuard<'_, Flows> {
    // Each change is whole before anything can panic.
    flows.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The way to the guest's UDP ports for the process that started the net helper, for as long as that runs. Two of
/// these are equal if they lead to the same helper.
#[derive(Clone)]
pub struct GuestDatagrams(Arc<Line>);

impl GuestDatagrams {
    pub(super) fn over(from: OwnedHandle, to: OwnedHandle) -> io::Result<Self> {
        let (to_helper, outgoing) = sync_channel(MOST_WAITING);
        let flows = Arc::new(Mutex::new(Flows::default()));
        // Both end with the helper at the latest, as its ends of the pipes go with it.
        thread::Builder::new()
            .name("guest-datagrams-out".to_owned())
            .spawn(move || write_all_that_comes(&outgoing, File::from(to)))?;
        let of = Arc::clone(&flows);
        thread::Builder::new().name("guest-datagrams-in".to_owned()).spawn(move || {
            let mut from = io::BufReader::with_capacity(BATCH, File::from(from));
            while let Ok(Datagram { flow, data, .. }) = Datagram::read(&mut from) {
                if let Some(waiting) = locked(&of).open.get(&flow) {
                    let _ = waiting.try_send(data);
                }
            }
            let mut flows = locked(&of);
            flows.over = true;
            flows.open.clear();
        })?;
        Ok(Self(Arc::new(Line { to_helper, flows })))
    }

    /// Opens a flow to a UDP port of the guest. The guest sees each as a port of its own at its gateway, and what
    /// it sends back there comes only to this one.
    pub fn open(&self, guest_port: u16) -> io::Result<GuestFlow> {
        if guest_port == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the guest has no port 0"));
        }
        let (answers, heard) = sync_channel(MOST_WAITING);
        let mut flows = locked(&self.0.flows);
        if flows.over {
            return Err(gone());
        }
        if flows.open.len() >= MOST_FLOWS {
            return Err(io::Error::other("too many lead to the guest already"));
        }
        flows.last = flows.last.wrapping_add(1);
        let flow = flows.last;
        flows.open.insert(flow, answers);
        drop(flows);
        Ok(GuestFlow { line: Arc::clone(&self.0), flow, guest_port, heard: Mutex::new(heard) })
    }
}

impl PartialEq for GuestDatagrams {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for GuestDatagrams {}

impl fmt::Debug for GuestDatagrams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestDatagrams").finish_non_exhaustive()
    }
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the guest's network has gone")
}

/// One who sends to a port of the guest, and gets its answers. The guest's network forgets it when it's dropped.
pub struct GuestFlow {
    line: Arc<Line>,
    flow: u32,
    guest_port: u16,
    heard: Mutex<Receiver<Vec<u8>>>,
}

impl GuestFlow {
    /// Sends a datagram, which is lost if the guest's network is behind with those before it.
    pub fn send(&self, data: &[u8]) -> io::Result<()> {
        if data.len() > MOST_DATA {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "too long for the guest's network"));
        }
        let datagram = Datagram { flow: self.flow, port: self.guest_port, data: data.to_vec() };
        match self.line.to_helper.try_send(datagram) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(io::Error::from(io::ErrorKind::WouldBlock)),
            Err(TrySendError::Disconnected(_)) => Err(gone()),
        }
    }

    /// The guest's next datagram, or [`io::ErrorKind::TimedOut`] if none comes in this time.
    pub fn recv(&self, patience: Duration) -> io::Result<Vec<u8>> {
        let heard = self.heard.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        heard.recv_timeout(patience).map_err(|error| match error {
            RecvTimeoutError::Timeout => io::Error::from(io::ErrorKind::TimedOut),
            RecvTimeoutError::Disconnected => gone(),
        })
    }
}

impl Drop for GuestFlow {
    fn drop(&mut self) {
        locked(&self.line.flows).open.remove(&self.flow);
        // Where this one is lost, the helper forgets the flow after a minute without a datagram.
        let _ = self.line.to_helper.try_send(Datagram { flow: self.flow, port: 0, data: Vec::new() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const PATIENCE: Duration = Duration::from_secs(10);

    fn datagram(flow: u32, port: u16, data: &[u8]) -> Datagram {
        Datagram { flow, port, data: data.to_vec() }
    }

    /// The two pipes, with the helper's ends as files: where it reads, and where it writes.
    fn line() -> (GuestDatagrams, File, File) {
        let ((its_from, to), (from, its_to)) = (pipe().unwrap(), pipe().unwrap());
        (GuestDatagrams::over(from, to).unwrap(), its_from.into(), its_to.into())
    }

    fn say(to: &mut File, datagram: &Datagram) {
        let mut bytes = Vec::new();
        datagram.append_to(&mut bytes);
        to.write_all(&bytes).unwrap();
    }

    #[test]
    fn each_flow_gets_the_answers_that_are_for_it() {
        let (guest, mut from, mut to) = line();
        let (one, two) = (guest.open(7791).unwrap(), guest.open(7791).unwrap());
        one.send(b"one").unwrap();
        two.send(b"").unwrap();
        assert_eq!(Datagram::read(&mut from).unwrap(), datagram(1, 7791, b"one"));
        assert_eq!(Datagram::read(&mut from).unwrap(), datagram(2, 7791, b""));
        for said in
            [datagram(9, 7791, b"nobody's"), datagram(2, 7791, b"second"), datagram(1, 7791, b"first")]
        {
            say(&mut to, &said);
        }
        assert_eq!(one.recv(PATIENCE).unwrap(), b"first");
        assert_eq!(two.recv(PATIENCE).unwrap(), b"second");
        let nothing = one.recv(Duration::from_millis(20)).unwrap_err();
        assert_eq!(nothing.kind(), io::ErrorKind::TimedOut);
        drop(one);
        assert_eq!(Datagram::read(&mut from).unwrap(), datagram(1, 0, b""));
        assert_eq!(guest.open(7791).unwrap().flow, 3, "a late answer can't come to another");
    }

    #[test]
    fn a_helper_that_never_reads_holds_nobody_up() {
        let (guest, from, _to) = line();
        let flow = guest.open(7791).unwrap();
        let started = Instant::now();
        let lost = (0..20_000).filter(|_| flow.send(&[7; MOST_DATA]).is_err()).count();
        assert!(lost > 0 && started.elapsed() < PATIENCE, "{lost} in {:?}", started.elapsed());
        drop((flow, guest));
        drop(from);
    }

    #[test]
    fn a_helper_that_says_too_much_or_goes_ends_every_flow() {
        let (guest, _from, mut to) = line();
        let flow = guest.open(7791).unwrap();
        // More than its queue holds, which is lost, and then one that no datagram can be.
        for _ in 0..2 * MOST_WAITING {
            say(&mut to, &datagram(1, 7791, b"much"));
        }
        to.write_all(&[1, 0, 0, 0, 0, 0, 0xff, 0xff]).unwrap();
        let mut heard = 0;
        let end = loop {
            match flow.recv(PATIENCE) {
                Ok(_) => heard += 1,
                Err(error) => break error,
            }
        };
        assert_eq!(end.kind(), io::ErrorKind::BrokenPipe);
        assert!(heard >= MOST_WAITING, "{heard}");
        assert_eq!(guest.open(7791).err().unwrap().kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn there_are_only_so_many_flows_and_none_to_port_0() {
        let (guest, _from, _to) = line();
        assert!(guest.open(0).is_err());
        let mut open: Vec<_> = (0..MOST_FLOWS).map(|_| guest.open(1).unwrap()).collect();
        assert!(guest.open(1).is_err());
        open.pop();
        let flow = guest.open(1).unwrap();
        assert!(flow.send(&[0; MOST_DATA + 1]).is_err());
        let (another, ..) = line();
        assert!(guest == guest.clone() && guest != another);
    }
}
