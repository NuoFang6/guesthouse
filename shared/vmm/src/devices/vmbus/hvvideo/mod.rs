// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Hyper-V's screen on the VMBus, which Windows and Linux bring drivers for. The guest chooses its size, from a
//! list of ours or any other that fits, and draws in video memory that it puts among its addresses.
//!
//! The firmware has no driver for it and draws on its own framebuffer. That one is shown until the guest's driver
//! says what is in the video memory, and again once that driver goes or the guest restarts, see
//! [`RamFb::show`]. From there on both go the same way to a viewer.
//!
//! What it does was learned from Microsoft's OpenVMM (`vm/devices/uidevices/src/video`, MIT licence). None of its
//! code is here.

mod edid;
mod memory;
mod messages;
mod pointer;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::io;
use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use self::memory::VideoMemory;
use self::messages::{Output, Rectangle, Request, Version, Wrong};
use self::pointer::Pieces;
use super::{
    VMBUS_CHANNEL_NAMED_PIPE_MODE, VMBUS_PIPE_MODE_MESSAGE, VmbusChannelConfig, VmbusChannelHandle,
    VmbusDevice, VmbusGuid, VmbusPacketKind,
};
use crate::devices::ramfb::{DRM_FORMAT_XRGB8888, Pointer, RamFb, RamFbConfig};
use crate::error::VmmError;
use crate::hypervisor::Stage2Mapper;
use crate::mem::GuestMemory;

const CLASS: VmbusGuid =
    VmbusGuid::from_fields(0xda0a_7802, 0xe377, 0x4aac, [0x8e, 0x77, 0x05, 0x58, 0xeb, 0x10, 0x73, 0xf8]);
const INSTANCE: VmbusGuid =
    VmbusGuid::from_fields(0x5620_e0c7, 0x8062, 0x4dce, [0xae, 0xb7, 0x52, 0x0c, 0x7e, 0xf7, 0x61, 0x71]);

/// How many messages are read before a guest that never stops lets others have their turn.
const BATCH: usize = 32;
/// The most that is said of a guest's mistakes. It can make them in a loop.
const MOST_COMPLAINTS: u32 = 16;
/// The most that is said of its sizes, for the same reason.
const MOST_SIZES_TOLD: u32 = 64;

/// The guest's driver, from its opening of the channel to its end.
struct Session {
    channel: VmbusChannelHandle,
    /// Once one was agreed on. Nothing else is heard before that.
    version: Option<Version>,
    /// What the guest's ring had no room for yet. Nothing more is read before it is gone.
    replies: VecDeque<Vec<u8>>,
    has_more: bool,
    /// Once the driver has said so. Until then the firmware's picture stays.
    output: Option<Output>,
    /// The size that the guest was given to begin with.
    first: (u16, u16),
    asked_for_changes: bool,
    pieces: Pieces,
    pointer: Pointer,
}

struct State {
    session: Option<Session>,
    memory: VideoMemory,
    /// The size that a viewer would like, or the one to begin with.
    wanted: (u16, u16),
    complaints: u32,
    /// The size that the log has last, or `None` for the firmware's screen, and how often it was told of one.
    logged: (Option<(u32, u32)>, u32),
    stopped: bool,
}

impl State {
    fn complain(&mut self, what: &str) {
        if self.complaints < MOST_COMPLAINTS {
            self.complaints += 1;
            eprintln!("guesthouse-vmm: the guest's screen: {what}");
        }
    }

    /// Say in the log whose screen is shown, if that's news.
    fn log(&mut self, size: Option<(u32, u32)>) {
        let (last, count) = &mut self.logged;
        if *last == size || *count == MOST_SIZES_TOLD {
            return;
        }
        (*last, *count) = (size, *count + 1);
        match size {
            Some((width, height)) => {
                eprintln!("guesthouse-vmm: the guest's screen: its driver shows {width}x{height}");
            }
            None => {
                eprintln!("guesthouse-vmm: the guest's screen: its driver has gone, back to the firmware's")
            }
        }
    }
}

struct Service {
    screen: Arc<RamFb>,
    state: Mutex<State>,
    wake: Condvar,
}

