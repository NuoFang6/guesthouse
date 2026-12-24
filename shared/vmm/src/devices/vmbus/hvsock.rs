// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Hyper-V sockets that lead to a program on this PC, which serves the folders that are shared with the guest
//! (`windows/folders`). The guest connects to one port, as to Hyper-V's own server for that, and each connection has
//! a pair of pipes to the program for as long as it lasts.
//!
//! It also works the other way round, for a program that calls the guest: it says when it wants a connection to the
//! port that the socket is for, and by which number, and hears that number again once the guest has taken it.
//!
//! What goes through is bytes, and nothing here looks at them. The VMM opens no file of the user's, and the program
//! has no other way to the guest.

use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread;

use guesthouse_folders::link::{self, Frame, Kind};
use guesthouse_folders::windows::Ends;

use super::{
    VmbusBridge, VmbusChannelConfig, VmbusChannelHandle, VmbusDevice, VmbusGuid, VmbusPacket, VmbusPacketKind,
};
use crate::error::VmmError;

/// A packet has the type of its data and the length before it. There is one type for a guest.
const HEADER: usize = 8;
const BYTES: u32 = 1;
/// The most that Linux takes in one packet.
const MOST: usize = 16 << 10;

/// The service of `port`, by the scheme that Linux's sockets and Windows' own both go by.
pub fn service_of(port: u32) -> VmbusGuid {
    VmbusGuid::from_fields(port, 0xfacb, 0x11e6, [0xbd, 0x58, 0x64, 0x00, 0x6a, 0x79, 0x86, 0xd3])
}

/// Who asks for a socket's connections.
enum Asks {
    Guest,
    /// The program, on the channel with this number, which the bus gives it.
    Program(OnceLock<u32>),
}

/// One end for connections with the guest, one at a time.
pub struct HvSocket {
    service: VmbusGuid,
    asks: Asks,
    shared: Arc<Shared>,
    /// The program's pipes, until the threads have them.
    ends: Mutex<Option<Ends>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// The connection there is now.
    channel: Option<VmbusChannelHandle>,
    /// Which one it is since the machine's start, or the program's own number for it.
    number: u32,
    /// The connection that the program wants, until the guest has taken it.
    wanted: Option<u32>,
    /// The guest has written or read something since each of the two threads last looked.
    written: bool,
    read: bool,
    /// The program is there and serves this end.
    serves: bool,
    /// The machine is gone.
    over: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.lock());
        self.changed.notify_all();
    }

    fn wait<'a>(
        &self,
        state: MutexGuard<'a, State>,
        until: impl Fn(&State) -> bool,
    ) -> MutexGuard<'a, State> {
        self.changed.wait_while(state, |state| !until(state)).unwrap_or_else(PoisonError::into_inner)
    }

    /// The first connection after the one with the number `last`, or none once there comes no more.
    fn next(&self, last: u32) -> Option<(VmbusChannelHandle, u32)> {
        let is_next = |state: &State| state.channel.is_some() && state.number != last;
        let state = self.wait(self.lock(), |state| is_next(state) || state.over || !state.serves);
        let goes_on = state.serves && !state.over;
        state.channel.clone().filter(|_| goes_on).map(|channel| (channel, state.number))
    }

    /// Waits until the guest has done what `flag` says, and says whether its connection is still this one.
    fn wait_for(&self, number: u32, flag: fn(&mut State) -> &mut bool) -> bool {
        let is_this = |state: &State| state.channel.is_some() && state.number == number && !state.over;
        let mut state = self.lock();
        while is_this(&state) && !*flag(&mut state) {
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        *flag(&mut state) = false;
        is_this(&state)
    }
}

impl HvSocket {
    /// An end for `service`, which the program with the other ends of these pipes serves.
    pub fn new(service: VmbusGuid, ends: Ends) -> Arc<Self> {
        Self::with(service, ends, Asks::Guest)
    }

    /// An end for a program that calls the guest at `service`. It has to be told its channel before it starts.
    pub fn calling(service: VmbusGuid, ends: Ends) -> Arc<Self> {
        Self::with(service, ends, Asks::Program(OnceLock::new()))
    }

    fn with(service: VmbusGuid, ends: Ends, asks: Asks) -> Arc<Self> {
        let shared = Arc::<Shared>::default();
        shared.lock().serves = true;
        Arc::new(Self { service, asks, shared, ends: Mutex::new(Some(ends)) })
    }

