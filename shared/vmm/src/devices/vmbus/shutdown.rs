// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Hyper-V's shutdown service, which Windows and Linux know without any program of ours: the guest is asked to shut
//! down, and says whether it does.
//!
//! Numbers, layouts and the order of the versions follow `hyperv_ic_protocol` and `hyperv_ic` in OpenVMM (MIT), at
//! commit ef9ac0059435. The guest is taken to be hostile. An answer has to be to the last message, there is a time for
//! it, and the guest is asked a limited number of times. Whoever asks never waits for the guest.

use std::io;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::proto::{le16, le32};
use super::{
    VMBUS_CHANNEL_ENUMERATE_DEVICE_INTERFACE, VMBUS_CHANNEL_NAMED_PIPE_MODE, VMBUS_PIPE_MODE_MESSAGE,
    VmbusChannelConfig, VmbusChannelHandle, VmbusDevice, VmbusGuid, VmbusPacketKind,
};
use crate::error::VmmError;

pub const HV_SHUTDOWN_CLASS_GUID: VmbusGuid =
    VmbusGuid::from_fields(0x0e0b_6031, 0x5213, 0x4934, [0x81, 0x8b, 0x38, 0xd9, 0x0c, 0xed, 0x39, 0xdb]);
pub const HV_SHUTDOWN_INSTANCE_GUID: VmbusGuid =
    VmbusGuid::from_fields(0xb665_0ff7, 0x33bc, 0x4840, [0x80, 0x48, 0xe0, 0x67, 0x67, 0x86, 0xf3, 0x93]);

/// The guest handles that its channel is open before the first message comes, as with the time sync.
const OFFER_DELAY: Duration = Duration::from_millis(10);
/// How long the guest has to answer. It does so before it shuts down, not after.
const ANSWER_PATIENCE: Duration = Duration::from_secs(3);
/// How often a guest is asked at most, however often it restarts or opens its channel anew.
const MOST_ASKS: u32 = 30;
/// How many packets are looked at before others get their turn.
const NOTIFY_BATCH: usize = 32;

/// The header of the pipe, and the one of the integration services.
const HEADER: usize = 8 + 20;
const NEGOTIATE: u16 = 0;
const SHUTDOWN: u16 = 3;
const TRANSACTION: u8 = 1;
const REQUEST: u8 = 2;
const RESPONSE: u8 = 4;
/// Each is the major number in the low half and the minor one in the high half.
const FRAME_VERSIONS: [u32; 2] = [1, 3];
const MESSAGE_VERSIONS: [u32; 4] = [1, 3, 0x1_0003, 0x2_0003];
/// `SHTDN_REASON_FLAG_PLANNED` of the Windows SDK.
const PLANNED: u32 = 0x8000_0000;
/// The reason, the time, the flags, and room for a text, which stays empty.
const SHUTDOWN_SIZE: usize = 3 * 4 + 2048;

/// What came of asking the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownAnswer {
    Agrees,
    /// With its reason, an `HRESULT`.
    Refuses(u32),
    /// It didn't answer in its time.
    Silent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Versions {
    frame: u32,
    message: u32,
}

impl Versions {
    /// The ones that the guest has chosen, if they are of ours.
    fn chosen(body: &[u8]) -> Option<Self> {
        if body.len() < 16 || (le16(body, 0), le16(body, 2)) != (1, 1) {
            return None;
        }
        let chosen = Self { frame: le32(body, 8), message: le32(body, 12) };
        let ours = FRAME_VERSIONS.contains(&chosen.frame) && MESSAGE_VERSIONS.contains(&chosen.message);
        ours.then_some(chosen)
    }

    fn request(self, kind: u16, transaction: u8, body: &[u8]) -> Vec<u8> {
        let mut data = Vec::with_capacity(HEADER + body.len());
        data.extend(1u32.to_le_bytes()); // PIPE_PACKET_DATA
        data.extend(((HEADER - 8 + body.len()) as u32).to_le_bytes());
        data.extend(self.frame.to_le_bytes());
        data.extend(kind.to_le_bytes());
        data.extend(self.message.to_le_bytes());
        data.extend((body.len() as u16).to_le_bytes());
        data.extend(0u32.to_le_bytes()); // The status, which is the guest's to fill in.
        data.extend([transaction, TRANSACTION | REQUEST, 0, 0]);
        data.extend(body);
        data
    }
}

fn offer() -> Vec<u8> {
    let mut body = Vec::new();
    body.extend((FRAME_VERSIONS.len() as u16).to_le_bytes());
    body.extend((MESSAGE_VERSIONS.len() as u16).to_le_bytes());
    body.extend([0; 4]);
    body.extend(FRAME_VERSIONS.iter().chain(&MESSAGE_VERSIONS).flat_map(|version| version.to_le_bytes()));
    body
}

