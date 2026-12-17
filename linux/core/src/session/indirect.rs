//! The indirect display driver's messages: the second producer of frames, beside copies to the
//! screen. The state is in `frames/indirect.rs`.
//!
//! The driver names no allocations, as its graphics API keeps those from it. So a ring is found by
//! its stamps: the first bytes of each slot say which slot it is. Everything else a message says is
//! checked against what the host handed out, and any process in the guest can send these.

use super::{Handled, HeldReply, Session, services};
use crate::frames::{
    Cursor, FrameLight, GuestSlot, IndirectRing, Landing, LiveRing, Picture, Registering, ReplyWaiting, Slots,
};
use guesthouse_backend::{
    Backend, BackendError, GuestMemory, RingTiling, SlotCopy, SpaceId, StagingStart, SurfaceShape,
};
use guesthouse_messages::Status;
use guesthouse_messages::adapter::DisplayMode;
use guesthouse_messages::indirect::{FrameDone, Look, Outcome, Register, Reply, Request, STAMP_SIZE, Stamp};
use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

/// How long a ring's stamps get to reach memory, and a frame's pass to finish. A GPU that takes
/// longer has bigger problems, and the guest's thread is waiting for the first of these.
const QUEUE_WAIT: Duration = Duration::from_secs(2);
/// Memory is handed out in units, so an allocation can be a little larger than the buffer asked for.
const SLOT_SLACK: u64 = 2 << 20;
/// How many allocations of about the right size are worth reading. Each costs a short copy.
const MOST_CANDIDATES: usize = 32;

/// What each buffer read for a stamp began with, for a ring that couldn't be made. Which slots
/// were stamped, and with what, says where the stamps went.
fn what_was_read(read: &[(u32, [u8; STAMP_SIZE])]) -> String {
    if read.is_empty() {
        return "no buffer of the right size to read".to_string();
    }
    let each: Vec<String> = read
        .iter()
        .map(|(allocation, bytes)| {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("{allocation:#x} starts {hex}")
        })
        .collect();
    format!("read {}", each.join(", "))
}

impl<B: Backend, M: GuestMemory> Session<B, M> {
    fn reply(&self, outcome: Outcome, next_slot: Option<u32>) -> Reply {
        let viewer = self.frames.shown_on();
        Reply {
            outcome,
            next_slot,
            refresh_millihertz: viewer.refresh_millihertz,
            peak_nits: viewer.peak_nits,
        }
    }

    /// Answers a message of ours in `out`, which holds it. One that makes no sense goes back as it came.
    pub(super) fn indirect_message(&mut self, process: u32, out: &mut Vec<u8>) -> Handled {
        let Ok(request) = Request::parse(out) else {
            log::warn!("a message from the display driver in process {process:#x} makes no sense");
            return Ok(());
        };
        match request {
            Request::Register(ring) => self.register_ring(process, ring, out),
            Request::Frame(done) => {
                let reply = self.frame_done(process, &done);
                reply.write_over(out);
            }
            Request::CursorShape(piece) => {
                let reply = self.cursor_message(process, piece.monitor, |cursor| cursor.piece_came(&piece));
                reply.write_over(out);
            }
            Request::CursorMove(position) => {
                let reply = self.cursor_message(process, position.monitor, |cursor| cursor.moved(position));
                reply.write_over(out);
            }
            Request::Close(name) => {
                if self.frames.owns_ring(process, name) {
                    self.end_indirect_ring("the driver closed it");
                }
                self.reply(Outcome::Accepted, None).write_over(out);
            }
        }
        Ok(())
    }

    /// A cursor's first shape comes before there's a ring. After that, only the ring's owner speaks for it.
    fn cursor_message(&mut self, process: u32, monitor: u32, change: impl FnOnce(&mut Cursor)) -> Reply {
        let someone_else = |ring: &IndirectRing| ring.owner != process || ring.name.monitor != monitor;
        if self.frames.indirect.as_ref().is_some_and(someone_else) || self.not_the_display_driver(process) {
            return self.reply(Outcome::CursorNotWanted, None);
        }
        change(&mut self.frames.cursor);
        let outcome =
            if self.frames.viewer_wants_cursor { Outcome::Accepted } else { Outcome::CursorNotWanted };
        self.reply(outcome, None)
    }