    /// The channel that the bus gave it, for one that calls the guest.
    pub fn is_on(&self, relid: u32) {
        if let Asks::Program(channel) = &self.asks {
            let _ = channel.set(relid);
        }
    }

    /// Starts its two threads. This is to be before the guest starts, and only once.
    pub fn start(&self, bridge: &Arc<VmbusBridge>) -> io::Result<()> {
        let ends = self.ends.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Ends { from, to } = ends.ok_or_else(|| io::Error::other("it was started before"))?;
        let calls_on = match &self.asks {
            Asks::Guest => None,
            Asks::Program(channel) => {
                Some(*channel.get().ok_or_else(|| io::Error::other("it has no channel to call on"))?)
            }
        };
        let (shared, bus) = (Arc::clone(&self.shared), Arc::downgrade(bridge));
        thread::Builder::new().name("hvsock-out".into()).spawn(move || {
            // Both ways of a connection end together, and so do those of the pipes.
            let _ = from_guest(&shared, &bus, &to);
            give_up(&shared, &bus, calls_on);
        })?;
        let (shared, bus) = (Arc::clone(&self.shared), Arc::downgrade(bridge));
        thread::Builder::new().name("hvsock-in".into()).spawn(move || {
            let _ = to_guest(&shared, &bus, &from, calls_on);
            give_up(&shared, &bus, calls_on);
        })?;
        Ok(())
    }
}

/// The program is gone, or this end of it. The guest's next connection is refused, and a call that it hasn't taken yet
/// is taken back.
fn give_up(shared: &Shared, bus: &Weak<VmbusBridge>, calls_on: Option<u32>) {
    let channel = shared.lock().channel.clone();
    shared.change(|state| {
        state.serves = false;
        state.wanted = None;
    });
    match (calls_on, bus.upgrade()) {
        (Some(relid), Some(bus)) => bus.end_call(relid),
        _ => hang_up(bus, channel),
    }
}

/// The state must not be locked, as [`HvSocket::on_close`] wants it.
fn hang_up(bus: &Weak<VmbusBridge>, channel: Option<VmbusChannelHandle>) {
    if let (Some(bus), Some(channel)) = (bus.upgrade(), channel) {
        bus.hang_up(&channel);
    }
}

/// The bytes in a packet of the guest's. None are its last word.
fn bytes_in(packet: &VmbusPacket) -> Option<&[u8]> {
    if packet.kind != VmbusPacketKind::Inband {
        return None;
    }
    let (header, data) = packet.payload.split_first_chunk::<HEADER>()?;
    let word = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    // Its length is rounded up in the ring.
    if word(0) == BYTES { data.get(..word(4) as usize) } else { None }
}

fn packet_of(data: &[u8]) -> Vec<u8> {
    [&BYTES.to_le_bytes(), &(data.len() as u32).to_le_bytes(), data].concat()
}

/// One connection after another, passes on what the guest writes.
fn from_guest(shared: &Shared, bus: &Weak<VmbusBridge>, to: &io::PipeWriter) -> io::Result<()> {
    let mut last = 0;
    while let Some((channel, number)) = shared.next(last) {
        last = number;
        link::write(to, Kind::Open, number, &[])?;
        'connection: loop {
            // The ring is no longer there once it's closed, and what isn't as it should be ends it as well.
            while let Ok(Some(packet)) = channel.try_recv_packet() {
                match bytes_in(&packet) {
                    None | Some([]) => break 'connection,
                    Some(data) => {
                        data.chunks(link::MOST)
                            .try_for_each(|part| link::write(to, Kind::Data, number, part))?;
                    }
                }
            }
            if !channel.is_open() || !shared.wait_for(number, |state| &mut state.written) {
                break;
            }
        }
        link::write(to, Kind::Close, number, &[])?;
        // Linux waits for this before the socket is gone.
        hang_up(bus, Some(channel));
    }
    Ok(())
}