fn shut_down(force: bool) -> Vec<u8> {
    let mut body = vec![0; SHUTDOWN_SIZE];
    body[..4].copy_from_slice(&PLANNED.to_le_bytes());
    // The time stays 0, so at once. Of the flags only the first is used: to end programs that don't want to go.
    body[8..12].copy_from_slice(&u32::from(force).to_le_bytes());
    body
}

struct Reply<'a> {
    kind: u16,
    status: u32,
    body: &'a [u8],
}

impl<'a> Reply<'a> {
    /// `data`, if it's the answer to the message with this number.
    fn to(transaction: u8, data: &'a [u8]) -> Option<Self> {
        let body = data.get(HEADER..)?;
        if data[24] != transaction || data[25] & (TRANSACTION | RESPONSE) != TRANSACTION | RESPONSE {
            return None;
        }
        let size = usize::from(le16(data, 18)).min(body.len());
        Some(Self { kind: le16(data, 12), status: le32(data, 20), body: &body[..size] })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Opened,
    Offered,
    Ready(Versions),
}

/// A channel that the guest has opened.
struct Session {
    channel: VmbusChannelHandle,
    stage: Stage,
    /// The number of our last message.
    transaction: u8,
    /// That message, while the ring has no room for it.
    unsent: Option<Vec<u8>>,
    /// Whether the guest was asked on this channel, and if so, whether by force.
    asked: Option<bool>,
    waits_for_answer: bool,
    /// When the versions are offered, or the time for the answer is up.
    deadline: Option<Instant>,
    drain_pending: bool,
}

impl Session {
    fn new(channel: VmbusChannelHandle) -> Self {
        Self {
            channel,
            stage: Stage::Opened,
            transaction: u8::MAX,
            unsent: None,
            asked: None,
            waits_for_answer: false,
            deadline: Some(Instant::now() + OFFER_DELAY),
            drain_pending: false,
        }
    }

    fn send(&mut self, versions: Versions, kind: u16, body: &[u8]) {
        self.transaction = self.transaction.wrapping_add(1);
        self.unsent = Some(versions.request(kind, self.transaction, body));
        self.flush();
    }

    /// Without room in the ring this is tried again at the guest's next notification.
    fn flush(&mut self) {
        if let Some(data) = &self.unsent
            && matches!(self.channel.send_inband(data, 0, false), Ok(true))
        {
            self.unsent = None;
        }
    }

    fn ask(&mut self, versions: Versions, force: bool) {
        self.asked = Some(force);
        self.waits_for_answer = true;
        self.deadline = Some(Instant::now() + ANSWER_PATIENCE);
        self.send(versions, SHUTDOWN, &shut_down(force));
    }

    /// Whatever isn't an answer to our last message is passed over.
    fn hear(&mut self, data: &[u8]) -> Option<ShutdownAnswer> {
        let reply = Reply::to(self.transaction, data)?;
        match (self.stage, reply.kind) {
            (Stage::Offered, NEGOTIATE) if reply.status == 0 => {
                if let Some(versions) = Versions::chosen(reply.body) {
                    self.stage = Stage::Ready(versions);
                }
                None
            }
            (Stage::Ready(_), SHUTDOWN) if self.waits_for_answer => {
                self.waits_for_answer = false;
                self.deadline = None;
                Some(match reply.status {
                    0 => ShutdownAnswer::Agrees,
                    status => ShutdownAnswer::Refuses(status),
                })
            }
            _ => None,
        }
    }
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    /// Whether the guest is to shut down, and if so, whether by force. It outlasts the guest's restarts.
    wanted: Option<bool>,
    asks: u32,
    /// What isn't told yet.
    answer: Option<ShutdownAnswer>,
    stopped: bool,
}

impl State {
    /// Asks the guest if there is something to ask, and if its service is there and wasn't asked that already.
    fn ask(&mut self) -> bool {
        let (Some(force), Some(session)) = (self.wanted, &mut self.session) else { return false };
        let Stage::Ready(versions) = session.stage else { return false };
        // By force is more than not by force.
        if session.asked.is_some_and(|by_force| by_force || !force)
            || self.asks == MOST_ASKS
            || !session.channel.is_open()
        {
            return false;
        }
        self.asks += 1;
        session.ask(versions, force);
        true
    }

    fn hear(&mut self) {
        let Some(session) = &mut self.session else { return };
        session.drain_pending = true;
        for _ in 0..NOTIFY_BATCH {
            let Ok(Some(packet)) = session.channel.try_recv_packet() else {
                session.drain_pending = false;
                break;
            };
            if packet.kind == VmbusPacketKind::Inband
                && let Some(answer) = session.hear(&packet.payload)
            {
                self.answer = Some(answer);
            }
        }
        session.flush();
        // It may just have become ready.
        self.ask();
    }

