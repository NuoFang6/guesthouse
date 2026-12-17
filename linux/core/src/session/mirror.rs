//! The mirror in the session: a second viewer that only watches, for a program of the user's that
//! shows the guest's screen itself. It shares the viewer's ring and frames, or has the ring alone
//! when no viewer is here, holds one slot at most, and is never waited for: a frame that finds it
//! holding its slot, or its socket full, is a frame it misses. It sends nothing to the guest, and
//! gets no explicit sync: its frame leaves once the copy into the slot has ended.

use super::Session;
use super::frame_ring::Staying;
use crate::frames::{AsyncCopyInFlight, Delivery, Frame, FrameRing, FrameSink, ViewerFacts};
use guesthouse_backend::{Backend, GuestMemory};
use std::os::fd::AsFd;

impl<B: Backend, M: GuestMemory> Session<B, M> {
    /// A mirror has said hello. It shares the viewer's ring, whose buffers have gone out already,
    /// so the ring is made again, for both and with the slot the mirror may hold.
    /// Refuse an incompatible request before disturbing the viewer's existing ring.
    pub fn mirror_arrived(&mut self, facts: ViewerFacts) -> bool {
        if self.frames.viewer && facts.wants_memory && !self.frames.viewer_facts.wants_memory {
            log::info!("refusing a host-memory mirror while the viewer uses GPU buffers");
            return false;
        }
        self.frames.mirror = true;
        self.frames.mirror_facts = facts;
        self.frames.mirror_wants_cursor = false;
        self.frames.refused = None;
        if self.frames.ring.is_some() {
            self.renew_ring(Staying::VIEWER);
        }
        true
    }

    /// The mirror draws the cursor whenever the viewer has the guest leave it out of the frames. It
    /// never changes whether the guest does.
    pub fn mirror_wants_cursor(&mut self) {
        self.frames.mirror_wants_cursor = true;
        self.frames.cursor.send_again_to_mirror();
    }

    /// A new primary viewer may have displaced a host-memory-only mirror.
    pub fn mirror_active(&self) -> bool {
        self.frames.mirror
    }

    /// A remaining viewer keeps its ring. With nobody left the ring can go.
    pub fn mirror_left(&mut self) {
        self.frames.mirror = false;
        self.frames.mirror_facts = ViewerFacts::default();
        self.frames.mirror_wants_cursor = false;
        self.frames.cursor.mirror_shows = false;
        if let Some(ring) = self.frames.ring.as_mut() {
            ring.slots.mirror_gone();
            ring.mirror_unsent = None;
            ring.mirror_shared = false;
        }
        if !self.frames.viewer {
            self.renew_ring(Staying::NOBODY);
            self.frames.behind = false;
        }
        log::info!("the mirror has gone: {:?}", self.frames.counts);
    }

    /// The mirror is done with its slot: one of this ring, or one it still held of an older ring
    /// whose slots outlived it. Anything else changes nothing, as with the viewer's.
    pub fn mirror_released(&mut self, generation: u32, slot: u32) {
        let Some(ring) = self.frames.ring.as_mut() else {
            log::debug!("the mirror released slot {slot} of ring {generation}, which has gone");
            return;
        };
        if ring.generation != generation {
            if ring.slots.mirror_released_from(generation, slot).is_err() {
                log::debug!("the mirror released slot {slot} of ring {generation}, which has gone");
            }
            return;
        }
        if ring.slots.mirror_released(slot).is_err() {
            log::warn!("the mirror released slot {slot}, which it doesn't have");
        }
    }

    /// Offers the mirror what's waiting for it: the ring, the newest frame it hasn't had, and the
    /// cursor. The main loop calls this after [`Session::offer_frames`], so the viewer goes first.
    pub fn offer_mirror(&mut self, sink: &mut dyn FrameSink) {
        if !self.frames.mirror {
            return;
        }
        let mut delivery = self.deliver_mirror_ring(sink);
        if delivery == Delivery::Sent {
            delivery = self.deliver_mirror_frame(sink);
        }
        if delivery != Delivery::Gone && self.frames.mirror_wants_cursor {
            delivery = self.deliver_mirror_cursor(sink);
        }
        if delivery == Delivery::Gone {
            self.mirror_left();
        }
    }

