//! The mirror through a session: a screen's copies and the display driver's ring with the stand-in
//! backend, and pretend sinks for the viewer and the mirror.

use super::super::indirect::{NAME, TILE_VIEWER, TILES, escape_from, registered, ring, say};
use super::super::*;
use super::{HEIGHT, WIDTH, later, present, screen};
use crate::frames::AsyncCopyInFlight;
use crate::{CursorShape, Delivery, Frame, FrameRing, FrameSink, ViewerFacts};
use guesthouse_messages::indirect::as_the_driver_sends as driver;
use guesthouse_messages::indirect::{CursorMove, CursorPiece, FrameDone, Look, Register, Stamp};
use std::os::fd::BorrowedFd;

/// What a ring made here has: the viewer's five, and the one the mirror may hold.
const MIRRORED_SLOTS: u32 = 6;
const STATUS_OK: u32 = 0;
const MOVE: CursorMove = CursorMove { monitor: 0, x: 10, y: 20, visible: true, sdr_white_nits: 80 };
const PIXELS: [u8; 64] = [7; 64];
const PIECE: CursorPiece<'static> = CursorPiece {
    monitor: 0,
    shape: 2,
    width: 4,
    height: 4,
    pitch: 16,
    hot_x: 1,
    hot_y: 1,
    total: 64,
    offset: 0,
    pixels: &PIXELS,
};

/// A sink that says what the test tells it to, and keeps what it took.
struct Sink {
    answer: Delivery,
    rings: Vec<FrameRing>,
    frames: Vec<Frame>,
    shapes: Vec<CursorShape>,
    moves: Vec<CursorMove>,
}

impl Sink {
    fn new() -> Self {
        Self {
            answer: Delivery::Sent,
            rings: Vec::new(),
            frames: Vec::new(),
            shapes: Vec::new(),
            moves: Vec::new(),
        }
    }

    fn newest(&self) -> Frame {
        *self.frames.last().expect("a frame")
    }
}

impl FrameSink for Sink {
    fn ring_opened(&mut self, ring: &FrameRing, buffers: &[BorrowedFd<'_>]) -> Delivery {
        if self.answer == Delivery::Sent {
            assert_eq!(buffers.len(), ring.slots as usize);
            self.rings.push(*ring);
        }
        self.answer
    }

    fn frame_ready(&mut self, frame: &Frame) -> Delivery {
        if self.answer == Delivery::Sent {
            self.frames.push(*frame);
        }
        self.answer
    }

    fn cursor_shape(&mut self, shape: &CursorShape) -> Delivery {
        if self.answer == Delivery::Sent {
            self.shapes.push(shape.clone());
        }
        self.answer
    }

    fn cursor_moved(&mut self, position: &CursorMove) -> Delivery {
        if self.answer == Delivery::Sent {
            self.moves.push(*position);
        }
        self.answer
    }
}

/// One turn of the main loop: the viewer first, then the mirror.
fn turn(session: &mut TestSession, viewer: &mut Sink, mirror: &mut Sink) {
    let _ = session.poll(later());
    session.offer_frames(viewer);
    session.offer_mirror(mirror);
}

/// A guest with a screen and a picture on it, which nobody watches yet.
fn drawn() -> (TestSession, (u32, u32)) {
    let mut session = session();
    let surfaces = screen(&mut session, WIDTH, HEIGHT);
    present(&mut session, surfaces);
    (session, surfaces)
}

/// A screen with the viewer and the mirror watching, each with the ring and its first frame.
fn both_watching() -> (TestSession, (u32, u32), Sink, Sink) {
    let (mut session, surfaces) = drawn();
    session.viewer_arrived();
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.frames.len(), mirror.frames.len()), (1, 1));
    (session, surfaces, viewer, mirror)
}

#[test]
fn a_mirror_alone_gets_the_ring_and_the_picture_on_the_screen() {
    let (mut session, _) = drawn();
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    assert!(viewer.rings.is_empty() && viewer.frames.is_empty(), "there's no viewer to send to");
    assert_eq!(mirror.rings.len(), 1);
    assert_eq!(mirror.rings[0].slots, MIRRORED_SLOTS);
    assert_eq!(mirror.newest().generation, mirror.rings[0].generation);
    assert_eq!(session.frame_counts().mirrored, 1);
}