    fn ring_makes_sense(ring: &Register) -> bool {
        let Some(picture) = Picture::sized(ring.width, ring.height) else { return false };
        picture.pitch == ring.pitch && picture.bytes() == ring.slot_size
    }

    /// Whether another process has shown the screen since the guest started, and still lives.
    fn not_the_display_driver(&self, process: u32) -> bool {
        self.display_driver.is_some_and(|driver| driver != process)
    }

    fn register_ring(&mut self, process: u32, ring: Register, out: &mut Vec<u8>) {
        let taken = self.frames.registering.is_some()
            || self.not_the_display_driver(process)
            || self
                .frames
                .indirect
                .as_ref()
                .is_some_and(|live| live.owner != process || live.name.monitor != ring.name.monitor);
        let space = self.spaces.get(&process).copied();
        let (Some(ticket), Some(space), false, true) =
            (self.ticket, space, taken, Self::ring_makes_sense(&ring))
        else {
            log::warn!("refused a frame ring from process {process:#x}: {ring:?}, already taken: {taken}");
            // The mode stays with whoever has the screen, whatever another process asks.
            if !taken {
                self.frames.display_mode = None;
            }
            self.reply(Outcome::Refused, None).write_over(out);
            return;
        };
        self.end_indirect_ring("the driver made a new one");
        let queues: Vec<u32> = self.queues_in(space);
        let targets = self.queue_targets(queues.into_iter());
        let reply = ReplyWaiting { ticket, bytes: std::mem::take(out) };
        let deadline = self.clock_now() + QUEUE_WAIT;
        self.frames.registering = Some(Registering { reply, process, ring, space, targets, deadline });
        self.hold_reply();
    }

    fn queues_in(&self, space: SpaceId) -> Vec<u32> {
        self.queues.iter().filter(|(_, queue)| queue.space == space).map(|(&handle, _)| handle).collect()
    }

    /// Everything of the right size this process can reach, newest first. Other processes' surfaces
    /// it has opened are here too, which is why a size alone can't say what's a slot.
    fn slot_candidates(&self, ring: &Register, space: SpaceId) -> Vec<GuestSlot> {
        let fits = |size: u64| size >= ring.slot_size && size - ring.slot_size <= SLOT_SLACK;
        let in_guest_pages = self.backend.slots_may_be_guest_pages();
        let mut found: Vec<GuestSlot> = self
            .allocations
            .iter()
            .filter(|(_, allocation)| {
                fits(allocation.size)
                    && (in_guest_pages || allocation.guest_address.is_none())
                    && allocation.view.is_none()
                    && allocation.mappings.iter().any(|mapping| mapping.space == space)
            })
            .filter_map(|(&handle, allocation)| {
                let memory = allocation.memory?;
                Some(GuestSlot { allocation: handle, memory, size: allocation.size })
            })
            .collect();
        found.sort_unstable_by_key(|slot| std::cmp::Reverse(slot.allocation));
        found.truncate(MOST_CANDIDATES);
        found
    }