    fn time_is_up(&mut self) {
        let Some(session) = &mut self.session else { return };
        session.deadline = None;
        if session.stage == Stage::Opened {
            session.stage = Stage::Offered;
            session.send(Versions::default(), NEGOTIATE, &offer());
        } else if session.waits_for_answer {
            session.waits_for_answer = false;
            session.unsent = None;
            self.answer = Some(ShutdownAnswer::Silent);
        }
    }
}

type Told = Box<dyn Fn(ShutdownAnswer) + Send + Sync>;

#[derive(Default)]
struct Service {
    state: Mutex<State>,
    wake: Condvar,
    told: OnceLock<Told>,
}

impl Service {
    fn run(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.stopped {
            if let Some(answer) = state.answer.take() {
                // Without the lock, as nobody here knows what is done about it.
                drop(state);
                if let Some(told) = self.told.get() {
                    told(answer);
                }
                state = self.state.lock().unwrap();
                continue;
            }
            let session = state.session.as_ref();
            let (deadline, more) = session.map_or((None, false), |s| (s.deadline, s.drain_pending));
            let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
            if left == Some(Duration::ZERO) {
                state.time_is_up();
            } else if more {
                state.hear();
                drop(state);
                thread::yield_now();
                state = self.state.lock().unwrap();
            } else if let Some(left) = left {
                state = self.wake.wait_timeout(state, left).unwrap().0;
            } else {
                state = self.wake.wait(state).unwrap();
            }
        }
    }
}

/// Hyper-V's shutdown service as a device on the VMBus.
pub struct HvShutdown {
    service: Arc<Service>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl HvShutdown {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { service: Arc::default(), worker: Mutex::default() })
    }

    /// Who is told what comes of each time the guest is asked, on a thread of this device's. Only the first counts.
    pub fn when_answered(&self, told: Told) {
        let _ = self.service.told.set(told);
    }

    /// Has the guest shut down, with `force` even if its programs or its user don't want that. Says whether it's
    /// asked by this now. If it isn't, there is no such service in the guest, or none yet, or it was asked by it
    /// before. One that comes later, after a restart too, is asked then.
    pub fn ask(&self, force: bool) -> bool {
        let mut state = self.service.state.lock().unwrap();
        if state.stopped {
            return false;
        }
        state.wanted = Some(force || state.wanted == Some(true));
        let asked = state.ask();
        self.service.wake.notify_one();
        asked
    }

    /// The guest isn't to shut down any more, as somebody restarts it.
    pub fn forget(&self) {
        self.service.state.lock().unwrap().wanted = None;
    }

    pub fn start_worker(&self) -> io::Result<()> {
        let mut worker = self.worker.lock().unwrap();
        if self.service.state.lock().unwrap().stopped {
            return Err(io::Error::other("hv-shutdown is shut down"));
        }
        if worker.is_none() {
            let service = Arc::clone(&self.service);
            *worker = Some(thread::Builder::new().name("hv-shutdown".into()).spawn(move || service.run())?);
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        let mut worker = self.worker.lock().unwrap();
        {
            let mut state = self.service.state.lock().unwrap();
            state.stopped = true;
            state.session = None;
            self.service.wake.notify_one();
        }
        if let Some(thread) = worker.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for HvShutdown {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl VmbusDevice for HvShutdown {
    fn name(&self) -> &'static str {
        "hv-shutdown"
    }

    fn config(&self) -> VmbusChannelConfig {
        let mut user_data = [0u8; 120];
        user_data[0..4].copy_from_slice(&VMBUS_PIPE_MODE_MESSAGE.to_le_bytes());
        VmbusChannelConfig {
            class_id: HV_SHUTDOWN_CLASS_GUID,
            instance_id: HV_SHUTDOWN_INSTANCE_GUID,
            channel_flags: VMBUS_CHANNEL_ENUMERATE_DEVICE_INTERFACE | VMBUS_CHANNEL_NAMED_PIPE_MODE,
            mmio_size_mb: 0,
            user_data,
            subchannel_count: 0,
            monitor_allocated: false,
        }
    }

    fn on_open(&self, channel: VmbusChannelHandle, _user_data: &[u8; 120]) -> Result<(), VmmError> {
        let mut state = self.service.state.lock().unwrap();
        if state.stopped {
            return Err(VmmError::NoDevice);
        }
        state.session = Some(Session::new(channel));
        self.service.wake.notify_one();
        Ok(())
    }

    fn on_close(&self) {
        self.service.state.lock().unwrap().session = None;
        self.service.wake.notify_one();
    }

    fn on_notify(&self, channel: &VmbusChannelHandle) {
        let mut state = self.service.state.lock().unwrap();
        if state.session.as_ref().is_some_and(|session| Arc::ptr_eq(&channel.0, &session.channel.0)) {
            state.hear();
            self.service.wake.notify_one();
        }
    }
}

#[cfg(test)]
mod tests;