#[test]
fn a_mirror_that_comes_to_a_viewers_ring_brings_a_new_one_with_a_slot_more_for_both() {
    let (mut session, surfaces) = drawn();
    session.viewer_arrived();
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    let first = viewer.rings[0];
    assert_eq!(first.slots, MIRRORED_SLOTS - 1);

    session.mirror_arrived(ViewerFacts::default());
    turn(&mut session, &mut viewer, &mut mirror);
    let shared = *viewer.rings.last().unwrap();
    assert!(shared.generation > first.generation);
    assert_eq!(shared.slots, MIRRORED_SLOTS);
    assert_eq!(mirror.rings, [shared]);
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);

    present(&mut session, surfaces);
    turn(&mut session, &mut viewer, &mut mirror);
    let (shown, mirrored) = (viewer.newest(), mirror.newest());
    assert_eq!(
        (shown.generation, shown.slot, shown.sequence),
        (mirrored.generation, mirrored.slot, mirrored.sequence)
    );
}

#[test]
fn beside_a_viewer_with_all_it_may_hold_the_mirrors_slot_costs_no_frame() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    let first = viewer.newest();
    session.slot_released(first.generation, first.slot);
    for _ in 0..3 {
        present(&mut session, surfaces);
        turn(&mut session, &mut viewer, &mut mirror);
    }
    viewer.answer = Delivery::NotNow;
    present(&mut session, surfaces);
    turn(&mut session, &mut viewer, &mut mirror);
    present(&mut session, surfaces);
    assert_eq!(
        session.frame_counts().skipped,
        0,
        "three for the viewer, the newest, the next and the mirror's"
    );
    assert_eq!(mirror.frames.len(), 1);
}

#[test]
fn a_mirror_that_never_gives_its_slot_back_costs_the_viewer_no_frame() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    for _ in 0..50 {
        present(&mut session, surfaces);
        turn(&mut session, &mut viewer, &mut mirror);
        let frame = viewer.newest();
        session.slot_released(frame.generation, frame.slot);
    }
    assert_eq!(viewer.frames.len(), 51);
    assert_eq!(mirror.frames.len(), 1, "it holds the one it has");
    assert_eq!(session.frame_counts().skipped, 0);
}

#[test]
fn a_slot_the_mirror_holds_is_never_written_until_it_gives_it_back() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    let held = mirror.newest();
    session.slot_released(held.generation, held.slot);
    for _ in 0..20 {
        present(&mut session, surfaces);
        turn(&mut session, &mut viewer, &mut mirror);
        let frame = viewer.newest();
        assert_ne!(frame.slot, held.slot);
        session.slot_released(frame.generation, frame.slot);
    }
    session.mirror_released(held.generation, held.slot);
    let mut reused = false;
    for _ in 0..MIRRORED_SLOTS * 2 {
        present(&mut session, surfaces);
        turn(&mut session, &mut viewer, &mut mirror);
        let frame = viewer.newest();
        reused |= frame.slot == held.slot;
        session.slot_released(frame.generation, frame.slot);
        let mirrored = mirror.newest();
        session.mirror_released(mirrored.generation, mirrored.slot);
    }
    assert!(reused, "once given back it comes round again");
    assert!(mirror.frames.len() > 1, "and the mirror gets frames again");
}

#[test]
fn a_mirror_that_gives_its_slot_back_gets_the_newest_frame_and_never_one_twice() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    for _ in 0..3 {
        present(&mut session, surfaces);
        turn(&mut session, &mut viewer, &mut mirror);
    }
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.newest().sequence, viewer.newest().sequence, "the frame the viewer has now");
    let now = mirror.newest();
    session.mirror_released(now.generation, now.slot);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.frames.len(), 2, "a still screen sends it nothing more");
}

#[test]
fn a_mirror_with_no_room_on_its_socket_misses_frames_and_the_viewer_none() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    mirror.answer = Delivery::NotNow;
    for _ in 0..10 {
        let shown = viewer.newest();
        present(&mut session, surfaces);
        turn(&mut session, &mut viewer, &mut mirror);
        session.slot_released(shown.generation, shown.slot);
    }
    assert_eq!(viewer.frames.len(), 11);
    mirror.answer = Delivery::Sent;
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.frames.len(), 2);
    assert_eq!(mirror.newest().sequence, viewer.newest().sequence, "the newest, not the ones it missed");
}

#[test]
fn the_mirror_going_leaves_the_viewer_its_ring() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    let rings = viewer.rings.len();
    session.mirror_left();
    present(&mut session, surfaces);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.rings.len(), rings, "no new ring");
    assert_eq!(viewer.frames.len(), 2);
    assert_eq!(mirror.frames.len(), 1);
}