    /// Finds the buffer behind each slot by its stamp. All of them, or the ring can't work.
    fn find_slots(&mut self, ring: &Register, space: SpaceId) -> Result<Vec<GuestSlot>, BackendError> {
        let own_space = self.own_space()?;
        let mut slots = vec![None; ring.slots as usize];
        let mut read = Vec::new();
        for candidate in self.slot_candidates(ring, space) {
            let mut bytes = [0; STAMP_SIZE];
            // A candidate the guest's CPU has locked lies in the guest's own pages, and its stamp is
            // read where it is. Only a backend that says its slots may be there has such candidates.
            let in_guest_pages =
                self.allocations.get(&candidate.allocation).and_then(|found| found.guest_address);
            match in_guest_pages {
                Some(address) => {
                    if self.memory.read_bytes(address, &mut bytes) != bytes.len() {
                        continue;
                    }
                }
                None => {
                    let host = &mut services!(self);
                    self.backend.read_memory_start(host, own_space, candidate.memory, &mut bytes)?;
                }
            }
            read.push((candidate.allocation, bytes));
            let Some(stamp) = Stamp::parse(&bytes) else { continue };
            // The driver starts each ring's generations again, so an older ring's buffer that never
            // had a frame still carries a stamp like this one. The candidates come newest first.
            if stamp.generation == ring.name.generation
                && let Some(place @ None) = slots.get_mut(stamp.slot as usize)
            {
                *place = Some(candidate);
            }
        }
        let found: Option<Vec<GuestSlot>> = slots.into_iter().collect();
        found.ok_or_else(|| {
            BackendError::new(format!("the ring's stamps aren't all there; {}", what_was_read(&read)))
        })
    }

    /// The stamps have reached memory, or never will.
    fn finish_registering(&mut self, registering: Registering, reached: bool) {
        let Registering { reply: waiting, process, ring, space, .. } = registering;
        let slots = if reached {
            self.find_slots(&ring, space)
        } else {
            Err(BackendError::new("the guest's queues never reached the stamps"))
        };
        let reply = match slots {
            Ok(slots) => self.open_indirect_ring(process, &ring, slots),
            Err(error) => {
                log::warn!("no ring for the display driver: {error}");
                self.frames.display_mode = None;
                self.reply(Outcome::Refused, None)
            }
        };
        let ReplyWaiting { ticket, mut bytes } = waiting;
        reply.write_over(&mut bytes);
        self.replies.push(HeldReply { ticket, bytes });
    }

    fn open_indirect_ring(&mut self, process: u32, ring: &Register, slots: Vec<GuestSlot>) -> Reply {
        let Some(picture) = Picture::sized(ring.width, ring.height) else {
            return self.reply(Outcome::Refused, None);
        };
        // Whatever the screen's copies were doing, this is the screen now. Forgetting that screen matters
        // too: each mode change closes this ring, and a viewer would be shown the old screen meanwhile.
        self.frames.retire_ring();
        self.frames.screen = None;
        let Ok(space) = self.own_space() else { return self.reply(Outcome::Refused, None) };
        self.frames.generation = self.frames.generation.wrapping_add(1);
        let count = slots.len();
        let slot_size = slots.iter().map(|slot| slot.size).min().unwrap_or(ring.slot_size);
        let mut states = Slots::new(ring.slots);
        let granted = states.claim();
        self.frames.ring = Some(LiveRing {
            generation: self.frames.generation,
            picture,
            look: ring.look,
            slot_size,
            space,
            memory: Vec::new(),
            tiling: None,
            slots: states,
            unsent: None,
            mirror_unsent: None,
            mirror_shared: false,
            mirror_apart: false,
            sync: None,
        });
        self.display_driver_seen = true;
        self.display_driver = Some(process);
        self.frames.indirect = Some(IndirectRing {
            owner: process,
            name: ring.name,
            slots,
            granted,
            landing: VecDeque::new(),
            light: vec![None; count],
            needs_export: true,
            export_refused: false,
            refresh_millihertz: ring.refresh_millihertz,
            opened_at: Instant::now(),
            landed: false,
        });
        self.frames.display_mode = self.ring_display_mode();
        log::info!("the display driver has a ring: {ring:?}");
        self.reply(Outcome::Accepted, granted)
    }

    /// The guest may have moved or dropped a buffer. Its memory is what the viewer holds, so the
    /// ring has to go with it.
    fn ring_memory_is_intact(&self) -> bool {
        let same = |slot: &GuestSlot| {
            self.allocations
                .get(&slot.allocation)
                .is_some_and(|allocation| allocation.memory == Some(slot.memory))
        };
        self.frames.indirect.as_ref().is_some_and(|ring| ring.slots.iter().all(same))
    }