/// Passes on what the program answers. It reads on whatever becomes of the connection, so that the program never
/// waits for one that is over.
fn to_guest(
    shared: &Shared,
    bus: &Weak<VmbusBridge>,
    from: &io::PipeReader,
    calls_on: Option<u32>,
) -> io::Result<()> {
    let mut data = Vec::new();
    while let Some(frame) = link::read(from, &mut data)? {
        let channel = {
            let state = shared.lock();
            state.channel.clone().filter(|_| state.number == frame.connection)
        };
        let Some(channel) = channel else {
            if let Some(relid) = calls_on {
                call(shared, bus, relid, &frame);
            }
            continue;
        };
        match frame.kind {
            // Said again just as the guest took it.
            Kind::Open if calls_on.is_some() => {}
            Kind::Data => {
                if !send(shared, &channel, frame.connection, &data) {
                    hang_up(bus, Some(channel));
                }
            }
            Kind::Close | Kind::Open => {
                // With the word that there comes nothing more, for a guest that reads on.
                let _ = channel.send_inband(&packet_of(&[]), 0, false);
                hang_up(bus, Some(channel));
            }
        }
    }
    Ok(())
}

/// What a program that calls the guest says while it isn't connected. It hears nothing of a call that the guest
/// can't be offered now or doesn't take. So it says it again while it waits, and ends it when it has waited for long
/// enough.
fn call(shared: &Shared, bus: &Weak<VmbusBridge>, relid: u32, frame: &Frame) {
    let Some(bus) = bus.upgrade() else { return };
    match frame.kind {
        Kind::Open => {
            let mut state = shared.lock();
            // It was there already, and may be over again.
            if state.number == frame.connection {
                return;
            }
            state.wanted = Some(frame.connection);
            drop(state);
            // No two that the guest has at a time are from the same place.
            bus.call(relid, service_of(relid << 16 | frame.connection & 0xffff));
        }
        Kind::Close => {
            // In one look, as the guest may be about to take it.
            let mut state = shared.lock();
            let was_wanted = state.wanted.take_if(|wanted| *wanted == frame.connection).is_some();
            let taken = state.channel.clone().filter(|_| state.number == frame.connection);
            drop(state);
            if was_wanted {
                bus.end_call(relid);
            } else if let Some(channel) = taken {
                bus.hang_up(&channel);
            }
        }
        Kind::Data => {}
    }
}

/// Puts `data` in the guest's ring as there is room, and says whether all of it got there.
fn send(shared: &Shared, channel: &VmbusChannelHandle, number: u32, data: &[u8]) -> bool {
    let mut most = MOST;
    let mut rest = data;
    while !rest.is_empty() {
        let part = &rest[..rest.len().min(most)];
        match channel.send_inband(&packet_of(part), 0, false) {
            Ok(true) => rest = &rest[part.len()..],
            // The guest signals when it has made as much room as this needs.
            Ok(false) => {
                if !shared.wait_for(number, |state| &mut state.read) {
                    return false;
                }
            }
            // A ring that never has room for so much, as the guest says how large it is.
            Err(_) if channel.is_open() && most > 1 => most /= 2,
            Err(_) => return false,
        }
    }
    true
}

impl VmbusDevice for HvSocket {
    fn name(&self) -> &'static str {
        "hvsock"
    }

    fn config(&self) -> VmbusChannelConfig {
        VmbusChannelConfig {
            class_id: self.service,
            instance_id: VmbusGuid::default(),
            channel_flags: 0,
            mmio_size_mb: 0,
            user_data: [0; 120],
            subchannel_count: 0,
            monitor_allocated: false,
        }
    }

    fn on_open(&self, channel: VmbusChannelHandle, _: &[u8; 120]) -> Result<(), VmmError> {
        let mut state = self.shared.lock();
        let number = match self.asks {
            Asks::Guest => Some(state.number.wrapping_add(1).max(1)),
            Asks::Program(_) => state.wanted.take(),
        };
        let number = number.filter(|_| state.serves).ok_or(VmmError::NoDevice)?;
        (state.channel, state.number) = (Some(channel), number);
        (state.written, state.read) = (false, false);
        drop(state);
        self.shared.changed.notify_all();
        Ok(())
    }

    fn on_close(&self) {
        self.shared.change(|state| state.channel = None);
    }

    fn on_notify(&self, _: &VmbusChannelHandle) {
        self.shared.change(|state| (state.written, state.read) = (true, true));
    }

    fn is_socket(&self) -> bool {
        true
    }

    fn is_ready(&self) -> bool {
        matches!(self.asks, Asks::Guest) && self.shared.lock().serves
    }
}

impl Drop for HvSocket {
    /// The one thread ends now, and with it the program's way in. The other ends when the program does so.
    fn drop(&mut self) {
        self.shared.change(|state| state.over = true);
    }
}

#[cfg(test)]
mod tests;