#[test]
fn the_viewer_going_leaves_the_mirror_a_ring_of_its_own() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    let first = mirror.rings[0];
    session.viewer_left();
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.rings.len(), 2);
    assert!(mirror.rings[1].generation > first.generation);
    assert_eq!(mirror.newest().generation, mirror.rings[1].generation, "with the picture on the screen");
    present(&mut session, surfaces);
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.frames.len(), 3);
}

#[test]
fn a_mirror_whose_socket_has_gone_takes_its_ring_with_it_when_alone() {
    let (mut session, surfaces) = drawn();
    let blocks = session.backend().live_memory_blocks();
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    mirror.answer = Delivery::Gone;
    present(&mut session, surfaces);
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    turn(&mut session, &mut viewer, &mut mirror);
    assert!(session.frames.ring.is_none());
    assert_eq!(session.backend().live_memory_blocks(), blocks);
    assert_eq!(session.poll(later()), Waiting::Nothing, "nobody is watching");
}

#[test]
fn a_memory_viewer_can_share_with_a_memory_mirror() {
    let (mut session, _) = drawn();
    session.backend_mut().refuse_exports = true;
    session.viewer_arrived();
    session.viewer_described(IN_MEMORY);
    assert!(session.mirror_arrived(IN_MEMORY));
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.frames.len(), mirror.frames.len()), (1, 1));
    assert_eq!(session.memory().host_buffers.len(), MIRRORED_SLOTS as usize);
}

/// Has the copy that filled the waiting frame's slot still be under way, as with the viewer's explicit
/// sync, which lets the frame leave before the copy ends. Says which slot.
fn copy_still_running(session: &mut TestSession) -> u32 {
    let ring = session.frames.ring.as_ref().unwrap();
    let (generation, (slot, _)) = (ring.generation, ring.slots.pending().expect("a frame waiting"));
    session.frames.async_copy = Some(AsyncCopyInFlight { generation, slot, acquire_point: 1 });
    slot
}

#[test]
fn the_mirrors_frame_waits_for_the_copy_the_viewers_sync_point_waits_for() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    present(&mut session, surfaces);
    let slot = copy_still_running(&mut session);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.frames.len(), viewer.newest().slot), (2, slot), "the viewer's doesn't wait");
    assert_eq!(mirror.frames.len(), 1, "the mirror would read the slot at once");
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.frames.len(), 1, "the copy is still under way");

    session.backend_mut().copy_done = true;
    turn(&mut session, &mut viewer, &mut mirror);
    assert!(session.frames.async_copy.is_none());
    assert_eq!(mirror.frames.len(), 2);
    assert_eq!((mirror.newest().slot, mirror.newest().sequence), (slot, viewer.newest().sequence));
    assert_eq!(mirror.newest().sync_points, None, "it has no timelines to wait on");
}

#[test]
fn a_mirror_arriving_during_the_viewers_async_copy_frees_no_slot_before_the_copy_ends() {
    let (mut session, surfaces) = drawn();
    session.viewer_arrived();
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    present(&mut session, surfaces);
    copy_still_running(&mut session);
    let blocks = session.backend().live_memory_blocks();
    // The card ends the copy once the core looks: until then it may still be writing the slot.
    session.backend_mut().copy_done = true;
    session.mirror_arrived(ViewerFacts::default());
    assert!(session.backend().live_memory_blocks() < blocks, "the viewer's ring went");
    assert_eq!(session.backend().freed_during_copy, 0, "a slot went while the copy was writing it");
    assert!(session.frames.async_copy.is_none() && !session.backend().copy_done, "it was waited for");
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.rings.len(), mirror.rings.len()), (2, 1), "both get the new ring");
}

#[test]
fn a_copy_under_way_into_another_slot_doesnt_hold_the_mirror_up() {
    let (mut session, surfaces, mut viewer, mut mirror) = both_watching();
    present(&mut session, surfaces);
    let ring = session.frames.ring.as_ref().unwrap();
    let (generation, (newest, _)) = (ring.generation, ring.slots.pending().unwrap());
    let other = (0..MIRRORED_SLOTS).find(|&slot| slot != newest).unwrap();
    session.frames.async_copy = Some(AsyncCopyInFlight { generation, slot: other, acquire_point: 1 });
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((mirror.frames.len(), mirror.newest().slot), (2, newest));
}