    fn frame_done(&mut self, process: u32, done: &FrameDone) -> Reply {
        if !self.frames.owns_ring(process, done.name) {
            return self.reply(Outcome::StaleGeneration, None);
        }
        if !self.ring_memory_is_intact() {
            self.end_indirect_ring("its memory has changed");
            return self.reply(Outcome::StaleGeneration, None);
        }
        if let Some(slot) = done.slot
            && !self.frame_written(process, slot, done)
        {
            self.end_indirect_ring("the driver wrote a slot it wasn't given");
            return self.reply(Outcome::StaleGeneration, None);
        }
        let next = self.grant_slot();
        self.reply(Outcome::Accepted, next)
    }

    /// Says whether the driver had this slot. The frame is finished once its queues are.
    fn frame_written(&mut self, process: u32, slot: u32, done: &FrameDone) -> bool {
        let Some(space) = self.spaces.get(&process).copied() else { return false };
        let queues = self.queues_in(space);
        let targets = self.queue_targets(queues.into_iter());
        let deadline = self.clock_now() + QUEUE_WAIT;
        let Some(ring) = self.frames.indirect.as_mut() else { return false };
        if ring.granted != Some(slot) {
            return false;
        }
        ring.granted = None;
        let light = FrameLight { sdr_white_nits: done.sdr_white_nits, mastering: done.mastering };
        ring.landing.push_back(Landing { slot, targets, deadline, light });
        true
    }

    /// The slot the driver holds, or a new one if there's one free.
    fn grant_slot(&mut self) -> Option<u32> {
        let frames = &mut self.frames;
        let (Some(indirect), Some(ring)) = (frames.indirect.as_mut(), frames.ring.as_mut()) else {
            return None;
        };
        if indirect.granted.is_none() {
            indirect.granted = ring.slots.claim();
            frames.counts.skipped += u64::from(indirect.granted.is_none());
        }
        indirect.granted
    }

    /// The ring is over. Its memory is the guest's, and the viewer's descriptors keep what it needs.
    pub(super) fn end_indirect_ring(&mut self, why: &str) {
        if self.frames.indirect.take().is_some() {
            log::info!("the display driver's ring has ended: {why}");
            self.drop_memory_slots();
            self.frames.ring = None;
            self.frames.behind = true;
        }
    }

    /// What the display driver's ring shows, if it has one, and whether a frame has really landed on
    /// it. The app reads this to say what's running.
    pub fn indirect_screen(&self) -> Option<(Picture, Look, bool)> {
        let landed = self.frames.indirect.as_ref()?.landed;
        self.frames.ring.as_ref().map(|ring| (ring.picture, ring.look, landed))
    }

    /// What the current display mode query answers: what the open ring shows, or, between one ring
    /// and the next, what the last one showed. A mode change closes the ring and the driver opens
    /// the next about 0.3 s later, and an app that asked in that gap was told "not supported", which
    /// Vulkan benchmarks took as a reason to quit. The mode is forgotten when it can no longer be
    /// true: the driver's process going, a ring it was refused, a guest restart. Before any ring there
    /// is no mode, so Basic Display's is never given. A ring with no rate gets no answer, which is what
    /// a driver too old to send one has always had.
    pub(super) fn display_mode(&self) -> Option<DisplayMode> {
        self.ring_display_mode().or(self.frames.display_mode)
    }

    /// What the open ring shows, if it has one and a rate.
    fn ring_display_mode(&self) -> Option<DisplayMode> {
        let rate = self.frames.indirect.as_ref()?.refresh_millihertz;
        let ring = self.frames.ring.as_ref()?;
        let format =
            if ring.look == Look::SDR { DisplayMode::FORMAT_8_BIT } else { DisplayMode::FORMAT_16_BIT_FLOAT };
        (rate != 0).then_some(DisplayMode {
            width: ring.picture.width,
            height: ring.picture.height,
            format,
            refresh_millihertz: rate,
        })
    }