    /// [`Delivery::Sent`] means the mirror has the ring, and frames can follow.
    fn deliver_mirror_ring(&mut self, sink: &mut dyn FrameSink) -> Delivery {
        if self.frames.indirect.as_ref().is_some_and(|ring| ring.needs_export) {
            return Delivery::NotNow;
        }
        let spare = self.frames.ring.as_ref().is_some_and(|ring| self.frames.mirror_may_hold(ring));
        let Some(ring) = self.frames.ring.as_mut() else { return Delivery::NotNow };
        if let Some(buffers) = &ring.mirror_unsent {
            let shared =
                FrameRing { generation: ring.generation, slots: ring.slots.count(), size: ring.slot_size };
            let borrowed: Vec<_> = buffers.iter().map(AsFd::as_fd).collect();
            let delivery = sink.ring_opened(&shared, &borrowed);
            if delivery != Delivery::Sent {
                return delivery;
            }
            ring.mirror_unsent = None;
            ring.mirror_shared = true;
            if !spare {
                log::info!(
                    "ring {}: its {} slots leave none for the mirror while the viewer is here",
                    shared.generation,
                    shared.slots
                );
            }
        }
        if ring.mirror_shared { Delivery::Sent } else { Delivery::NotNow }
    }

    fn deliver_mirror_frame(&mut self, sink: &mut dyn FrameSink) -> Delivery {
        let Some(ring) = self.frames.ring.as_ref() else { return Delivery::NotNow };
        if !self.frames.mirror_may_hold(ring) || !self.frames.mirror_can_show(ring.look) {
            return Delivery::NotNow;
        }
        let Some((slot, sequence)) = ring.slots.for_mirror() else { return Delivery::NotNow };
        // The viewer's explicit sync lets a frame leave while the copy into its slot is under way, as
        // its sync point waits for the copy. A mirror reads the slot as soon as the frame comes, unless
        // it has the guest's own slots, which that copy reads.
        let copying = |copy: AsyncCopyInFlight| copy.generation == ring.generation && copy.slot == slot;
        if !ring.mirror_apart && self.frames.async_copy.is_some_and(copying) {
            return Delivery::NotNow;
        }
        let light = self.frames.indirect.as_ref().and_then(|indirect| indirect.light[slot as usize]);
        let frame = Frame {
            generation: ring.generation,
            slot,
            sequence,
            picture: ring.picture,
            look: ring.look,
            light,
            tiling: ring.mirror_tiling(),
            sync_points: None,
        };
        let delivery = sink.frame_ready(&frame);
        if delivery == Delivery::Sent
            && let Some(ring) = self.frames.ring.as_mut()
        {
            ring.slots.mirrored(slot, sequence);
            self.frames.counts.mirrored += 1;
        }
        delivery
    }

    /// The cursor is in the frames unless the viewer draws it, so the mirror hears of it only then,
    /// and that it's hidden once it's back in the frames.
    fn deliver_mirror_cursor(&mut self, sink: &mut dyn FrameSink) -> Delivery {
        let in_frames = !self.frames.viewer_wants_cursor;
        let cursor = &mut self.frames.cursor;
        if in_frames {
            if cursor.mirror_shows {
                let delivery = sink.cursor_moved(&cursor.hidden());
                if delivery != Delivery::Sent {
                    return delivery;
                }
                cursor.mirror_shows = false;
            }
            return Delivery::Sent;
        }
        if cursor.mirror_shape_unsent
            && let Some(shape) = &cursor.shape
        {
            let delivery = sink.cursor_shape(shape);
            if delivery != Delivery::Sent {
                return delivery;
            }
            cursor.mirror_shape_unsent = false;
        }
        if cursor.mirror_position_unsent
            && let Some(position) = cursor.position
        {
            let delivery = sink.cursor_moved(&position);
            if delivery != Delivery::Sent {
                return delivery;
            }
            cursor.mirror_position_unsent = false;
            cursor.mirror_shows = position.visible;
        }
        Delivery::Sent
    }
}