#[test]
fn a_release_from_the_mirror_never_frees_the_viewers_slot() {
    let (mut session, _, viewer, _) = both_watching();
    let shown = viewer.newest();
    session.mirror_released(shown.generation, shown.slot);
    session.mirror_released(shown.generation, shown.slot);
    let ring = session.frames.ring.as_mut().unwrap();
    assert!(ring.slots.released(shown.slot).is_ok(), "the viewer still has it");
}

/// A guest whose display driver has a ring of six slots, as the driver makes them.
fn registered_six() -> (TestSession, u32) {
    let (slots, generation) = (MIRRORED_SLOTS, NAME.generation);
    let mut session = session();
    session.space_for(PROCESS).unwrap();
    let bytes = ring(Look::SDR).slot_size;
    for slot in 0..slots {
        let (_, handle) = allocate(&mut session, private(bytes));
        map(&mut session, handle, 0, 0, 0);
        let memory = session.allocations[&handle].memory.unwrap();
        session.backend.memory_starts.insert(memory, driver::stamp(Stamp { generation, slot }));
    }
    let message = escape_from(PROCESS, &driver::register(&Register { slots, ..ring(Look::SDR) }));
    let mut out = Vec::new();
    let answer = session.handle_message(&message, Some(ReplyTicket::default()), &mut out);
    assert_eq!(answer, Answer::Held);
    let _ = session.poll(Instant::now());
    let replies: Vec<_> = session.take_replies().collect();
    let (status, first) = driver::reply(&replies[0].bytes).unwrap();
    assert_eq!(status, STATUS_OK);
    (session, first.expect("a slot to start with"))
}

fn frame_done(session: &mut TestSession, slot: u32) -> Option<u32> {
    let done = FrameDone {
        name: NAME,
        slot: Some(slot),
        present_time: 5,
        windows_frame: 1,
        sdr_white_nits: 240,
        mastering: None,
    };
    say(session, PROCESS, &driver::frame(&done)).1
}

#[test]
fn the_display_drivers_six_slots_leave_one_for_the_mirror() {
    let (mut session, first) = registered_six();
    session.viewer_arrived();
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    let next = frame_done(&mut session, first).expect("a free slot");
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.rings[0].slots, MIRRORED_SLOTS);
    assert_eq!(mirror.rings, viewer.rings);
    assert_eq!((viewer.newest().slot, mirror.newest().slot), (first, first));
    frame_done(&mut session, next);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.newest().slot, next);
    assert_eq!(mirror.frames.len(), 1, "it still holds the first");
}

#[test]
fn a_guest_slot_the_mirror_holds_is_never_granted_through_a_new_ring_until_it_gives_it_back() {
    let (mut session, first) = registered_six();
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    let mut granted = frame_done(&mut session, first).expect("a free slot");
    turn(&mut session, &mut viewer, &mut mirror);
    let held = mirror.newest();
    assert_eq!(held.slot, first, "the guest's own slot, as the mirror reads it");
    assert!(session.frames.ring.as_ref().unwrap().memory.is_empty());

    // Guesthouse's window opens: the ring goes on under a new generation, over the same slots.
    session.viewer_arrived();
    turn(&mut session, &mut viewer, &mut mirror);
    let renewed = viewer.rings[0];
    assert!(renewed.generation > held.generation);
    assert_eq!(mirror.rings.last(), Some(&renewed));
    assert_eq!(mirror.frames.len(), 1, "it gets nothing more while it holds the old slot");
    let again = viewer.newest();
    assert_eq!(
        (again.generation, again.slot),
        (renewed.generation, first),
        "the picture on the guest's slot"
    );
    session.slot_released(again.generation, again.slot);
    for _ in 0..12 {
        assert_ne!(granted, held.slot, "the guest never writes the slot the mirror may still read");
        let next = frame_done(&mut session, granted).expect("a free slot");
        turn(&mut session, &mut viewer, &mut mirror);
        let frame = viewer.newest();
        session.slot_released(frame.generation, frame.slot);
        granted = next;
    }
    session.mirror_released(renewed.generation, held.slot);
    let next = frame_done(&mut session, granted).expect("a free slot");
    assert_ne!(next, held.slot, "a release under the new ring is not the old slot's");
    turn(&mut session, &mut viewer, &mut mirror);
    let shown = viewer.newest();
    granted = next;

    session.mirror_released(held.generation, held.slot);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.frames.len(), 2, "the newest frame, of the new ring");
    let mirrored = mirror.newest();
    assert_eq!((mirrored.generation, mirrored.slot), (renewed.generation, shown.slot));
    session.slot_released(shown.generation, shown.slot);
    let mut reused = false;
    for _ in 0..MIRRORED_SLOTS * 2 {
        let mirrored = mirror.newest();
        session.mirror_released(mirrored.generation, mirrored.slot);
        reused |= granted == held.slot;
        let next = frame_done(&mut session, granted).expect("a free slot");
        turn(&mut session, &mut viewer, &mut mirror);
        let frame = viewer.newest();
        session.slot_released(frame.generation, frame.slot);
        granted = next;
    }
    assert!(reused, "once given back it comes round again");
}