    /// The guest has restarted. Its old processes never said goodbye, so without this the ring would
    /// still belong to one of them, and the driver's new process would be refused it.
    pub fn guest_reset(&mut self) {
        self.faults.forget();
        self.frames.registering = None;
        self.frames.cursor = Cursor::default();
        self.end_indirect_ring("the guest restarted");
        self.frames.display_mode = None;
        self.end_the_last_start();
        self.forget_the_last_start();
        self.display_driver_seen = false;
        self.display_driver = None;
        self.context_processes.clear();
        self.devices.clear();
        self.backend.all_processes_gone();
    }

    pub(super) fn allocation_going(&mut self, handle: u32) {
        if self.frames.indirect.as_ref().is_some_and(|ring| ring.holds(handle)) {
            self.end_indirect_ring("the guest destroyed a slot");
        }
    }

    pub(super) fn process_going(&mut self, process: u32) {
        if self.display_driver == Some(process) {
            self.display_driver = None;
        }
        if self.frames.indirect.as_ref().is_some_and(|ring| ring.owner == process) {
            self.end_indirect_ring("its process has gone");
            self.frames.display_mode = None;
        }
    }

    /// Everything here that waits on the GPU or the main loop.
    pub(super) fn service_indirect(&mut self, now: Instant) {
        self.finish_waiting_register(now);
        self.land_frames(now);
        self.export_for_viewer();
    }

    fn finish_waiting_register(&mut self, now: Instant) {
        let Some(registering) = &self.frames.registering else { return };
        let reached = self.targets_reached(&registering.targets);
        let late = !self.is_paused() && now >= registering.deadline;
        // Reading a stamp needs the copy engine to itself.
        let engine_free = !self.copy_engine_busy();
        if (reached && engine_free) || late {
            let registering = self.frames.registering.take().expect("looked at above");
            self.finish_registering(registering, reached && engine_free);
        }
    }

    fn land_frames(&mut self, now: Instant) {
        loop {
            let Some(ring) = self.frames.indirect.as_ref() else { return };
            let Some(front) = ring.landing.front() else { return };
            let reached = self.targets_reached(&front.targets);
            if !reached && (self.is_paused() || now < front.deadline) {
                return;
            }
            let slot = front.slot;
            let in_memory = self.frames.ring.as_ref().is_some_and(|ring| !ring.memory.is_empty());
            // The copy engine does one thing at a time. A copy to the screen may have it for a moment.
            if reached && in_memory && self.copy_engine_busy() {
                return;
            }
            let (copied, is_async) = if !reached || !in_memory {
                (true, false)
            } else {
                match self.start_slot_copy_maybe_async(slot, now) {
                    Some(true) => (true, true),
                    Some(false) => (true, false),
                    None => (false, false),
                }
            };
            // In rows the frame is the viewer's as it lies in the guest's slot, with no copy.
            let tiled = self.frames.ring.as_ref().is_some_and(|ring| ring.tiling.is_some());
            let copied = copied || (tiled && self.fall_back_to_rows());
            let frames = &mut self.frames;
            let (Some(indirect), Some(ring)) = (frames.indirect.as_mut(), frames.ring.as_mut()) else {
                return;
            };
            let generation = ring.generation;
            let Some(landing) = indirect.landing.pop_front() else { return };
            if reached && !copied {
                ring.slots.abandoned(landing.slot);
                frames.complain("a frame couldn't be copied into the viewer's own slot");
            } else if reached {
                frames.sequence += 1;
                let replaced = ring.slots.finished(landing.slot, frames.sequence);
                indirect.light[landing.slot as usize] = Some(landing.light);
                if !indirect.landed {
                    indirect.landed = true;
                    log::info!("the ring's first frame took {:?}", now - indirect.opened_at);
                }
                frames.counts.copied += 1;
                frames.counts.replaced += u64::from(replaced);
                if !is_async {
                    self.signal_sync_ready(generation, landing.slot);
                }
            } else {
                ring.slots.abandoned(landing.slot);
                log::warn!("a frame from the display driver never finished");
            }
        }
    }

