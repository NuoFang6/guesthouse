//! The frame ring's state: the ring in use, the ones on their way out, and how far behind the
//! screen it is.
//!
//! A ring exists only while a viewer or a mirror is here, so a guest with nobody watching pays
//! nothing, and each viewer gets buffers of its own. The ring is made and closed from the main loop,
//! never during a copy to the screen. So a frame that finds no ring is skipped, and remembered as
//! being behind.
//!
//! A mirror shares the viewer's ring and frames, and holds one slot at most. It takes that slot only
//! from a ring with one to spare, so the viewer and the guest have as many as they had without it.
//! Its buffers are the viewer's, or, when the viewer has slots of its own on the display driver's
//! ring that the mirror can't take, the guest's own slots, which those are copied from.

use super::Cursor;
use super::IndirectRing;
use super::Registering;
use super::{Picture, Slots};
use guesthouse_backend::syncobj::RingSyncPair;
use guesthouse_backend::{MemoryId, RingTiling, SpaceId, SurfaceShape};
use guesthouse_messages::adapter::DisplayMode;
use guesthouse_messages::indirect::{Look, RingName};
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

/// A viewer can hold three, one more is the newest, and the next frame needs one to go in.
pub(crate) const RING_SLOTS: u32 = 5;
/// What a mirror may hold, on top of [`RING_SLOTS`].
pub(crate) const MIRROR_SLOTS: u32 = 1;
/// How long the screen must have been still before the ring catches up by itself. A guest that's
/// drawing brings the next frame sooner than this, and that's the cheaper way to catch up.
const STILL_FOR: Duration = Duration::from_millis(20);

/// One slot's memory. These are the daemon's, and no message from the guest can name them.
#[derive(Debug)]
pub(crate) struct SlotMemory {
    pub memory: MemoryId,
    /// What the backend really gave, which is what's mapped.
    pub size: u64,
    pub address: u64,
    /// Where it is in this process, for a slot in memory here rather than on the card.
    pub host_address: Option<u64>,
}

/// Per-ring DRM timeline syncobjs (acquire + release) for explicit sync.
#[derive(Debug)]
pub(crate) struct RingSyncState {
    pub pair: RingSyncPair,
    pub unsent: Option<(OwnedFd, OwnedFd)>,
    pub next_point: u64,
    pub slot_points: Vec<Option<(u64, u64)>>,
}

impl RingSyncState {
    pub fn new(pair: RingSyncPair, fds: (OwnedFd, OwnedFd), slots: u32) -> Self {
        Self { pair, unsent: Some(fds), next_point: 0, slot_points: vec![None; slots as usize] }
    }

    pub fn alloc_points(&mut self, slot: u32) -> (u64, u64) {
        self.next_point = self.next_point.wrapping_add(1).max(1);
        let acq = self.next_point;
        self.next_point = self.next_point.wrapping_add(1).max(1);
        let rel = self.next_point;
        if let Some(entry) = self.slot_points.get_mut(slot as usize) {
            *entry = Some((acq, rel));
        }
        (acq, rel)
    }
}

/// An asynchronous GPU ring copy currently running on the card's copy engine; its acquire point
/// is signaled as soon as `poll_staging_copy` reports completion. Its frame can leave for the
/// viewer before that, as the viewer's sync point waits for it, but not for a mirror.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AsyncCopyInFlight {
    pub generation: u32,
    /// The slot it writes.
    pub slot: u32,
    pub acquire_point: u64,
}