impl Service {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run(&self) {
        let mut state = self.state();
        while !state.stopped {
            if state.session.as_ref().is_some_and(|session| session.has_more) {
                self.read(&mut state);
                // Whoever closes the channel waits for this.
                drop(state);
                thread::yield_now();
                state = self.state();
            } else {
                state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// Answer some of the guest's messages. It is asked for no more once there are none, or no room for an answer.
    fn read(&self, state: &mut State) {
        for _ in 0..BATCH {
            let Some(session) = &mut state.session else { return };
            let packet = if session.send() { session.channel.try_recv_packet() } else { Ok(None) };
            let Ok(Some(packet)) = packet else {
                session.has_more = false;
                return;
            };
            if packet.kind != VmbusPacketKind::Inband {
                continue;
            }
            match messages::parse(&packet.payload) {
                Ok(request) => self.answer(state, request),
                Err(Wrong::TooShort) => state.complain("a message that is too short"),
                Err(Wrong::Unknown(kind)) => state.complain(&format!("a message of an unknown kind, {kind}")),
            }
        }
    }

    fn answer(&self, state: &mut State, request: Request) {
        let State { session: Some(session), memory, wanted, .. } = state else { return };
        if let Request::Version(asked) = request {
            // A driver may do so again, for instance after a sleep.
            session.version = asked.is_known().then_some(asked);
            session.asked_for_changes = false;
            session.replies.push_back(messages::version_response(asked));
            return;
        }
        let Some(version) = session.version else {
            return state.complain("a message before the version was agreed on");
        };
        match request {
            Request::Version(_) => {}
            Request::VideoMemory { context, at } => {
                // One that gets no answer knows that it can't draw there.
                match memory.put(at) {
                    Ok(()) => session.replies.push_back(messages::video_memory_ack(context)),
                    Err(e) => state.complain(&format!("its video memory: {e}")),
                }
                self.show(state);
            }
            Request::Situation { context, output } => {
                session.output = Some(output.unwrap_or(NOTHING));
                session.replies.push_back(messages::situation_ack(context));
                // Not before its driver is done with setting up, as some wait for one answer after the
                // other. This is the last step of that.
                if !session.asked_for_changes {
                    session.asked_for_changes = true;
                    session.replies.push_back(messages::feature_change(version, session.first));
                }
                self.show(state);
            }
            Request::PointerPosition { x, y, visible } => {
                let shape = session.pointer.shape.take();
                session.pointer = Pointer { shape, x, y, visible };
                self.screen.set_pointer(&session.pointer);
            }
            Request::PointerShape(part) => {
                if let Some(shape) = session.pieces.add(&part) {
                    session.pointer.shape = Some(shape);
                    self.screen.set_pointer(&session.pointer);
                }
            }
            Request::Changes(areas) => {
                let size = session.output.map(|output| (output.width, output.height));
                let is_seen = |area: &Rectangle| size.is_some_and(|(w, h)| area.is_on(w, h));
                // All of the picture is compared and copied, so where it changed is of no use.
                if areas.iter().any(is_seen) {
                    self.screen.changed();
                }
            }
            Request::BiosInfo => session.replies.push_back(messages::bios_info()),
            Request::Sizes { most } => {
                session.first = *wanted;
                session.replies.push_back(messages::sizes(most, session.first));
            }
            Request::Capabilities => session.replies.push_back(messages::capabilities()),
        }
    }

    /// Have shown what the guest says of its screen, or nothing if that can't be.
    fn show(&self, state: &mut State) {
        let Some(output) = state.session.as_ref().and_then(|session| session.output) else { return };
        let wrong = if !output.is_on || !state.memory.is_there() {
            None
        } else {
            match picture(&output) {
                Ok(cfg) => match self.screen.show(state.memory.memory(), Some(&cfg)) {
                    Ok(()) => return state.log(Some((output.width, output.height))),
                    Err(e) => Some(e),
                },
                Err(e) => Some(e),
            }
        };
        if let Some(wrong) = wrong {
            let Output { width, height, pitch, depth, .. } = output;
            state.complain(&format!("{width}x{height}, {pitch} bytes a row, {depth} bits a pixel: {wrong}"));
        }
        let _ = self.screen.show(state.memory.memory(), None);
    }

    /// A viewer would like the screen to have this size. The guest begins with it the next time that its driver
    /// starts. One that runs isn't told: Windows takes no other list of sizes then, and with a monitor for the new
    /// size it only drops what was chosen in the guest, for the size that it began with.
    fn want(&self, width: u32, height: u32) {
        self.state().wanted = messages::nearest(width, height);
    }

    /// The guest's driver has gone, and with it all that it said.
    fn end_session(&self, state: &mut State) {
        if state.session.take().is_none() && !state.memory.is_there() {
            return;
        }
        self.screen.show_firmware();
        state.log(None);
        // The firmware has none.
        self.screen.set_pointer(&Pointer::default());
        if let Err(e) = state.memory.put(None) {
            state.complain(&format!("its video memory stays: {e}"));
        }
    }
}

/// A guest with its screen turned off.
const NOTHING: Output = Output { is_on: false, offset: 0, depth: 0, width: 0, height: 0, pitch: 0 };

/// Where in the video memory the picture is, and how it lies there. Whether it is all in there is for
/// [`RamFb::show`] to find out.
fn picture(output: &Output) -> Result<RamFbConfig, &'static str> {
    let Output { offset, depth, width, height, pitch: stride, .. } = *output;
    // OpenVMM's words allow for the bits of one colour here, and Linux says 32.
    if matches!(depth, 15 | 16 | 24) {
        return Err("only 32 bits a pixel can be shown");
    }
    if !offset.is_multiple_of(4) {
        return Err("it starts in the middle of a pixel");
    }
    let addr = memory::BASE + u64::from(offset);
    Ok(RamFbConfig { addr, fourcc: DRM_FORMAT_XRGB8888, flags: 0, width, height, stride })
}

impl Session {
    /// Whether the guest has got all of the answers.
    fn send(&mut self) -> bool {
        while let Some(reply) = self.replies.front() {
            if let Ok(false) = self.channel.send_inband(reply, 0, false) {
                return false;
            }
            // One that can't be sent at all is for a channel that is closed.
            self.replies.pop_front();
        }
        true
    }
}

/// Hyper-V's screen. Its thread has to be started before the guest is.
pub struct HvVideo {
    service: Arc<Service>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl HvVideo {
    /// One whose pictures go where `screen`'s go. The guest may put its video memory anywhere in one of `windows`,
    /// the VMBus's parts of its addresses, and nowhere else.
    pub fn new(
        screen: Arc<RamFb>,
        ram: &GuestMemory,
        mapper: Arc<dyn Stage2Mapper>,
        windows: Vec<Range<u64>>,
    ) -> io::Result<Arc<Self>> {
        let memory = VideoMemory::new(ram, mapper, windows)?;
        let state = Mutex::new(State {
            session: None,
            memory,
            wanted: messages::SIZES[0],
            complaints: 0,
            logged: (None, 0),
            stopped: false,
        });
        let service = Arc::new(Service { screen, state, wake: Condvar::new() });
        let weak = Arc::downgrade(&service);
        service.screen.when_a_size_is_wanted(move |width, height| {
            if let Some(service) = weak.upgrade() {
                service.want(width, height);
            }
        });
        Ok(Arc::new(Self { service, worker: Mutex::new(None) }))
    }

    pub fn start_worker(&self) -> io::Result<()> {
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if self.service.state().stopped {
            return Err(io::Error::other("the screen is shut down"));
        }
        if worker.is_none() {
            let service = Arc::clone(&self.service);
            *worker = Some(thread::Builder::new().name("hv-video".into()).spawn(move || service.run())?);
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut state = self.service.state();
            state.stopped = true;
            self.service.end_session(&mut state);
            self.service.wake.notify_one();
        }
        if let Some(thread) = worker.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for HvVideo {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl VmbusDevice for HvVideo {
    fn name(&self) -> &'static str {
        "hv-video"
    }

    fn config(&self) -> VmbusChannelConfig {
        let mut user_data = [0; 120];
        user_data[..4].copy_from_slice(&VMBUS_PIPE_MODE_MESSAGE.to_le_bytes());
        VmbusChannelConfig {
            class_id: CLASS,
            instance_id: INSTANCE,
            // Without the interface for programs that the time sync has. Windows' driver for the screen opens the
            // channel by itself, and never gets to it with one.
            channel_flags: VMBUS_CHANNEL_NAMED_PIPE_MODE,
            // The guest's bus looks for a place of this size, and its driver puts the video memory there.
            mmio_size_mb: (memory::SIZE >> 20) as u16,
            user_data,
            subchannel_count: 0,
            monitor_allocated: false,
        }
    }

    fn on_open(&self, channel: VmbusChannelHandle, _user_data: &[u8; 120]) -> Result<(), VmmError> {
        let mut state = self.service.state();
        if state.stopped {
            return Err(VmmError::NoDevice);
        }
        self.service.end_session(&mut state);
        state.session = Some(Session {
            channel,
            version: None,
            replies: VecDeque::new(),
            // It may have written before it opened the channel.
            has_more: true,
            output: None,
            asked_for_changes: false,
            first: messages::SIZES[0],
            pieces: Pieces::default(),
            pointer: Pointer::default(),
        });
        self.service.wake.notify_one();
        Ok(())
    }

    fn on_close(&self) {
        self.service.end_session(&mut self.service.state());
    }

    fn on_reset(&self) {
        let mut state = self.service.state();
        self.service.end_session(&mut state);
        state.memory.clear();
    }

    fn on_notify(&self, channel: &VmbusChannelHandle) {
        let mut state = self.service.state();
        if let Some(session) = &mut state.session
            && Arc::ptr_eq(&channel.0, &session.channel.0)
        {
            session.has_more = true;
            self.service.wake.notify_one();
        }
    }
}