    /// The display driver's next frame is finished and waits only for the copy engine, to be copied
    /// into a viewer's slot in memory.
    pub(super) fn frame_wants_copy_engine(&self) -> bool {
        let in_memory = self.frames.ring.as_ref().is_some_and(|ring| !ring.memory.is_empty());
        let front = self.frames.indirect.as_ref().and_then(|ring| ring.landing.front());
        in_memory && front.is_some_and(|front| self.targets_reached(&front.targets))
    }

    /// Gives a viewer, and a mirror, its own descriptors for the guest's buffers.
    fn export_for_viewer(&mut self) {
        let wanted = self.frames.watched()
            && self.frames.indirect.as_ref().is_some_and(|ring| ring.needs_export && !ring.export_refused);
        if !wanted {
            return;
        }
        // Slots in the guest's own pages aren't the card's to hand out, so their frames are copied
        // into slots made for the viewer: on the card, or in memory here if it asked for that.
        let in_guest_pages = self.frames.indirect.as_ref().is_some_and(|ring| {
            let locked = |slot: &GuestSlot| {
                self.allocations.get(&slot.allocation).is_some_and(|found| found.guest_address.is_some())
            };
            ring.slots.iter().any(locked)
        });
        // A mirror that can't take the viewer's own slots gets the guest's, which those are copied
        // from. Slots in the guest's pages cannot be exported directly to either client.
        if self.frames.wants_memory() || in_guest_pages {
            // With `apart` it's the viewer that wants memory, and the mirror is on the card.
            let apart = !in_guest_pages && self.frames.mirror && !self.frames.mirror_facts.wants_memory;
            self.make_viewer_slots(None, apart);
            return;
        }
        // NVIDIA's EGL takes 10-bit frames in rows only as external images, which GNOME can't draw. A
        // viewer that takes the card's tiles gets slots of its own laid out in them, and a copy of
        // each frame as it lands. A mirror that takes them too shares the slots.
        let tiles_wanted = self.frames.viewer_facts.takes_ring_tiling && !self.frames.tiles_failed;
        if let Some(tiling) = self.backend.ring_tiling().filter(|_| tiles_wanted) {
            let apart = self.frames.mirror && !self.frames.mirror_facts.takes_ring_tiling;
            if self.make_viewer_slots(Some(tiling), apart) {
                return;
            }
            self.give_up_on_tiles("its slots couldn't be made");
        }
        let Some(indirect) = self.frames.indirect.as_ref() else { return };
        let slots = indirect.slots.clone();
        let buffers: Result<Vec<OwnedFd>, BackendError> =
            slots.iter().map(|slot| self.backend.export_memory(slot.memory, slot.size)).collect();
        let frames = &mut self.frames;
        let (Some(indirect), Some(ring)) = (frames.indirect.as_mut(), frames.ring.as_mut()) else { return };
        match buffers {
            Ok(buffers) => {
                ring.share(buffers, frames.mirror);
                indirect.needs_export = false;
            }
            Err(error) => {
                log::warn!("the display driver's slots can't be exported: {error}");
                indirect.export_refused = true;
            }
        }
    }