#[test]
fn a_guest_slot_the_viewer_has_is_never_granted_through_a_new_ring_until_it_gives_it_back() {
    let (mut session, first) = registered_six();
    session.viewer_arrived();
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    let mut granted = frame_done(&mut session, first).expect("a free slot");
    turn(&mut session, &mut viewer, &mut mirror);
    let shown = viewer.newest();
    assert_eq!(shown.slot, first);

    // A mirror comes, and Guesthouse's window stays, holding the guest's slot it shows.
    mirror.answer = Delivery::NotNow;
    session.mirror_arrived(ViewerFacts::default());
    turn(&mut session, &mut viewer, &mut mirror);
    let renewed = *viewer.rings.last().unwrap();
    assert!(renewed.generation > shown.generation);
    let again = viewer.newest();
    assert_eq!((again.generation, again.slot), (renewed.generation, first), "with the picture it had");
    session.slot_released(again.generation, again.slot);
    for _ in 0..12 {
        assert_ne!(granted, shown.slot, "the guest never writes the slot the window may still show");
        let next = frame_done(&mut session, granted).expect("a free slot");
        turn(&mut session, &mut viewer, &mut mirror);
        let frame = viewer.newest();
        session.slot_released(frame.generation, frame.slot);
        granted = next;
    }
    session.slot_released(shown.generation, shown.slot);
    let mut reused = false;
    for _ in 0..MIRRORED_SLOTS * 2 {
        reused |= granted == shown.slot;
        let next = frame_done(&mut session, granted).expect("a free slot");
        turn(&mut session, &mut viewer, &mut mirror);
        let frame = viewer.newest();
        session.slot_released(frame.generation, frame.slot);
        granted = next;
    }
    assert!(reused, "once given back under its own ring it comes round again");
}

const TILE_MIRROR: ViewerFacts = ViewerFacts {
    shows_hdr: false,
    refresh_millihertz: 165_000,
    peak_nits: 0,
    wants_memory: false,
    takes_ring_tiling: true,
};

/// The display driver's ring of six on a card with tiles, with a frame waiting and a viewer that
/// takes the tiles, and then a mirror. Each has had the ring and the frame. Returns the next slot.
fn tiles_with_a_mirror(mirror_facts: ViewerFacts) -> (TestSession, Sink, Sink, u32) {
    let (mut session, first) = registered_six();
    session.backend_mut().ring_tiling = Some(TILES);
    let next = frame_done(&mut session, first).expect("a free slot");
    session.viewer_arrived();
    session.viewer_described(TILE_VIEWER);
    session.mirror_arrived(mirror_facts);
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.frames.len(), mirror.frames.len()), (1, 1));
    (session, viewer, mirror, next)
}

#[test]
fn a_mirror_that_takes_the_cards_tiles_shares_the_viewers_slots_laid_out_in_them() {
    let (mut session, mut viewer, mut mirror, next) = tiles_with_a_mirror(TILE_MIRROR);
    assert_eq!(mirror.rings, viewer.rings);
    assert_eq!((viewer.newest().tiling, mirror.newest().tiling), (Some(TILES), Some(TILES)));
    assert_eq!(session.frames.ring.as_ref().unwrap().memory.len(), MIRRORED_SLOTS as usize);
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    frame_done(&mut session, next);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.newest().slot, mirror.newest().slot), (next, next));
    assert_eq!(mirror.newest().tiling, Some(TILES));
    assert_eq!(session.backend().slot_copies.last().unwrap().slot_tiling, Some(TILES.block));
}

