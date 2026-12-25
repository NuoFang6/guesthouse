// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The two channels that the guest's graphics kernel talks over. Each has a thread that only reads: what a
//! message asks for is done by others, who answer whenever they are ready.

use std::collections::{HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use guesthouse_messages::notice::Notice;

use super::log::Log;
use crate::devices::gpupv_ids::{
    GPUPV_GLOBAL_CLASS_GUID, GPUPV_GLOBAL_INSTANCE_GUID, GPUPV_GLOBAL_MMIO_MB, GPUPV_VGPU_CLASS_GUID,
    GPUPV_VGPU_INSTANCE_GUID,
};
use crate::devices::vmbus::{
    VMBUS_CHANNEL_ENUMERATE_DEVICE_INTERFACE, VmbusChannelConfig, VmbusChannelHandle, VmbusDevice,
    VmbusPacketKind,
};
use crate::error::VmmError;

/// The guest wants an answer to this packet.
const NEED_COMP: u16 = 1;
/// How often a full ring is tried again. The guest doesn't say when it has read from one.
const RETRY: Duration = Duration::from_millis(2);
/// What may wait for room in the guest's ring before no more of its messages are read.
const MOST_WAITING: usize = 16 << 20;
/// Notices are nobody's answer, so nothing else holds them back. Past this they are lost.
const MOST_WITH_NOTICES: usize = 4 * MOST_WAITING;
/// Answers to what was asked before still come, and are about as long as that was. A guest that has more than all
/// of those waiting doesn't read, and past this it loses them too.
const MOST_WITH_ANSWERS: usize = 2 * MOST_WITH_NOTICES;
/// What a packet takes here beside its bytes.
const PACKET_COST: usize = 64;

struct Packet {
    kind: VmbusPacketKind,
    transaction: u64,
    payload: Vec<u8>,
    /// It wakes this event for an object that does so each time.
    wakes: Option<u64>,
}

#[derive(Default)]
struct Open {
    channel: Option<VmbusChannelHandle>,
    /// Which opening of the channel this is. An answer goes to the one that its message came by, or nowhere.
    number: u64,
    /// The guest's ring had no room for these yet.
    waiting: VecDeque<Packet>,
    waiting_bytes: usize,
    /// The events that those wake. To wake one twice before the guest looks is to wake it once.
    waking: HashSet<u64>,
    log: Arc<Log>,
}

impl Open {
    fn send(&mut self, packet: Packet) {
        if self.waiting.is_empty() && self.try_send(&packet) {
            return;
        }
        if self.waiting_bytes > MOST_WITH_ANSWERS {
            self.log.say_of_all("an answer is lost, as the guest doesn't read them");
            return;
        }
        self.waiting_bytes += packet.payload.len() + PACKET_COST;
        self.waking.extend(packet.wakes);
        self.waiting.push_back(packet);
    }

    /// Whether it needs no second try.
    fn try_send(&self, packet: &Packet) -> bool {
        let Some(channel) = &self.channel else { return true };
        match channel.send_packet(packet.kind, 0, packet.transaction, &packet.payload) {
            Ok(sent) => sent,
            Err(e) => {
                if channel.is_open() {
                    let bytes = packet.payload.len();
                    self.log.say_of_all(format_args!("{bytes} bytes can't go to the guest: {e}"));
                }
                true
            }
        }
    }

    fn send_waiting(&mut self) {
        while let Some(packet) = self.waiting.pop_front() {
            if !self.try_send(&packet) {
                self.waiting.push_front(packet);
                return;
            }
            self.waiting_bytes -= packet.payload.len() + PACKET_COST;
            if let Some(event) = packet.wakes {
                self.waking.remove(&event);
            }
        }
    }
}

#[derive(Default)]
struct Bell {
    rung: bool,
    stop: bool,
}

/// The way to the guest.
#[derive(Default)]
pub struct Line {
    open: Mutex<Open>,
    bell: Mutex<Bell>,
    ringing: Condvar,
}

impl Line {
    pub fn new(log: Arc<Log>) -> Self {
        Self { open: Mutex::new(Open { log, ..Open::default() }), ..Self::default() }
    }

    fn open(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bell(&self) -> MutexGuard<'_, Bell> {
        self.bell.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change(&self, channel: Option<VmbusChannelHandle>) {
        let mut open = self.open();
        *open = Open { channel, number: open.number + 1, log: Arc::clone(&open.log), ..Open::default() };
        drop(open);
        self.ring();
    }

    fn ring(&self) {
        self.bell().rung = true;
        self.ringing.notify_one();
    }

    /// Has the reading thread try again soon, if anything waits.
    fn send(&self, open: &mut Open, packet: Packet) {
        let waited = !open.waiting.is_empty();
        open.send(packet);
        if !waited && !open.waiting.is_empty() {
            self.ring();
        }
    }

    /// Tells the guest's kernel something it didn't ask.
    pub fn notice(&self, notice: Notice) {
        self.tell(notice, None);
    }

    /// Wakes an event of the guest's, which may be done any number of times. As long as one of them waits here, the
    /// next adds nothing.
    pub fn wake(&self, event: u64) {
        self.tell(Notice::WakeEvent { event, release: 0 }, Some(event));
    }

    fn tell(&self, notice: Notice, wakes: Option<u64>) {
        let mut open = self.open();
        let waits = wakes.is_some_and(|event| open.waking.contains(&event));
        if waits || open.channel.is_none() || open.waiting_bytes > MOST_WITH_NOTICES {
            return;
        }
        let mut payload = Vec::with_capacity(64);
        notice.encode(&mut payload);
        self.send(&mut open, Packet { kind: VmbusPacketKind::Inband, transaction: 0, payload, wakes });
    }

    /// The numbers of the pages that the guest has lent over this channel by a list with that handle.
    pub fn lent_pages(&self, list: u32) -> Option<Vec<u64>> {
        let channel = self.open().channel.clone()?;
        channel.guest_buffer(list)?.page_numbers()
    }

    /// Whether to go on. It returns once there is something to do.
    fn wait(&self) -> bool {
        let until = if self.open().waiting.is_empty() { None } else { Some(RETRY) };
        let mut bell = self.bell();
        while !bell.rung && !bell.stop {
            match until {
                None => bell = self.ringing.wait(bell).unwrap_or_else(|e| e.into_inner()),
                Some(limit) => {
                    bell = self.ringing.wait_timeout(bell, limit).unwrap_or_else(|e| e.into_inner()).0;
                    break;
                }
            }
        }
        bell.rung = false;
        !bell.stop
    }
}

/// The answer that a message is still to get. Dropped without one, the guest waits for it until it restarts.
pub struct Reply {
    line: Arc<Line>,
    number: u64,
    /// None if the guest wants no answer.
    transaction: Option<u64>,
}

impl Reply {
    /// For a message that nobody waits for.
    pub fn unwanted() -> Self {
        Self { line: Arc::default(), number: 0, transaction: None }
    }

    /// For a message that came over this line just now.
    #[cfg(test)]
    pub fn over(line: &Arc<Line>) -> Self {
        Self { line: Arc::clone(line), number: line.open().number, transaction: None }
    }

    /// The pages that a list has which came the same way as the message.
    pub fn lent_pages(&self, list: u32) -> Option<Vec<u64>> {
        self.line.lent_pages(list)
    }

    /// Does something that only counts for as long as the guest's kernel that asked is there. The message has to have
    /// come over this line, and the channel has to be the same still. It isn't closed until this is done.
    pub fn while_open<T>(&self, line: &Arc<Line>, what: impl FnOnce() -> T) -> Option<T> {
        let open = self.line.open();
        let is_it = Arc::ptr_eq(&self.line, line) && open.number == self.number && open.channel.is_some();
        is_it.then(what)
    }

    pub fn is_wanted(&self) -> bool {
        self.transaction.is_some()
    }

    pub fn send(self, payload: Vec<u8>) {
        let Some(transaction) = self.transaction else { return };
        let mut open = self.line.open();
        if open.number == self.number {
            self.line.send(
                &mut open,
                Packet { kind: VmbusPacketKind::Completion, transaction, payload, wakes: None },
            );
        }
    }
}

/// Who the messages are for.
pub trait Listener: Send + Sync {
    /// Must not wait for anything: other programs' messages come by the same thread.
    fn message(&self, bytes: Vec<u8>, reply: Reply);

    /// The guest has closed the channel, or it has restarted. It must not wait either.
    fn closed(&self);
}

/// Which of the channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The guest's graphics kernel itself. Closing it ends all.
    Global,
    /// The card.
    Card,
}

pub struct CardChannel {
    role: Role,
    line: Arc<Line>,
    listener: Arc<dyn Listener>,
    reader: Mutex<Option<JoinHandle<()>>>,
}

impl CardChannel {
    pub fn new(role: Role, line: Arc<Line>, listener: Arc<dyn Listener>) -> Self {
        Self { role, line, listener, reader: Mutex::default() }
    }

    pub fn start(&self) -> io::Result<()> {
        let (line, listener) = (Arc::clone(&self.line), Arc::clone(&self.listener));
        let thread = thread::Builder::new().name(self.name().into());
        let thread = thread.spawn(move || {
            while line.wait() {
                read_all(&line, &*listener);
            }
        })?;
        *self.reader.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread);
        Ok(())
    }

    pub fn stop(&self) {
        self.line.bell().stop = true;
        self.line.ringing.notify_all();
        if let Some(thread) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

/// Takes all messages that are there.
fn read_all(line: &Arc<Line>, listener: &dyn Listener) {
    loop {
        let mut open = line.open();
        open.send_waiting();
        // With too much waiting this comes here again soon, and the guest's messages wait in its own ring.
        let Some(channel) = open.channel.clone().filter(|_| open.waiting_bytes <= MOST_WAITING) else {
            return;
        };
        let number = open.number;
        drop(open);
        // An error is a closed channel, or a ring that the guest has spoiled for itself.
        let Ok(Some(packet)) = channel.try_recv_packet() else { return };
        if packet.kind == VmbusPacketKind::Inband {
            let transaction = (packet.flags & NEED_COMP != 0).then_some(packet.transaction_id);
            listener.message(packet.payload, Reply { line: Arc::clone(line), number, transaction });
        }
    }
}

impl Drop for CardChannel {
    fn drop(&mut self) {
        self.stop();
    }
}

impl VmbusDevice for CardChannel {
    fn name(&self) -> &'static str {
        match self.role {
            Role::Global => "gpu-global",
            Role::Card => "gpu-card",
        }
    }

    fn config(&self) -> VmbusChannelConfig {
        let (class_id, instance_id, mmio_size_mb) = match self.role {
            Role::Global => (GPUPV_GLOBAL_CLASS_GUID, GPUPV_GLOBAL_INSTANCE_GUID, GPUPV_GLOBAL_MMIO_MB),
            Role::Card => (GPUPV_VGPU_CLASS_GUID, GPUPV_VGPU_INSTANCE_GUID, 0),
        };
        VmbusChannelConfig {
            class_id,
            instance_id,
            channel_flags: VMBUS_CHANNEL_ENUMERATE_DEVICE_INTERFACE,
            mmio_size_mb,
            user_data: [0; 120],
            subchannel_count: 0,
            monitor_allocated: false,
        }
    }

    fn on_open(&self, channel: VmbusChannelHandle, _user_data: &[u8; 120]) -> Result<(), VmmError> {
        self.line.change(Some(channel));
        Ok(())
    }

    fn on_close(&self) {
        self.line.change(None);
        if self.role == Role::Global {
            self.listener.closed();
        }
    }

    fn on_notify(&self, _channel: &VmbusChannelHandle) {
        self.line.ring();
    }
}