/// A ring that exists.
#[derive(Debug)]
pub(crate) struct LiveRing {
    pub generation: u32,
    pub picture: Picture,
    pub look: Look,
    pub slot_size: u64,
    pub space: SpaceId,
    pub memory: Vec<SlotMemory>,
    /// The tiles the viewer's own slots in `memory` are laid out in. `None` for rows.
    pub tiling: Option<RingTiling>,
    pub slots: Slots,
    /// The buffers, until the sink has taken them.
    pub unsent: Option<Vec<OwnedFd>>,
    /// The mirror's own descriptors for the same buffers, until it has taken them.
    pub mirror_unsent: Option<Vec<OwnedFd>>,
    /// The mirror has this ring's buffers, so its frames can follow.
    pub mirror_shared: bool,
    /// The mirror's buffers are the guest's own slots, in rows, as it can't take the viewer's own
    /// slots in `memory`. A frame is whole in the guest's slot once it has landed.
    pub mirror_apart: bool,
    /// Explicit sync timelines for this ring generation, when negotiated with the viewer.
    pub sync: Option<RingSyncState>,
}

impl LiveRing {
    /// Hands out new buffers: these to the viewer, and descriptors of their own to a mirror.
    pub fn share(&mut self, buffers: Vec<OwnedFd>, mirror: bool) {
        self.mirror_shared = false;
        self.mirror_unsent = None;
        self.mirror_apart = false;
        if mirror {
            match buffers.iter().map(OwnedFd::try_clone).collect() {
                Ok(copies) => self.mirror_unsent = Some(copies),
                Err(error) => log::warn!("the mirror gets no frames from this ring: {error}"),
            }
        }
        self.unsent = Some(buffers);
    }

    /// Hands out new buffers to the viewer, and the guest's own slots to the mirror, which can't
    /// take the viewer's. Without those the mirror gets no frames from this ring.
    pub fn share_apart(&mut self, buffers: Vec<OwnedFd>, guest_slots: Option<Vec<OwnedFd>>) {
        self.mirror_shared = false;
        self.mirror_unsent = guest_slots;
        self.mirror_apart = true;
        self.unsent = Some(buffers);
    }

    /// The tiles the mirror's frames are laid out in: the viewer's, unless it has the guest's slots.
    pub fn mirror_tiling(&self) -> Option<RingTiling> {
        if self.mirror_apart { None } else { self.tiling }
    }

    /// Whether the slots are in memory here, which a viewer reads as soon as a frame comes.
    pub fn in_memory(&self) -> bool {
        self.memory.iter().any(|slot| slot.host_address.is_some())
    }
}

/// A slot a copy is writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlotInFlight {
    pub generation: u32,
    pub slot: u32,
}

/// The surface the guest's screen went to last, which always holds the whole picture.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Screen {
    pub staging: u32,
    pub surface: SurfaceShape,
    pub copied_at: Instant,
}

/// What became of the frames, to show in the log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameCounts {
    /// Frames that reached a slot.
    pub copied: u64,
    /// Frames that left for the viewer.
    pub sent: u64,
    /// Frames that found no free slot.
    pub skipped: u64,
    /// Frames replaced by a newer one before they could leave.
    pub replaced: u64,
    /// Frames that left for the mirror.
    pub mirrored: u64,
}

/// What a viewer said it can do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewerFacts {
    /// It can show HDR, as well as the SDR every viewer can.
    pub shows_hdr: bool,
    /// 0 if not known.
    pub refresh_millihertz: u32,
    /// 0 if not known.
    pub peak_nits: u32,
    /// Its screen is on another GPU, so it wants its frames in memory here.
    pub wants_memory: bool,
    /// It takes frames laid out in the card's tiles, as [`Backend::ring_tiling`] names them.
    ///
    /// [`Backend::ring_tiling`]: guesthouse_backend::Backend::ring_tiling
    pub takes_ring_tiling: bool,
}