    /// Slots of the viewer's own, one for each of the guest's, which each frame is copied into as it
    /// lands. They're in memory here for a viewer whose screen is on another GPU, which can't take the
    /// card's buffers, or on the card: in `tiling`, or in rows when the guest's own slots lie in its
    /// pages and so can't be handed out. A frame that's already waiting is copied now, as a
    /// still desktop sends no more.
    ///
    /// A mirror shares them, or with `apart` gets the guest's own slots, as it can't take these. A
    /// frame is whole in those once it has landed, so nothing is copied for it.
    ///
    /// Says whether the viewer has them. Slots in memory that can't be made leave it with nothing,
    /// as there's no other way to it. Tiled ones leave the caller to send the frames in rows.
    fn make_viewer_slots(&mut self, tiling: Option<RingTiling>, apart: bool) -> bool {
        let (Some(indirect), Some(ring)) = (self.frames.indirect.as_ref(), self.frames.ring.as_ref()) else {
            return false;
        };
        let sizes: Vec<u64> = indirect.slots.iter().map(|slot| slot.size).collect();
        let (space, picture) = (ring.space, ring.picture);
        let mut memory = Vec::new();
        let mut buffers = Vec::new();
        for size in sizes {
            let made = match tiling {
                Some(tiling) => self.make_tiled_slot(picture, tiling, space),
                // In memory here for a viewer that asked for that, and on the card for one that
                // takes the card's buffers.
                None => self.make_slot(size, space),
            };
            match made {
                Ok((slot, buffer)) => {
                    memory.push(slot);
                    buffers.push(buffer);
                }
                Err(error) => {
                    log::warn!("no slots of its own for the viewer: {error}");
                    memory.iter().for_each(|slot| self.free_slot(slot, space));
                    if let Some(indirect) = self.frames.indirect.as_mut().filter(|_| tiling.is_none()) {
                        indirect.export_refused = true;
                    }
                    return false;
                }
            }
        }
        let Some(ring) = self.frames.ring.as_mut() else {
            memory.iter().for_each(|slot| self.free_slot(slot, space));
            return false;
        };
        ring.memory = memory;
        ring.tiling = tiling;
        let waiting = ring.slots.pending().map(|(slot, _)| slot);
        if let Some(slot) = waiting
            && self.copy_to_memory_slot(slot) != Status::SUCCESS
        {
            if tiling.is_some() {
                self.drop_memory_slots();
                return false;
            }
            if let Some(ring) = self.frames.ring.as_mut() {
                ring.slots.abandoned(slot);
            }
        }
        let mirror = self.frames.mirror;
        let guest_slots = if apart { self.guest_slots_for_mirror() } else { None };
        if let (Some(indirect), Some(ring)) = (self.frames.indirect.as_mut(), self.frames.ring.as_mut()) {
            match (apart, guest_slots) {
                (true, Some(guest_slots)) => ring.share_apart(buffers, Some(guest_slots)),
                // Memory here will do for a mirror on the card too, as it did before.
                (true, None) if tiling.is_none() => ring.share(buffers, mirror),
                // Tiles it doesn't take would do it no good.
                (true, None) => ring.share_apart(buffers, None),
                (false, _) => ring.share(buffers, mirror),
            }
            indirect.needs_export = false;
        }
        true
    }

    /// Descriptors of the guest's own slots, for a mirror that can't take the viewer's.
    fn guest_slots_for_mirror(&mut self) -> Option<Vec<OwnedFd>> {
        let slots = self.frames.indirect.as_ref()?.slots.clone();
        let buffers: Result<Vec<OwnedFd>, BackendError> =
            slots.iter().map(|slot| self.backend.export_memory(slot.memory, slot.size)).collect();
        match buffers {
            Ok(buffers) => Some(buffers),
            Err(error) => {
                log::warn!("the guest's slots can't be exported for the mirror: {error}");
                None
            }
        }
    }

    /// The card's tiles didn't work out, so this viewer and every later one gets its frames in
    /// rows, as a viewer that never asked for tiles does. It's said once, for a report.
    fn give_up_on_tiles(&mut self, why: &str) {
        log::warn!("no frames in the card's tiles from here on, as {why}: they go in rows");
        self.frames.tiles_failed = true;
    }

    /// A copy into a tiled slot failed with the viewer already holding the tiled buffers. They go,
    /// and it gets the guest's own in rows under a new generation, as a new viewer would. A mirror on
    /// the guest's own slots keeps the one it holds.
    fn fall_back_to_rows(&mut self) -> bool {
        self.give_up_on_tiles("a frame couldn't be copied into them");
        let lasting = self.lasting_holds(super::frame_ring::Staying::BOTH);
        self.drop_memory_slots();
        self.keep_ring_for_next_viewer(lasting);
        true
    }

    /// The viewer's own slots go. Drain any in-flight async copy before freeing them.
    pub(super) fn drop_memory_slots(&mut self) {
        self.drain_async_ring_copy();
        let Some(ring) = self.frames.ring.as_mut() else { return };
        ring.tiling = None;
        let (memory, space) = (std::mem::take(&mut ring.memory), ring.space);
        memory.iter().for_each(|slot| self.free_slot(slot, space));
    }