#[test]
fn a_mirror_that_takes_the_tiles_leaves_a_tiled_ring_tiled_when_it_comes() {
    let (mut session, first) = registered_six();
    session.backend_mut().ring_tiling = Some(TILES);
    frame_done(&mut session, first);
    session.viewer_arrived();
    session.viewer_described(TILE_VIEWER);
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.newest().tiling, Some(TILES));
    session.mirror_arrived(TILE_MIRROR);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.rings.len(), 2, "made again for both");
    assert_eq!(viewer.newest().generation, viewer.rings[1].generation, "with the picture it had");
    assert_eq!((viewer.newest().tiling, mirror.newest().tiling), (Some(TILES), Some(TILES)));
}

#[test]
fn a_mirror_that_doesnt_take_the_tiles_gets_the_guests_own_slots_in_rows_beside_the_viewers_tiles() {
    let (mut session, mut viewer, mut mirror, mut granted) = tiles_with_a_mirror(ViewerFacts::default());
    assert_eq!(mirror.rings, viewer.rings, "one ring: the same generation and slots");
    let (shown, mirrored) = (viewer.newest(), mirror.newest());
    assert_eq!((shown.slot, shown.sequence), (mirrored.slot, mirrored.sequence));
    assert_eq!((shown.tiling, mirrored.tiling), (Some(TILES), None));
    let ring = session.frames.ring.as_ref().unwrap();
    assert_eq!(ring.memory.len(), MIRRORED_SLOTS as usize, "the viewer's own, in tiles");
    assert_eq!(session.backend().slot_copies.len(), 1, "nothing is copied for the mirror");

    session.slot_released(shown.generation, shown.slot);
    for _ in 0..12 {
        assert_ne!(granted, mirrored.slot, "the guest never writes the slot the mirror holds");
        let next = frame_done(&mut session, granted).expect("a free slot");
        turn(&mut session, &mut viewer, &mut mirror);
        let frame = viewer.newest();
        assert_eq!((frame.slot, frame.tiling), (granted, Some(TILES)));
        session.slot_released(frame.generation, frame.slot);
        granted = next;
    }
    assert_eq!(mirror.frames.len(), 1, "it holds the one it has");
    session.mirror_released(mirrored.generation, mirrored.slot);
    frame_done(&mut session, granted);
    turn(&mut session, &mut viewer, &mut mirror);
    let (shown, mirrored) = (viewer.newest(), mirror.newest());
    assert_eq!((mirrored.slot, mirrored.sequence, mirrored.tiling), (shown.slot, shown.sequence, None));
    let copies = &session.backend().slot_copies;
    assert_eq!(copies.len(), 14, "one for each frame, into the viewer's tiles");
    assert!(copies.iter().all(|copy| copy.slot_tiling == Some(TILES.block)));
}

#[test]
fn a_mirror_that_doesnt_take_the_tiles_leaves_the_viewer_its_tiles_when_it_comes() {
    let (mut session, first) = registered_six();
    session.backend_mut().ring_tiling = Some(TILES);
    frame_done(&mut session, first);
    session.viewer_arrived();
    session.viewer_described(TILE_VIEWER);
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    session.mirror_arrived(ViewerFacts::default());
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.rings.len(), 2, "made again for both");
    assert_eq!((viewer.newest().tiling, mirror.newest().tiling), (Some(TILES), None));
    assert_eq!(viewer.newest().generation, mirror.newest().generation);
}

#[test]
fn a_mirror_on_the_guests_own_slots_never_waits_for_a_copy_into_the_viewers() {
    let (mut session, mut viewer, mut mirror, next) = tiles_with_a_mirror(ViewerFacts::default());
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    frame_done(&mut session, next);
    let _ = session.poll(later());
    let slot = copy_still_running(&mut session);
    session.offer_frames(&mut viewer);
    session.offer_mirror(&mut mirror);
    assert_eq!(mirror.newest().slot, slot, "it was whole in the guest's slot once it landed");
    assert_eq!(viewer.newest().slot, slot);
}

#[test]
fn a_mirror_sharing_the_viewers_tiles_waits_for_the_copy_into_them() {
    let (mut session, mut viewer, mut mirror, next) = tiles_with_a_mirror(TILE_MIRROR);
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    frame_done(&mut session, next);
    let _ = session.poll(later());
    let slot = copy_still_running(&mut session);
    session.offer_frames(&mut viewer);
    session.offer_mirror(&mut mirror);
    assert_eq!((viewer.newest().slot, mirror.frames.len()), (slot, 1));
    session.backend_mut().copy_done = true;
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((mirror.newest().slot, mirror.newest().tiling), (slot, Some(TILES)));
}