/// See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct ScreenFrames {
    pub viewer: bool,
    pub viewer_facts: ViewerFacts,
    /// The guest's display driver is the screen. Copies to the old screen are ignored meanwhile.
    pub indirect: Option<IndirectRing>,
    pub registering: Option<Registering>,
    /// The mode the display driver's newest ring showed. Each mode change closes the ring and opens the
    /// next one a moment later, and the current display mode query is answered with this meanwhile.
    pub display_mode: Option<DisplayMode>,
    pub cursor: Cursor,
    /// The viewer draws the cursor itself.
    pub viewer_wants_cursor: bool,
    /// The viewer supports `wp_linux_drm_syncobj_v1` explicit sync timelines.
    pub viewer_wants_sync: bool,
    /// A mirror has said hello: a second viewer, which only watches.
    pub mirror: bool,
    pub mirror_facts: ViewerFacts,
    /// The mirror draws the cursor itself whenever the viewer has it left out of the frames.
    pub mirror_wants_cursor: bool,
    /// Async GPU copy currently running into a ring slot (signaled on completion).
    pub async_copy: Option<AsyncCopyInFlight>,
    pub ring: Option<LiveRing>,
    /// Rings to close, once nothing is writing them.
    pub retired: Vec<LiveRing>,
    pub screen: Option<Screen>,
    /// The ring doesn't have the newest picture.
    pub behind: bool,
    pub generation: u32,
    pub sequence: u64,
    /// A picture no ring could be made for, which isn't worth trying again.
    pub refused: Option<Picture>,
    /// The card's tiles failed a viewer once, so every viewer gets its frames in rows.
    pub tiles_failed: bool,
    /// One complaint for each ring is enough.
    pub complained: bool,
    pub counts: FrameCounts,
}

impl ScreenFrames {
    /// Whether a viewer or a mirror is here, which is what a ring is made for.
    pub fn watched(&self) -> bool {
        self.viewer || self.mirror
    }

    /// Only the primary viewer chooses placement while connected. A mirror can choose
    /// host memory for a ring of its own when there is no viewer.
    pub fn wants_memory(&self) -> bool {
        self.watched() && self.shown_on().wants_memory
    }

    /// What the guest is told of the screen it's shown on: the viewer's, or the mirror's when it's alone.
    pub fn shown_on(&self) -> ViewerFacts {
        if !self.viewer && self.mirror { self.mirror_facts } else { self.viewer_facts }
    }

    /// The slots of a ring made here, one more while a mirror may hold one.
    pub fn ring_slots(&self) -> u32 {
        if self.mirror { RING_SLOTS + MIRROR_SLOTS } else { RING_SLOTS }
    }

    /// Whether the mirror may hold a slot of this ring: the slots the viewer and the guest need are
    /// left whatever it holds, or there's no viewer.
    pub fn mirror_may_hold(&self, ring: &LiveRing) -> bool {
        !self.viewer || ring.slots.count() >= RING_SLOTS + MIRROR_SLOTS
    }

    /// Whether the mirror can show a look.
    pub fn mirror_can_show(&self, look: Look) -> bool {
        look == Look::SDR || self.mirror_facts.shows_hdr
    }

    /// Whether the viewer gets explicit sync for this ring: it asked, and the slots are on the card,
    /// whatever a mirror wants. A slot in memory is read as soon as its frame comes, and with sync a
    /// frame can leave before its copy has ended.
    pub fn sync_wanted(&self, ring: &LiveRing) -> bool {
        self.viewer_wants_sync && !self.viewer_facts.wants_memory && !ring.in_memory()
    }

    /// Whether the main loop has anything to do here.
    pub fn has_work(&self) -> bool {
        self.watched()
            || !self.retired.is_empty()
            || self.registering.is_some()
            || self.indirect.is_some()
            || self.async_copy.is_some()
    }

    /// Moves the waits for the guest's frames later by `by`, after a pause of the VM.
    pub fn shift_deadlines(&mut self, by: Duration) {
        if let Some(registering) = &mut self.registering {
            crate::pending::later(&mut registering.deadline, by);
        }
        if let Some(ring) = &mut self.indirect {
            ring.landing.iter_mut().for_each(|landing| crate::pending::later(&mut landing.deadline, by));
        }
    }