    /// Starts copying a guest slot to the viewer's own slot. When explicit sync is active and the
    /// GPU starts the copy asynchronously, returns `Some(true)` WITHOUT blocking the daemon thread
    /// (`poll_async_ring_copy` will signal the DRM acquire timeline point on GPU completion).
    /// Returns `Some(false)` when completed synchronously, or `None` on failure.
    fn start_slot_copy_maybe_async(&mut self, slot: u32, now: Instant) -> Option<bool> {
        let (Some(indirect), Some(ring)) = (self.frames.indirect.as_ref(), self.frames.ring.as_ref()) else {
            return None;
        };
        let (Some(guest), Some(host)) = (indirect.slots.get(slot as usize), ring.memory.get(slot as usize))
        else {
            return None;
        };
        let (allocation, slot_address, picture, own_space, tiling, generation, has_sync) = (
            guest.allocation,
            host.address,
            ring.picture,
            ring.space,
            ring.tiling,
            ring.generation,
            ring.sync.is_some(),
        );
        let source_address = self.surface_address(allocation).ok()?;
        let source = SurfaceShape {
            width: picture.width,
            height: picture.height,
            format: 0,
            pitch: picture.pitch,
            tiling: None,
            refresh: (0, 1),
            samples: (1, 0),
            colour: 0,
        };
        let copy = SlotCopy {
            source,
            source_address,
            slot_address,
            slot_pitch: picture.pitch,
            width: picture.width,
            height: picture.height,
            own_space,
            slot_tiling: tiling.map(|tiling| tiling.block),
        };
        match self.backend.start_slot_copy(&mut services!(self), &copy) {
            StagingStart::Running if has_sync => {
                self.track_async_ring_copy(generation, slot, now);
                Some(true)
            }
            StagingStart::Running => (self.wait_for_copy() == Status::SUCCESS).then_some(false),
            StagingStart::Finished(status) => (status == Status::SUCCESS).then_some(false),
        }
    }

    /// Copies the frame in one of the guest's slots to the viewer's own slot synchronously (used
    /// during initial ring export before sync timelines are sent).
    fn copy_to_memory_slot(&mut self, slot: u32) -> Status {
        let (Some(indirect), Some(ring)) = (self.frames.indirect.as_ref(), self.frames.ring.as_ref()) else {
            return Status::UNSUCCESSFUL;
        };
        let (Some(guest), Some(host)) = (indirect.slots.get(slot as usize), ring.memory.get(slot as usize))
        else {
            return Status::UNSUCCESSFUL;
        };
        let (allocation, slot_address, picture, own_space, tiling) =
            (guest.allocation, host.address, ring.picture, ring.space, ring.tiling);
        let Ok(source_address) = self.surface_address(allocation) else { return Status::UNSUCCESSFUL };
        let source = SurfaceShape {
            width: picture.width,
            height: picture.height,
            format: 0,
            pitch: picture.pitch,
            tiling: None,
            refresh: (0, 1),
            samples: (1, 0),
            colour: 0,
        };
        let copy = SlotCopy {
            source,
            source_address,
            slot_address,
            slot_pitch: picture.pitch,
            width: picture.width,
            height: picture.height,
            own_space,
            slot_tiling: tiling.map(|tiling| tiling.block),
        };
        match self.backend.start_slot_copy(&mut services!(self), &copy) {
            StagingStart::Running => self.wait_for_copy(),
            StagingStart::Finished(status) => status,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_that_cant_be_made_says_what_each_buffer_began_with() {
        let mut stamped = [0; STAMP_SIZE];
        stamped[..4].copy_from_slice(b"GHOU");
        let said = what_was_read(&[(0x4007_da40, stamped), (0x4007_dac0, [0; STAMP_SIZE])]);
        assert_eq!(
            said,
            "read 0x4007da40 starts 47484f55000000000000000000000000, \
             0x4007dac0 starts 00000000000000000000000000000000"
        );
        assert_eq!(what_was_read(&[]), "no buffer of the right size to read");
    }
}