#[test]
fn a_mirror_whose_guest_slots_cant_be_exported_gets_nothing_and_the_viewer_its_tiles() {
    let (mut session, first) = registered_six();
    let guest: Vec<_> =
        session.frames.indirect.as_ref().unwrap().slots.iter().map(|slot| slot.memory).collect();
    session.backend_mut().refused_exports.extend(guest);
    session.backend_mut().ring_tiling = Some(TILES);
    let next = frame_done(&mut session, first).unwrap();
    session.viewer_arrived();
    session.viewer_described(TILE_VIEWER);
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    frame_done(&mut session, next);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.frames.len(), 2);
    assert_eq!(viewer.newest().tiling, Some(TILES));
    assert!(mirror.rings.is_empty() && mirror.frames.is_empty(), "tiles it can't take would do it no good");
}

/// The display driver's ring of six with a frame waiting, a viewer described so, and a mirror.
fn six_with(viewer_facts: ViewerFacts, mirror_facts: ViewerFacts) -> (TestSession, Sink, Sink, u32) {
    let (mut session, first) = registered_six();
    let next = frame_done(&mut session, first).expect("a free slot");
    session.viewer_arrived();
    session.viewer_described(viewer_facts);
    session.mirror_arrived(mirror_facts);
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.frames.len(), mirror.frames.len()), (1, 1));
    (session, viewer, mirror, next)
}

const IN_MEMORY: ViewerFacts = ViewerFacts {
    shows_hdr: false,
    refresh_millihertz: 60_000,
    peak_nits: 0,
    wants_memory: true,
    takes_ring_tiling: false,
};

#[test]
fn a_mirror_on_the_card_beside_a_viewer_in_memory_gets_the_guests_own_slots() {
    let (mut session, mut viewer, mut mirror, next) = six_with(IN_MEMORY, ViewerFacts::default());
    assert_eq!(session.memory().host_buffers.len(), MIRRORED_SLOTS as usize, "the viewer's alone");
    assert!(session.frames.ring.as_ref().unwrap().mirror_apart);
    assert_eq!(mirror.rings, viewer.rings);
    assert_eq!(session.backend().slot_copies.len(), 1, "the waiting frame, into the viewer's slot");
    let held = mirror.newest();
    session.mirror_released(held.generation, held.slot);
    frame_done(&mut session, next);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.newest().slot, mirror.newest().slot), (next, next));
    assert_eq!(session.backend().slot_copies.len(), 2, "one copy for each frame");
}

#[test]
fn a_mirror_on_the_card_whose_guest_slots_cant_be_exported_shares_the_viewers_memory() {
    let (mut session, first) = registered_six();
    session.backend_mut().refuse_exports = true;
    frame_done(&mut session, first);
    session.viewer_arrived();
    session.viewer_described(IN_MEMORY);
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!((viewer.frames.len(), mirror.frames.len()), (1, 1));
    assert!(!session.frames.ring.as_ref().unwrap().mirror_apart);
}

#[test]
fn a_memory_mirror_cannot_move_the_display_drivers_ring_off_the_card() {
    let (mut session, first) = registered_six();
    let next = frame_done(&mut session, first).unwrap();
    session.viewer_arrived();
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    assert!(!session.mirror_arrived(IN_MEMORY));
    frame_done(&mut session, next);
    turn(&mut session, &mut viewer, &mut mirror);
    assert!(session.memory().host_buffers.is_empty());
    assert_eq!((viewer.rings.len(), viewer.frames.len()), (1, 2));
    assert!(mirror.rings.is_empty());
    assert!(session.mirror_arrived(ViewerFacts::default()));
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.rings.len(), 1);
}

#[test]
fn a_memory_mirror_cannot_change_the_screen_viewers_existing_generation() {
    let (mut session, surfaces) = drawn();
    session.viewer_arrived();
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    let generation = viewer.newest().generation;
    assert!(!session.mirror_arrived(IN_MEMORY));
    present(&mut session, surfaces);
    turn(&mut session, &mut viewer, &mut mirror);
    assert!(session.memory().host_buffers.is_empty());
    assert!(mirror.rings.is_empty());
    assert_eq!(viewer.newest().generation, generation);
    assert_eq!(viewer.frames.len(), 2);
}