    /// The guest is waiting, or a frame is on its way out.
    pub fn is_urgent(&self) -> bool {
        self.registering.is_some()
            || self.async_copy.is_some()
            || self.indirect.as_ref().is_some_and(|ring| !ring.landing.is_empty())
    }

    pub fn owns_ring(&self, process: u32, name: RingName) -> bool {
        self.indirect.as_ref().is_some_and(|ring| ring.owner == process && ring.name == name)
    }

    /// Whether this viewer can show a look.
    pub fn viewer_can_show(&self, look: Look) -> bool {
        look == Look::SDR || self.viewer_facts.shows_hdr
    }

    /// The guest's screen has a new frame. A new size means the ring in use is the wrong one.
    pub fn screen_copied(&mut self, staging: u32, surface: SurfaceShape, now: Instant) {
        self.screen = Some(Screen { staging, surface, copied_at: now });
        let wrong_size = |ring: &LiveRing| Some(ring.picture) != Picture::of(&surface);
        if self.ring.as_ref().is_some_and(wrong_size) {
            self.retire_ring();
        }
    }

    pub fn retire_ring(&mut self) {
        self.behind = true;
        self.retired.extend(self.ring.take());
    }

    /// The picture a ring should be made for now, if it should.
    pub fn wanted_ring(&self) -> Option<Picture> {
        if !self.watched() || self.ring.is_some() || self.indirect.is_some() {
            return None;
        }
        let picture = Picture::of(&self.screen?.surface)?;
        (self.refused != Some(picture)).then_some(picture)
    }

    fn can_catch_up(&self) -> bool {
        let free = |ring: &LiveRing| ring.slots.has_free();
        self.watched() && self.behind && self.indirect.is_none() && self.ring.as_ref().is_some_and(free)
    }

    /// Whether the ring should fetch the picture for itself, as no frame is coming to bring it.
    pub fn should_catch_up(&self, now: Instant) -> bool {
        let still = |screen: Screen| now.saturating_duration_since(screen.copied_at) >= STILL_FOR;
        self.can_catch_up() && self.screen.is_some_and(still)
    }

    /// Whether the main loop must look again soon, with nothing else to wake it.
    pub fn wants_a_look(&self) -> bool {
        self.wanted_ring().is_some() || self.can_catch_up()
    }

    /// The ring of this generation, whether in use or on its way out.
    pub fn ring_of(&mut self, generation: u32) -> Option<&mut LiveRing> {
        let mut rings = self.ring.iter_mut().chain(&mut self.retired);
        rings.find(|ring| ring.generation == generation)
    }

    pub fn is_current(&self, generation: u32) -> bool {
        self.ring.as_ref().is_some_and(|ring| ring.generation == generation)
    }

