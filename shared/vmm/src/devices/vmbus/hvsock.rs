// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Hyper-V sockets that lead to a program on this PC, which serves the folders that are shared with the guest
//! (`windows/folders`). The guest connects to one port, as to Hyper-V's own server for that, and each connection has
//! a pair of pipes to the program for as long as it lasts.
//!
//! What goes through is bytes, and nothing here looks at them. The VMM opens no file of the user's, and the program
//! has no other way to the guest.

use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;

use guesthouse_folders::link::{self, Kind};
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

/// One end for a guest's connections, one at a time.
pub struct HvSocket {
    service: VmbusGuid,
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
    /// Which one it is since the machine's start.
    number: u32,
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
        let shared = Arc::<Shared>::default();
        shared.lock().serves = true;
        Arc::new(Self { service, shared, ends: Mutex::new(Some(ends)) })
    }

    /// Starts its two threads. This is to be before the guest starts, and only once.
    pub fn start(&self, bridge: &Arc<VmbusBridge>) -> io::Result<()> {
        let ends = self.ends.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Ends { from, to } = ends.ok_or_else(|| io::Error::other("it was started before"))?;
        let (shared, bus) = (Arc::clone(&self.shared), Arc::downgrade(bridge));
        thread::Builder::new().name("hvsock-out".into()).spawn(move || {
            // Both ways of a connection end together, and so do those of the pipes.
            let _ = from_guest(&shared, &bus, &to);
            give_up(&shared, &bus);
        })?;
        let (shared, bus) = (Arc::clone(&self.shared), Arc::downgrade(bridge));
        thread::Builder::new().name("hvsock-in".into()).spawn(move || {
            let _ = to_guest(&shared, &bus, &from);
            give_up(&shared, &bus);
        })?;
        Ok(())
    }
}

/// The program is gone, or this end of it. The guest's next connection is refused.
fn give_up(shared: &Shared, bus: &Weak<VmbusBridge>) {
    let channel = shared.lock().channel.clone();
    shared.change(|state| state.serves = false);
    hang_up(bus, channel);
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
fn to_guest(shared: &Shared, bus: &Weak<VmbusBridge>, from: &io::PipeReader) -> io::Result<()> {
    let mut data = Vec::new();
    while let Some(frame) = link::read(from, &mut data)? {
        let channel = {
            let state = shared.lock();
            state.channel.clone().filter(|_| state.number == frame.connection)
        };
        let Some(channel) = channel else { continue };
        match frame.kind {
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
        if !self.shared.lock().serves {
            return Err(VmmError::NoDevice);
        }
        self.shared.change(|state| {
            state.channel = Some(channel);
            state.number = state.number.wrapping_add(1).max(1);
            (state.written, state.read) = (false, false);
        });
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
        self.shared.lock().serves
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