#[test]
fn a_gpu_viewer_displaces_an_earlier_memory_mirror() {
    let (mut session, _) = drawn();
    assert!(session.mirror_arrived(IN_MEMORY));
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    turn(&mut session, &mut viewer, &mut mirror);
    let held = mirror.newest();
    assert!(!session.memory().host_buffers.is_empty());
    session.viewer_arrived();
    session.viewer_described(ViewerFacts::default());
    turn(&mut session, &mut viewer, &mut mirror);
    assert!(!session.mirror_active());
    assert!(session.memory().host_buffers.is_empty());
    assert_eq!((viewer.frames.len(), mirror.frames.len()), (1, 1));
    assert!(viewer.newest().generation > held.generation);
    session.viewer_left();
    assert!(session.mirror_arrived(IN_MEMORY));
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.frames.len(), 2);
}

#[test]
fn a_mirror_on_the_guests_own_slots_that_goes_leaves_the_viewer_its_tiled_ring() {
    let (mut session, mut viewer, mut mirror, next) = tiles_with_a_mirror(ViewerFacts::default());
    session.mirror_left();
    frame_done(&mut session, next);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.rings.len(), 1, "no new ring");
    assert_eq!((viewer.newest().slot, viewer.newest().tiling), (next, Some(TILES)));
}

#[test]
fn a_ring_with_no_slot_to_spare_gives_the_mirror_frames_only_when_it_is_alone() {
    let (mut session, first) = registered();
    session.viewer_arrived();
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    frame_done(&mut session, first);
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.frames.len(), 1);
    assert_eq!(mirror.rings.len(), 1, "it has the ring");
    assert!(mirror.frames.is_empty(), "but its three slots are the viewer's and the guest's");
    session.viewer_left();
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.frames.len(), 1, "alone, the newest picture is its own");
}

#[test]
fn the_mirror_hears_of_the_cursor_only_while_the_viewer_draws_it() {
    let (mut session, _) = registered();
    session.mirror_arrived(ViewerFacts::default());
    session.mirror_wants_cursor();
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    say(&mut session, PROCESS, &driver::cursor_piece(&PIECE));
    say(&mut session, PROCESS, &driver::cursor_move(&MOVE));
    turn(&mut session, &mut viewer, &mut mirror);
    assert!(mirror.moves.is_empty(), "the guest draws it into the frames");

    session.viewer_arrived();
    session.viewer_wants_cursor();
    say(&mut session, PROCESS, &driver::cursor_move(&CursorMove { x: 30, ..MOVE }));
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.shapes.len(), 1);
    assert_eq!(mirror.shapes[0].pixels, PIXELS);
    assert_eq!(mirror.moves, [CursorMove { x: 30, ..MOVE }]);
    assert_eq!(viewer.moves, mirror.moves, "the same as the viewer");

    session.viewer_left();
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(
        mirror.moves.last(),
        Some(&CursorMove { x: 30, visible: false, ..MOVE }),
        "back in the frames"
    );
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(mirror.moves.len(), 2, "said once");
}

#[test]
fn a_mirror_that_never_asked_for_the_cursor_hears_nothing_of_it() {
    let (mut session, _) = registered();
    session.viewer_arrived();
    session.viewer_wants_cursor();
    session.mirror_arrived(ViewerFacts::default());
    let (mut viewer, mut mirror) = (Sink::new(), Sink::new());
    say(&mut session, PROCESS, &driver::cursor_move(&MOVE));
    turn(&mut session, &mut viewer, &mut mirror);
    assert_eq!(viewer.moves, [MOVE]);
    assert!(mirror.moves.is_empty());
}

#[test]
fn the_guest_is_told_of_the_mirrors_monitor_only_when_it_is_alone() {
    let (mut session, first) = registered();
    let facts = ViewerFacts { refresh_millihertz: 165_000, peak_nits: 600, ..ViewerFacts::default() };
    session.mirror_arrived(facts);
    let done = FrameDone {
        name: NAME,
        slot: Some(first),
        present_time: 5,
        windows_frame: 1,
        sdr_white_nits: 240,
        mastering: None,
    };
    let reply = send(&mut session, &escape_from(PROCESS, &driver::frame(&done)));
    assert_eq!(u32_at(&reply, 32), Ok(165_000));
    session.viewer_arrived();
    session.viewer_described(ViewerFacts { refresh_millihertz: 60_000, ..ViewerFacts::default() });
    let next = FrameDone { slot: None, ..done };
    let reply = send(&mut session, &escape_from(PROCESS, &driver::frame(&next)));
    assert_eq!(u32_at(&reply, 32), Ok(60_000), "the viewer's, as it's the one the guest is shown on");
}