    /// Says something once for each ring, so a card that refuses every frame doesn't fill the log.
    pub fn complain(&mut self, text: &str) {
        if !std::mem::replace(&mut self.complained, true) {
            log::warn!("{text}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface(width: u32) -> SurfaceShape {
        SurfaceShape {
            width,
            height: 480,
            format: 21,
            pitch: width * 4,
            tiling: None,
            refresh: (60, 1),
            samples: (1, 0),
            colour: 0,
        }
    }

    fn ring(generation: u32, width: u32) -> LiveRing {
        LiveRing {
            generation,
            picture: Picture::of(&surface(width)).unwrap(),
            look: Look::SDR,
            slot_size: 0x10000,
            space: SpaceId(1),
            memory: Vec::new(),
            tiling: None,
            slots: Slots::new(RING_SLOTS),
            unsent: None,
            mirror_unsent: None,
            mirror_shared: false,
            mirror_apart: false,
            sync: None,
        }
    }

    #[test]
    fn nobody_watching_means_no_ring_is_wanted() {
        let mut frames = ScreenFrames::default();
        frames.screen_copied(1, surface(640), Instant::now());
        assert_eq!(frames.wanted_ring(), None);
        assert!(!frames.has_work());
        frames.viewer = true;
        assert!(frames.wanted_ring().is_some());
    }

    #[test]
    fn a_viewer_waits_for_a_screen_to_size_the_ring_by() {
        let frames = ScreenFrames { viewer: true, ..ScreenFrames::default() };
        assert_eq!(frames.wanted_ring(), None);
    }

    #[test]
    fn a_new_size_retires_the_ring_and_the_same_size_keeps_it() {
        let mut frames = ScreenFrames { viewer: true, ..ScreenFrames::default() };
        frames.ring = Some(ring(1, 640));
        frames.screen_copied(1, surface(640), Instant::now());
        assert!(frames.ring.is_some());
        frames.screen_copied(2, surface(640), Instant::now());
        assert!(frames.ring.is_some(), "another surface of the same size is the same screen");
        frames.screen_copied(2, surface(800), Instant::now());
        assert!(frames.ring.is_none());
        assert_eq!(frames.retired.len(), 1);
        assert!(frames.behind);
    }

    #[test]
    fn a_picture_that_failed_is_not_tried_again() {
        let mut frames = ScreenFrames { viewer: true, ..ScreenFrames::default() };
        frames.screen_copied(1, surface(640), Instant::now());
        frames.refused = frames.wanted_ring();
        assert_eq!(frames.wanted_ring(), None);
        frames.screen_copied(1, surface(800), Instant::now());
        assert!(frames.wanted_ring().is_some(), "another size might work");
    }

    #[test]
    fn the_ring_catches_up_only_on_a_still_screen() {
        let mut frames = ScreenFrames { viewer: true, behind: true, ..ScreenFrames::default() };
        let start = Instant::now();
        frames.ring = Some(ring(1, 640));
        frames.screen_copied(1, surface(640), start);
        assert!(!frames.should_catch_up(start));
        assert!(frames.wants_a_look());
        assert!(frames.should_catch_up(start + STILL_FOR));
    }

    fn slot_memory(host_address: Option<u64>) -> SlotMemory {
        SlotMemory { memory: MemoryId(1), size: 0x10000, address: 0x1_0000_0000, host_address }
    }

    #[test]
    fn the_viewers_explicit_sync_stays_beside_a_mirror_while_its_slots_are_on_the_card() {
        let mut frames = ScreenFrames { viewer: true, viewer_wants_sync: true, ..ScreenFrames::default() };
        let mut card = ring(1, 640);
        card.memory.push(slot_memory(None));
        assert!(frames.sync_wanted(&ring(1, 640)), "the guest's own slots");
        assert!(frames.sync_wanted(&card), "slots of the viewer's own on the card");
        frames.mirror = true;
        assert!(frames.sync_wanted(&card), "a mirror changes nothing");
        frames.viewer_wants_sync = false;
        assert!(!frames.sync_wanted(&card), "it didn't ask");
    }

    #[test]
    fn slots_in_memory_get_no_explicit_sync_whoever_wanted_them() {
        let mut memory = ring(1, 640);
        memory.memory.push(slot_memory(Some(0x7000_0000)));
        let mut frames = ScreenFrames { viewer: true, viewer_wants_sync: true, ..ScreenFrames::default() };
        assert!(!frames.sync_wanted(&memory), "a mirror wanted them, or one that has gone did");
        frames.viewer_facts.wants_memory = true;
        assert!(!frames.sync_wanted(&ring(1, 640)), "the viewer wants them, and will have them");
    }

    #[test]
    fn a_retired_ring_is_still_found_by_its_generation() {
        let mut frames = ScreenFrames { ring: Some(ring(2, 640)), ..ScreenFrames::default() };
        frames.retired.push(ring(1, 800));
        assert!(frames.ring_of(1).is_some());
        assert!(frames.ring_of(2).is_some());
        assert!(frames.ring_of(3).is_none());
        assert!(!frames.is_current(1));
        assert!(frames.is_current(2));
    }
}
