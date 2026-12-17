//! The display driver's ring through a session: the stand-in backend, a pretend sink, and this test
//! playing the driver.

use super::*;
use crate::{Delivery, Frame, FrameRing, FrameSink, ViewerFacts};
use guesthouse_backend::RingTiling;
use guesthouse_messages::adapter::{AdapterQuery, DisplayMode};
use guesthouse_messages::indirect::as_the_driver_sends as driver;
use guesthouse_messages::indirect::{FrameDone, Look, Mastering, Register, RingName, Stamp};
use std::os::fd::BorrowedFd;

const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;
const PITCH: u32 = 2560;
const SLOT_BYTES: u64 = PITCH as u64 * HEIGHT as u64;
const SLOTS: u32 = 3;
pub(super) const NAME: RingName = RingName { generation: 1, monitor: 0 };
pub(super) const OTHER_PROCESS: u32 = PROCESS + 8;
const STATUS_OK: u32 = 0;
const STATUS_STALE: u32 = 1;
pub(super) const STATUS_REFUSED: u32 = 2;
const ESCAPE_SIZE_AT: usize = HEADER_SIZE + 16;
const ESCAPE_HEADER: usize = HEADER_SIZE + 24;
const HDR_VIEWER: ViewerFacts = ViewerFacts {
    shows_hdr: true,
    refresh_millihertz: 240_000,
    peak_nits: 1000,
    wants_memory: false,
    takes_ring_tiling: false,
};

#[derive(Default)]
struct Sink {
    rings: Vec<FrameRing>,
    frames: Vec<Frame>,
}

impl FrameSink for Sink {
    fn ring_opened(&mut self, ring: &FrameRing, buffers: &[BorrowedFd<'_>]) -> Delivery {
        assert_eq!(buffers.len(), ring.slots as usize);
        self.rings.push(*ring);
        Delivery::Sent
    }

    fn frame_ready(&mut self, frame: &Frame) -> Delivery {
        self.frames.push(*frame);
        Delivery::Sent
    }
}

pub(super) fn escape_from(process: u32, data: &[u8]) -> Vec<u8> {
    let mut request = message(Command::DriverEscape, ESCAPE_HEADER);
    set_u32(&mut request, 8, process);
    set_u32(&mut request, ESCAPE_SIZE_AT, data.len() as u32);
    request.extend_from_slice(data);
    request
}

pub(super) fn ring(look: Look) -> Register {
    Register {
        name: NAME,
        slots: SLOTS,
        width: WIDTH,
        height: HEIGHT,
        pitch: PITCH,
        slot_size: SLOT_BYTES,
        refresh_millihertz: 120_000,
        look,
    }
}

fn done(slot: Option<u32>) -> FrameDone {
    FrameDone { name: NAME, slot, present_time: 5, windows_frame: 1, sdr_white_nits: 240, mastering: None }
}

/// A guest with `SLOTS` stamped buffers, in reverse of their slot order to prove the stamps decide.
/// Returns the session and the buffers, by slot.
fn stamped(generation: u32) -> (TestSession, Vec<u32>) {
    let mut session = session();
    session.space_for(PROCESS).unwrap();
    let mut buffers = Vec::new();
    for index in 0..SLOTS {
        let (_, handle) = allocate(&mut session, private(SLOT_BYTES));
        map(&mut session, handle, 0, 0, 0);
        let memory = session.allocations[&handle].memory.unwrap();
        let slot = SLOTS - 1 - index;
        session.backend.memory_starts.insert(memory, driver::stamp(Stamp { generation, slot }));
        buffers.insert(0, handle);
    }
    (session, buffers)
}

/// Sends a REGISTER and lets it finish. Returns (status, first slot).
fn register(session: &mut TestSession, register: &Register) -> (u32, Option<u32>) {
    let message = escape_from(PROCESS, &driver::register(register));
    let mut out = Vec::new();
    let answer = session.handle_message(&message, Some(ReplyTicket::default()), &mut out);
    if answer == Answer::Now {
        return driver::reply(&out).unwrap();
    }
    let _ = session.poll(Instant::now());
    let replies: Vec<_> = session.take_replies().collect();
    assert_eq!(replies.len(), 1, "the driver's thread is waiting");
    driver::reply(&replies[0].bytes).unwrap()
}

pub(super) fn say(session: &mut TestSession, process: u32, data: &[u8]) -> (u32, Option<u32>) {
    driver::reply(&send(session, &escape_from(process, data))).expect("a reply")
}

fn frame(session: &mut TestSession, slot: Option<u32>) -> (u32, Option<u32>) {
    say(session, PROCESS, &driver::frame(&done(slot)))
}

fn turn(session: &mut TestSession, sink: &mut Sink) {
    let _ = session.poll(Instant::now());
    session.offer_frames(sink);
}

pub(super) fn registered() -> (TestSession, u32) {
    let (mut session, _) = stamped(NAME.generation);
    let (status, first) = register(&mut session, &ring(Look::SDR));
    assert_eq!(status, STATUS_OK);
    (session, first.expect("a slot to start with"))
}

#[test]
fn no_surface_is_a_primary_once_the_display_driver_has_a_ring() {
    let (mut session, _) = registered();
    let reply = send(&mut session, &primary_request(surface_private(1920, 1080)));
    assert_eq!(status_of(&reply), SUCCESS);
    assert_eq!(u32_at(&reply, 0x18), Ok(CACHED_FOR_CPU));
    session.guest_reset();
    let reply = send(&mut session, &primary_request(surface_private(1920, 1080)));
    assert_eq!(u32_at(&reply, 0x18), Ok(PRIMARY | CACHED_FOR_CPU));
}

#[test]
fn the_stamps_say_which_buffer_is_which_slot() {
    let (mut session, buffers) = stamped(1);
    let (status, first) = register(&mut session, &ring(Look::SDR));
    assert_eq!((status, first.is_some()), (STATUS_OK, true));
    let found: Vec<u32> =
        session.frames.indirect.as_ref().unwrap().slots.iter().map(|slot| slot.allocation).collect();
    assert_eq!(found, buffers);
}

#[test]
fn numbers_that_dont_add_up_are_refused() {
    let good = ring(Look::SDR);
    let bad = [
        Register { pitch: PITCH - 4, ..good },
        Register { pitch: u32::MAX, ..good },
        Register { slot_size: SLOT_BYTES - 1, ..good },
        Register { slot_size: u64::MAX, ..good },
        Register { width: 0, ..good },
        Register { height: 8193, ..good },
        Register { width: u32::MAX, height: u32::MAX, ..good },
    ];
    for ring in bad {
        let (mut session, _) = stamped(1);
        assert_eq!(register(&mut session, &ring), (STATUS_REFUSED, None), "{ring:?}");
        assert!(session.frames.indirect.is_none());
    }
}

#[test]
fn a_ring_with_a_slot_missing_its_stamp_is_refused() {
    let (mut session, buffers) = stamped(1);
    let memory = session.allocations[&buffers[1]].memory.unwrap();
    session.backend.memory_starts.remove(&memory);
    assert_eq!(register(&mut session, &ring(Look::SDR)), (STATUS_REFUSED, None));
}

#[test]
fn an_old_rings_stamps_dont_count() {
    let (mut session, _) = stamped(1);
    let newer = Register { name: RingName { generation: 2, monitor: 0 }, ..ring(Look::SDR) };
    assert_eq!(register(&mut session, &newer), (STATUS_REFUSED, None));
}

#[test]
fn a_surface_of_the_same_size_isnt_taken_for_a_slot() {
    let (mut session, buffers) = stamped(1);
    let (_, decoy) = allocate(&mut session, private(SLOT_BYTES));
    map(&mut session, decoy, 0, 0, 0);
    assert_eq!(register(&mut session, &ring(Look::SDR)).0, STATUS_OK);
    let found: Vec<u32> =
        session.frames.indirect.as_ref().unwrap().slots.iter().map(|slot| slot.allocation).collect();
    assert_eq!(found, buffers);
}

#[test]
fn a_process_with_no_space_gets_no_ring() {
    let mut session = session();
    let data = driver::register(&ring(Look::SDR));
    assert_eq!(say(&mut session, OTHER_PROCESS, &data), (STATUS_REFUSED, None));
}

#[test]
fn nonsense_with_our_magic_goes_back_as_it_came_and_never_reaches_the_vendor() {
    let mut session = session();
    let mut data = driver::close(NAME);
    data[12] = 1;
    let reply = send(&mut session, &escape_from(PROCESS, &data));
    assert_eq!(reply, data);
    assert_eq!(driver::reply(&reply), None, "the driver turns itself off");
}

#[test]
fn a_short_buffer_gets_no_reply_written_past_its_end() {
    let mut session = session();
    let data = driver::close(NAME);
    let short = &data[..24];
    let reply = send(&mut session, &escape_from(PROCESS, short));
    assert_eq!(reply, short);
}

#[test]
fn only_the_slot_handed_out_can_be_written() {
    let (mut session, first) = registered();
    let wrong = (first + 1) % SLOTS;
    assert_eq!(frame(&mut session, Some(wrong)), (STATUS_STALE, None));
    assert!(session.frames.indirect.is_none(), "a driver this confused starts again");
}

#[test]
fn a_slot_past_the_ring_is_just_a_wrong_slot() {
    let (mut session, _) = registered();
    assert_eq!(frame(&mut session, Some(u32::MAX - 1)), (STATUS_STALE, None));
}

#[test]
fn another_process_cant_speak_for_the_ring_or_take_it() {
    let (mut session, first) = registered();
    session.space_for(OTHER_PROCESS).unwrap();
    let frame_data = driver::frame(&done(Some(first)));
    assert_eq!(say(&mut session, OTHER_PROCESS, &frame_data), (STATUS_STALE, None));
    let ring_data = driver::register(&ring(Look::SDR));
    assert_eq!(say(&mut session, OTHER_PROCESS, &ring_data), (STATUS_REFUSED, None));
    say(&mut session, OTHER_PROCESS, &driver::close(NAME));
    assert!(session.frames.indirect.is_some());
}

#[test]
fn a_ring_nobody_has_gets_a_stale_answer() {
    let mut session = session();
    assert_eq!(frame(&mut session, Some(0)).0, STATUS_STALE);
}

#[test]
fn asking_again_names_the_slot_already_held() {
    let (mut session, first) = registered();
    assert_eq!(frame(&mut session, None), (STATUS_OK, Some(first)));
    assert_eq!(frame(&mut session, None), (STATUS_OK, Some(first)));
}

#[test]
fn a_frame_waits_for_the_guests_queues() {
    let (mut session, first) = registered();
    session.backend.run_work = true;
    let context = create_context(&mut session, 0);
    let (queue, _, _) = create_queue(&mut session, context);
    submit(&mut session, queue, 7);
    session.viewer_arrived();
    let mut sink = Sink::default();
    frame(&mut session, Some(first));
    turn(&mut session, &mut sink);
    assert!(sink.frames.is_empty(), "the GPU may still be writing it");

    let fence = session.queues[&queue].fence;
    session.memory.write_u64(fence, 7).unwrap();
    turn(&mut session, &mut sink);
    assert_eq!(sink.frames.len(), 1);
}

#[test]
fn a_viewer_gets_the_ring_and_frames_in_it() {
    let (mut session, first) = registered();
    session.viewer_arrived();
    let mut sink = Sink::default();
    let (status, next) = frame(&mut session, Some(first));
    assert_eq!(status, STATUS_OK);
    assert_ne!(next, Some(first));
    turn(&mut session, &mut sink);
    assert_eq!(sink.rings.len(), 1);
    assert_eq!(sink.rings[0].slots, SLOTS);
    assert_eq!(sink.frames.len(), 1);
    let shown = sink.frames[0];
    assert_eq!((shown.slot, shown.look), (first, Look::SDR));
    assert_eq!(shown.picture.pitch, PITCH);
    assert_eq!(shown.light.unwrap().sdr_white_nits, 240);
}

#[test]
fn frames_arrive_before_anyone_watches_and_the_newest_waits() {
    let (mut session, mut slot) = registered();
    for _ in 0..5 {
        slot = frame(&mut session, Some(slot)).1.expect("nobody is holding a slot");
        let _ = session.poll(Instant::now());
    }
    session.viewer_arrived();
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    assert_eq!(sink.frames.len(), 1, "only the newest");
    assert_eq!(sink.frames[0].sequence, 5);
}

#[test]
fn the_next_viewer_gets_the_same_slots_and_the_last_picture() {
    let (mut session, first) = registered();
    session.viewer_arrived();
    let mut sink = Sink::default();
    frame(&mut session, Some(first));
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    assert_eq!(sink.frames.len(), 1);

    session.viewer_left();
    assert!(session.frames.indirect.is_some(), "the guest's memory is still there");
    session.viewer_arrived();
    let mut next = Sink::default();
    turn(&mut session, &mut next);
    turn(&mut session, &mut next);
    assert_eq!(next.rings.len(), 1);
    assert!(next.rings[0].generation > sink.rings[0].generation, "its releases can't be confused");
    assert_eq!(next.frames.len(), 1, "a still desktop has nothing else to show");
    assert_eq!(next.frames[0].slot, first);

    session.slot_released(sink.rings[0].generation, first);
    assert!(!session.frames.ring.as_ref().unwrap().slots.has_free() || frame(&mut session, None).1.is_some());
}

#[test]
fn a_viewer_on_another_gpu_gets_each_frame_copied_into_memory_here() {
    let (mut session, first) = registered();
    frame(&mut session, Some(first));
    let _ = session.poll(Instant::now());
    session.backend_mut().refuse_exports = true;
    session.viewer_arrived();
    session.viewer_described(ViewerFacts { wants_memory: true, ..ViewerFacts::default() });
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    assert_eq!(sink.rings.len(), 1, "nothing was exported from the card");
    assert_eq!(session.memory().host_buffers.len(), SLOTS as usize);
    assert_eq!(sink.frames.len(), 1, "the frame already waiting was copied over");
    assert_eq!(session.backend().slot_copies.len(), 1);

    let next = frame(&mut session, None).1.expect("a free slot");
    frame(&mut session, Some(next));
    turn(&mut session, &mut sink);
    assert_eq!(sink.frames.len(), 2);
    let copy = *session.backend().slot_copies.last().unwrap();
    let ring = session.frames.ring.as_ref().unwrap();
    assert_eq!(copy.slot_address, ring.memory[next as usize].address);
    assert_eq!((copy.width, copy.height, copy.slot_pitch, copy.source.pitch), (WIDTH, HEIGHT, PITCH, PITCH));

    session.viewer_left();
    assert!(session.memory().host_buffers.is_empty(), "the old viewer's slots go with it");
    session.viewer_arrived();
    session.viewer_described(ViewerFacts { wants_memory: true, ..ViewerFacts::default() });
    let mut again = Sink::default();
    turn(&mut session, &mut again);
    turn(&mut session, &mut again);
    assert_eq!((again.rings.len(), again.frames.len()), (1, 1));
    assert_eq!(session.memory().host_buffers.len(), SLOTS as usize);
    session.guest_reset();
    assert!(session.memory().host_buffers.is_empty());
}

pub(super) const TILES: RingTiling = RingTiling { modifier: 0x0300_0000_0060_6014, block: 4 };
pub(super) const TILE_VIEWER: ViewerFacts = ViewerFacts {
    shows_hdr: false,
    refresh_millihertz: 60_000,
    peak_nits: 0,
    wants_memory: false,
    takes_ring_tiling: true,
};

/// A session whose card has tiles, with one frame waiting and a viewer that takes them.
fn with_a_tile_viewer() -> (TestSession, u32) {
    let (mut session, first) = registered();
    session.backend_mut().ring_tiling = Some(TILES);
    frame(&mut session, Some(first));
    let _ = session.poll(Instant::now());
    session.viewer_arrived();
    session.viewer_described(TILE_VIEWER);
    (session, first)
}

#[test]
fn a_viewer_that_takes_the_cards_tiles_gets_its_frames_copied_into_them() {
    let (mut session, _) = with_a_tile_viewer();
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    assert_eq!((sink.rings.len(), sink.frames.len()), (1, 1));
    assert_eq!(sink.frames[0].tiling, Some(TILES));
    assert_eq!(session.backend().slot_copies.last().unwrap().slot_tiling, Some(TILES.block));
}

#[test]
fn tiled_slots_that_cant_be_made_leave_the_viewer_its_frames_in_rows() {
    let (mut session, first) = with_a_tile_viewer();
    session.backend_mut().fail_next_allocation = true;
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    assert_eq!((sink.rings.len(), sink.frames.len()), (1, 1), "the viewer still has a picture");
    assert_eq!((sink.frames[0].slot, sink.frames[0].tiling), (first, None));
    assert!(session.backend().slot_copies.is_empty());

    session.viewer_left();
    session.viewer_arrived();
    session.viewer_described(TILE_VIEWER);
    let mut next = Sink::default();
    turn(&mut session, &mut next);
    turn(&mut session, &mut next);
    assert_eq!(next.frames[0].tiling, None, "the tiles aren't tried again on this card");
    assert!(session.backend().slot_copies.is_empty());
}

#[test]
fn a_first_copy_into_the_tiles_that_fails_leaves_the_viewer_its_frames_in_rows() {
    let (mut session, first) = with_a_tile_viewer();
    session.backend_mut().slot_copy_status = Status::UNSUCCESSFUL;
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    assert_eq!((sink.rings.len(), sink.frames.len()), (1, 1));
    assert_eq!((sink.frames[0].slot, sink.frames[0].tiling), (first, None));
    assert!(session.frames.ring.as_ref().unwrap().memory.is_empty(), "the tiled slots went");
}

#[test]
fn a_later_copy_into_the_tiles_that_fails_moves_the_viewer_to_rows() {
    let (mut session, _) = with_a_tile_viewer();
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    assert_eq!(sink.frames[0].tiling, Some(TILES));

    session.backend_mut().slot_copy_status = Status::UNSUCCESSFUL;
    let next = frame(&mut session, None).1.expect("a free slot");
    frame(&mut session, Some(next));
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    assert_eq!(sink.rings.len(), 2, "the guest's own buffers, as a new ring");
    assert!(sink.rings[1].generation > sink.rings[0].generation, "the tiled ring's releases can't touch it");
    let last = sink.frames.last().unwrap();
    assert_eq!((last.generation, last.slot, last.tiling), (sink.rings[1].generation, next, None));
    assert!(session.frames.ring.as_ref().unwrap().memory.is_empty());
}

#[test]
fn a_copy_waiting_for_its_frame_doesnt_hold_up_frames_in_memory() {
    let (mut session, first) = registered();
    session.backend_mut().run_work = true;
    session.config.frame_wait = Duration::from_secs(60);
    session.set_copy_order(crate::CopyOrder::Held);
    session.viewer_arrived();
    session.viewer_described(ViewerFacts { wants_memory: true, ..ViewerFacts::default() });
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    // Another process's work, as the driver's frames wait on its own process's queues.
    session.space_for(OTHER_PROCESS).unwrap();
    let mut request = message(Command::CreateContext, 0x34);
    set_u32(&mut request, 8, OTHER_PROCESS);
    let context = u32_at(&send(&mut session, &request), 0x18).unwrap();
    let mut request = message(Command::CreateHardwareQueue, 0x48);
    set_u32(&mut request, 8, OTHER_PROCESS);
    set_u32(&mut request, 0x38, context);
    set_u32(&mut request, 0x40, 4);
    let queue = u32_at(&send(&mut session, &request), 0x1C).unwrap();
    let mut slot = first;
    for shown in 1..=3 {
        slot = frame(&mut session, Some(slot)).1.expect("a free slot");
        // The basic display's copy, waiting on work that hasn't finished, as it always is there.
        let mut work = message(Command::SubmitToHardwareQueue, 0x50);
        set_u32(&mut work, 8, OTHER_PROCESS);
        set_u32(&mut work, 0x18, queue);
        set_u64(&mut work, 0x20, shown);
        assert_eq!(send(&mut session, &work), SUCCESS.to_le_bytes());
        let (_, image) = allocate(&mut session, surface_private(640, 480));
        let (_, staging) = allocate(&mut session, surface_private(640, 480));
        let mut copy = message(Command::CopyToStaging, 0x50);
        set_u32(&mut copy, 0x1C, context);
        set_u32(&mut copy, 0x20, image);
        set_u32(&mut copy, 0x24, staging);
        let mut out = Vec::new();
        let _ = session.handle_message(&copy, Some(ReplyTicket::default()), &mut out);
        turn(&mut session, &mut sink);
        assert_eq!(sink.frames.len(), shown as usize, "frame {shown} reached the viewer");
        let last = sink.frames[shown as usize - 1];
        session.slot_released(last.generation, last.slot);
    }
    assert!(session.backend().copies.is_empty(), "the screen's copies are still waiting");
}

#[test]
fn screen_copies_one_after_another_leave_room_for_frames_in_memory() {
    let (mut session, first) = registered();
    session.backend_mut().run_work = true;
    session.set_copy_order(crate::CopyOrder::Held);
    session.backend_mut().slow_copies = true;
    session.backend_mut().quick_slot_copies = true;
    session.viewer_arrived();
    session.viewer_described(ViewerFacts { wants_memory: true, ..ViewerFacts::default() });
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    session.space_for(OTHER_PROCESS).unwrap();
    let mut request = message(Command::CreateContext, 0x34);
    set_u32(&mut request, 8, OTHER_PROCESS);
    let context = u32_at(&send(&mut session, &request), 0x18).unwrap();
    let (_, image) = allocate(&mut session, surface_private(640, 480));
    let (_, staging) = allocate(&mut session, surface_private(640, 480));
    // The basic display's copies, each ready to run, with the next always queued behind the one running.
    let screen_copy = |session: &mut TestSession| {
        let mut copy = message(Command::CopyToStaging, 0x50);
        set_u32(&mut copy, 0x1C, context);
        set_u32(&mut copy, 0x20, image);
        set_u32(&mut copy, 0x24, staging);
        let mut out = Vec::new();
        let _ = session.handle_message(&copy, Some(ReplyTicket::default()), &mut out);
    };
    screen_copy(&mut session);
    screen_copy(&mut session);
    turn(&mut session, &mut sink);
    let mut slot = first;
    for shown in 1..=3 {
        slot = frame(&mut session, Some(slot)).1.expect("a free slot");
        screen_copy(&mut session);
        session.backend_mut().copy_done = true;
        turn(&mut session, &mut sink);
        assert_eq!(sink.frames.len(), shown as usize, "frame {shown} reached the viewer");
        let last = sink.frames[shown as usize - 1];
        session.slot_released(last.generation, last.slot);
    }
}

#[test]
fn with_every_slot_with_the_viewer_the_driver_skips_until_one_comes_back() {
    let (mut session, first) = registered();
    session.viewer_arrived();
    let mut sink = Sink::default();
    let mut slot = Some(first);
    while let Some(writing) = slot {
        slot = frame(&mut session, Some(writing)).1;
        turn(&mut session, &mut sink);
        turn(&mut session, &mut sink);
    }
    assert_eq!(sink.frames.len(), SLOTS as usize);
    assert_eq!(frame(&mut session, None), (STATUS_OK, None));
    assert_eq!(session.frame_counts().skipped, 2);

    let shown = sink.frames[0];
    session.slot_released(shown.generation, shown.slot);
    assert_eq!(frame(&mut session, None), (STATUS_OK, Some(shown.slot)));
}

#[test]
fn hdr_frames_carry_their_look_and_light() {
    let (mut session, _) = stamped(1);
    let first = register(&mut session, &ring(Look::HDR)).1.unwrap();
    session.viewer_arrived();
    session.viewer_described(HDR_VIEWER);
    let mastering = Mastering { max_nits: 1000, ..Mastering::default() };
    let data = driver::frame(&FrameDone { mastering: Some(mastering), ..done(Some(first)) });
    say(&mut session, PROCESS, &data);
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    assert_eq!(sink.frames[0].look, Look::HDR);
    assert_eq!(sink.frames[0].light.unwrap().mastering, Some(mastering));
}

#[test]
fn a_viewer_that_cant_show_hdr_isnt_sent_it() {
    let (mut session, _) = stamped(1);
    let first = register(&mut session, &ring(Look::HDR)).1.unwrap();
    session.viewer_arrived();
    frame(&mut session, Some(first));
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    assert!(sink.frames.is_empty());
}

#[test]
fn the_reply_passes_on_what_the_viewer_said_of_its_monitor() {
    let (mut session, first) = registered();
    session.viewer_arrived();
    session.viewer_described(HDR_VIEWER);
    let reply = send(&mut session, &escape_from(PROCESS, &driver::frame(&done(Some(first)))));
    assert_eq!(u32_at(&reply, 32), Ok(240_000));
    assert_eq!(u32_at(&reply, 36), Ok(1000));
}

#[test]
fn closing_ends_the_ring_and_a_new_one_can_follow() {
    let (mut session, _) = registered();
    assert_eq!(say(&mut session, PROCESS, &driver::close(NAME)).0, STATUS_OK);
    assert!(session.frames.indirect.is_none());
    assert!(session.frames.ring.is_none());
    assert_eq!(register(&mut session, &ring(Look::SDR)).0, STATUS_OK);
}

#[test]
fn the_driver_replacing_its_ring_needs_no_close() {
    let (mut session, _) = registered();
    assert_eq!(register(&mut session, &ring(Look::SDR)).0, STATUS_OK);
}

#[test]
fn destroying_a_slot_ends_the_ring() {
    let (mut session, buffers) = stamped(1);
    register(&mut session, &ring(Look::SDR));
    let resource = session.allocations[&buffers[0]].resource;
    destroy(&mut session, resource, &[buffers[0]]);
    assert!(session.frames.indirect.is_none());
    assert_eq!(frame(&mut session, None).0, STATUS_STALE);
}

/// A guest whose driver has the CPU lock every slot, as Intel's does, and stamps them where they
/// then lie: in the guest's own pages.
fn stamped_after_locking() -> (TestSession, Vec<u32>) {
    let (mut session, buffers) = stamped(NAME.generation + 7);
    for (slot, &handle) in buffers.iter().enumerate() {
        let (status, address) = lock(&mut session, handle);
        assert_eq!(status, SUCCESS);
        let stamp = driver::stamp(Stamp { generation: NAME.generation, slot: slot as u32 });
        for (at, word) in stamp.chunks(8).enumerate() {
            let word = u64::from_le_bytes(word.try_into().unwrap());
            session.memory_mut().write_u64(address + at as u64 * 8, word).unwrap();
        }
    }
    (session, buffers)
}

#[test]
fn locked_slots_are_never_taken_for_a_ring_unless_the_backend_says_they_may_be() {
    let (mut session, _) = stamped_after_locking();
    let (status, first) = register(&mut session, &ring(Look::SDR));
    assert_eq!((status, first), (STATUS_REFUSED, None));
    assert!(session.frames.indirect.is_none());
}

#[test]
fn a_backend_whose_slots_may_be_guest_pages_has_their_stamps_read_there() {
    let (mut session, buffers) = stamped_after_locking();
    session.backend_mut().slots_in_guest_pages = true;
    let (status, first) = register(&mut session, &ring(Look::SDR));
    assert_eq!(status, STATUS_OK);
    assert!(first.is_some());
    let slots = &session.frames.indirect.as_ref().unwrap().slots;
    let found: Vec<u32> = slots.iter().map(|slot| slot.allocation).collect();
    assert_eq!(found, buffers, "by the stamps in guest memory, not by the stale ones on the card");
}

/// A ring whose slots are in guest pages, one frame waiting, and a viewer of this kind watching.
fn watched_in_guest_pages(viewer: ViewerFacts) -> (TestSession, Sink) {
    let (mut session, _) = stamped_after_locking();
    session.backend_mut().slots_in_guest_pages = true;
    let first = register(&mut session, &ring(Look::SDR)).1.expect("a slot");
    frame(&mut session, Some(first));
    let _ = session.poll(Instant::now());
    session.viewer_arrived();
    session.viewer_described(viewer);
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    turn(&mut session, &mut sink);
    (session, sink)
}

#[test]
fn frames_in_guest_pages_reach_a_viewer_on_the_card_through_slots_made_on_the_card() {
    let (session, sink) = watched_in_guest_pages(ViewerFacts::default());
    assert_eq!(sink.rings.len(), 1);
    // The viewer didn't ask for memory, so it must not be handed any: it would import it as the
    // card's buffers.
    assert!(session.memory().host_buffers.is_empty());
    let ring = session.frames.ring.as_ref().unwrap();
    assert_eq!(ring.memory.len(), SLOTS as usize, "slots of the viewer's own, in video memory");
    assert_eq!((sink.frames.len(), session.backend().slot_copies.len()), (1, 1));
    assert_eq!(sink.frames[0].tiling, None, "in rows");
    assert!(!session.frames.indirect.as_ref().unwrap().export_refused);
}

#[test]
fn frames_in_guest_pages_reach_a_viewer_on_another_gpu_through_memory_here() {
    let viewer = ViewerFacts { wants_memory: true, ..ViewerFacts::default() };
    let (session, sink) = watched_in_guest_pages(viewer);
    assert_eq!(session.memory().host_buffers.len(), SLOTS as usize);
    assert_eq!((sink.rings.len(), sink.frames.len(), session.backend().slot_copies.len()), (1, 1, 1));
}

#[test]
fn guest_page_slots_whose_copies_cant_be_exported_leave_the_viewer_nothing_and_say_so() {
    let (mut session, _) = stamped_after_locking();
    session.backend_mut().slots_in_guest_pages = true;
    register(&mut session, &ring(Look::SDR));
    session.backend_mut().refuse_exports = true;
    session.viewer_arrived();
    session.viewer_described(ViewerFacts::default());
    let mut sink = Sink::default();
    turn(&mut session, &mut sink);
    assert!(session.frames.indirect.as_ref().unwrap().export_refused);
    assert!(session.memory().host_buffers.is_empty());
}

#[test]
fn a_slot_whose_memory_moved_ends_the_ring() {
    let (mut session, buffers) = stamped(1);
    let first = register(&mut session, &ring(Look::SDR)).1;
    session.allocations.get_mut(&buffers[0]).unwrap().memory = None;
    assert_eq!(frame(&mut session, first).0, STATUS_STALE);
    assert!(session.frames.indirect.is_none());
}

#[test]
fn the_process_going_ends_the_ring() {
    let (mut session, _) = registered();
    assert_eq!(status_of(&send(&mut session, &message(Command::DestroyProcess, HEADER_SIZE))), SUCCESS);
    assert!(session.frames.indirect.is_none());
}

#[test]
fn after_a_restart_the_drivers_new_process_can_have_a_ring() {
    let (mut session, _) = stamped(1);
    assert_eq!(register(&mut session, &ring(Look::SDR)).0, STATUS_OK);
    session.guest_reset();
    assert!(session.frames.indirect.is_none());
    session.space_for(OTHER_PROCESS).unwrap();
    let data = driver::register(&ring(Look::SDR));
    let reply = session.handle_message(
        &escape_from(OTHER_PROCESS, &data),
        Some(ReplyTicket::default()),
        &mut Vec::new(),
    );
    assert_eq!(reply, Answer::Held, "it's looked into, not refused");
}

#[test]
fn an_export_that_fails_stops_trying_and_the_guest_carries_on() {
    let (mut session, first) = registered();
    session.backend.refuse_exports = true;
    session.viewer_arrived();
    let mut sink = Sink::default();
    let next = frame(&mut session, Some(first)).1;
    turn(&mut session, &mut sink);
    assert!(sink.rings.is_empty() && sink.frames.is_empty());
    assert!(session.frames.indirect.as_ref().unwrap().export_refused);
    assert_eq!(frame(&mut session, next).0, STATUS_OK);
}

#[test]
fn copies_to_the_old_screen_leave_the_ring_alone() {
    let (mut session, first) = registered();
    session.viewer_arrived();
    let mut sink = Sink::default();
    frame(&mut session, Some(first));
    turn(&mut session, &mut sink);
    let (_, image) = allocate(&mut session, private(0x200000));
    let (_, staging) = allocate(&mut session, private(0x200000));
    lock(&mut session, staging);
    let mut copy = message(Command::CopyToStaging, 0x50);
    set_u32(&mut copy, 0x20, image);
    set_u32(&mut copy, 0x24, staging);
    let mut out = Vec::new();
    let _ = session.handle_message(&copy, Some(ReplyTicket::default()), &mut out);
    let _ = session.poll(Instant::now() + Duration::from_secs(1));
    assert!(session.frames.ring.is_some() && session.frames.indirect.is_some());
    assert!(session.backend.slot_copies.is_empty());
}

#[test]
fn a_mode_change_doesnt_bring_back_the_old_screen() {
    let (mut session, _) = stamped(1);
    let (_, image) = allocate(&mut session, private(0x200000));
    let (_, staging) = allocate(&mut session, private(0x200000));
    lock(&mut session, staging);
    let mut copy = message(Command::CopyToStaging, 0x50);
    set_u32(&mut copy, 0x20, image);
    set_u32(&mut copy, 0x24, staging);
    let mut out = Vec::new();
    let _ = session.handle_message(&copy, Some(ReplyTicket::default()), &mut out);
    session.viewer_arrived();
    let _ = session.poll(Instant::now());

    register(&mut session, &ring(Look::SDR));
    say(&mut session, PROCESS, &driver::close(NAME));
    let _ = session.poll(Instant::now());
    assert!(session.frames.ring.is_none(), "nothing has been copied to that screen since");
}

#[test]
fn a_ring_that_ends_gives_the_screen_back_to_copies() {
    let (mut session, _) = registered();
    session.viewer_arrived();
    say(&mut session, PROCESS, &driver::close(NAME));
    assert!(session.frames.indirect.is_none());
    assert!(session.frames.ring.is_none(), "the next copy to the screen brings a ring of its own");
}

mod cursor {
    use super::*;
    use crate::CursorShape;
    use guesthouse_messages::indirect::{CursorMove, CursorPiece};

    const STATUS_NOT_WANTED: u32 = 3;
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
    const MOVE: CursorMove = CursorMove { monitor: 0, x: 10, y: 20, visible: true, sdr_white_nits: 80 };

    #[derive(Default)]
    struct CursorSink {
        shapes: Vec<CursorShape>,
        moves: Vec<CursorMove>,
    }

    impl FrameSink for CursorSink {
        fn ring_opened(&mut self, _ring: &FrameRing, _buffers: &[BorrowedFd<'_>]) -> Delivery {
            Delivery::Sent
        }

        fn frame_ready(&mut self, _frame: &Frame) -> Delivery {
            Delivery::Sent
        }

        fn cursor_shape(&mut self, shape: &CursorShape) -> Delivery {
            self.shapes.push(shape.clone());
            Delivery::Sent
        }

        fn cursor_moved(&mut self, position: &CursorMove) -> Delivery {
            self.moves.push(*position);
            Delivery::Sent
        }
    }

    #[test]
    fn with_no_viewer_drawing_it_the_driver_is_told_to_keep_it_in_the_frames() {
        let (mut session, _) = registered();
        assert_eq!(say(&mut session, PROCESS, &driver::cursor_move(&MOVE)).0, STATUS_NOT_WANTED);
        session.viewer_arrived();
        assert_eq!(say(&mut session, PROCESS, &driver::cursor_move(&MOVE)).0, STATUS_NOT_WANTED);
    }

    #[test]
    fn a_viewer_that_asks_gets_what_is_already_known_shape_first() {
        let (mut session, _) = registered();
        say(&mut session, PROCESS, &driver::cursor_piece(&PIECE));
        say(&mut session, PROCESS, &driver::cursor_move(&MOVE));
        session.viewer_arrived();
        session.viewer_wants_cursor();
        let mut sink = CursorSink::default();
        session.offer_frames(&mut sink);
        assert_eq!(sink.shapes.len(), 1);
        assert_eq!(sink.shapes[0].pixels, PIXELS);
        assert_eq!(sink.moves, [MOVE]);
        session.offer_frames(&mut sink);
        assert_eq!((sink.shapes.len(), sink.moves.len()), (1, 1), "once each");
        assert_eq!(say(&mut session, PROCESS, &driver::cursor_move(&MOVE)).0, STATUS_OK);
    }

    #[test]
    fn a_viewer_that_is_behind_only_gets_the_newest_position() {
        let (mut session, _) = registered();
        session.viewer_arrived();
        session.viewer_wants_cursor();
        for x in 0..5 {
            say(&mut session, PROCESS, &driver::cursor_move(&CursorMove { x, ..MOVE }));
        }
        let mut sink = CursorSink::default();
        session.offer_frames(&mut sink);
        assert_eq!(sink.moves.len(), 1);
        assert_eq!(sink.moves[0].x, 4);
    }

    #[test]
    fn a_viewer_that_never_asked_hears_nothing() {
        let (mut session, _) = registered();
        session.viewer_arrived();
        say(&mut session, PROCESS, &driver::cursor_move(&MOVE));
        let mut sink = CursorSink::default();
        session.offer_frames(&mut sink);
        assert!(sink.moves.is_empty());
    }

    #[test]
    fn the_first_shape_can_come_before_the_ring() {
        let mut session = session();
        say(&mut session, PROCESS, &driver::cursor_piece(&PIECE));
        assert!(session.frames.cursor.shape.is_some());
    }

    #[test]
    fn once_there_is_a_ring_only_its_owner_speaks_for_the_cursor() {
        let (mut session, _) = registered();
        session.viewer_arrived();
        session.viewer_wants_cursor();
        let data = driver::cursor_move(&MOVE);
        assert_eq!(say(&mut session, OTHER_PROCESS, &data).0, STATUS_NOT_WANTED);
        assert!(session.frames.cursor.position.is_none());
    }

    #[test]
    fn a_new_viewer_has_to_ask_for_itself() {
        let (mut session, _) = registered();
        session.viewer_arrived();
        session.viewer_wants_cursor();
        session.viewer_left();
        session.viewer_arrived();
        assert_eq!(say(&mut session, PROCESS, &driver::cursor_move(&MOVE)).0, STATUS_NOT_WANTED);
    }
}

fn display_mode(session: &mut TestSession) -> Vec<u8> {
    let mut message = vec![0; HEADER_SIZE + 8 + DisplayMode::ANSWER_SIZE];
    message[HEADER_SIZE..HEADER_SIZE + 4].copy_from_slice(&AdapterQuery::CURRENT_DISPLAY_MODE.to_le_bytes());
    message[HEADER_SIZE + 4..HEADER_SIZE + 8]
        .copy_from_slice(&(DisplayMode::ANSWER_SIZE as u32).to_le_bytes());
    let mut out = Vec::new();
    session.query_adapter(&message, &mut out).unwrap();
    out
}

fn is_refused(reply: &[u8]) -> bool {
    u32_at(reply, 0) == Ok(Status::NOT_SUPPORTED.0)
}

#[test]
fn the_display_mode_is_refused_until_there_is_a_ring() {
    assert!(is_refused(&display_mode(&mut session())));
}

#[test]
fn a_ring_says_what_the_display_mode_is() {
    let (mut session, _) = registered();
    let reply = display_mode(&mut session);
    assert_eq!(u32_at(&reply, 0), Ok(Status::SUCCESS.0));
    assert_eq!(u32_at(&reply, 8), Ok(WIDTH));
    assert_eq!(u32_at(&reply, 12), Ok(HEIGHT));
    assert_eq!(u32_at(&reply, 16), Ok(DisplayMode::FORMAT_8_BIT));
    assert_eq!(u32_at(&reply, 24), Ok(120_000));
}

#[test]
fn the_display_mode_agrees_with_what_the_app_is_told() {
    let (mut session, _) = registered();
    let (picture, _, _) = session.indirect_screen().expect("a ring is open");
    let reply = display_mode(&mut session);
    assert_eq!(u32_at(&reply, 8), Ok(picture.width));
    assert_eq!(u32_at(&reply, 12), Ok(picture.height));
}

#[test]
fn the_display_mode_outlasts_a_ring_the_driver_closed() {
    // A mode change closes the ring and the next one opens a moment later. An app that asked in
    // between got "not supported", and Vulkan benchmarks quit on it.
    let (mut session, _) = registered();
    let close = escape_from(PROCESS, &driver::close(NAME));
    let _ = session.handle_message(&close, Some(ReplyTicket::default()), &mut Vec::new());
    assert!(session.indirect_screen().is_none());
    let reply = display_mode(&mut session);
    assert_eq!(u32_at(&reply, 0), Ok(Status::SUCCESS.0));
    assert_eq!(u32_at(&reply, 8), Ok(WIDTH));
    assert_eq!(u32_at(&reply, 12), Ok(HEIGHT));
    assert_eq!(u32_at(&reply, 24), Ok(120_000));
}

#[test]
fn a_mode_change_answers_the_old_mode_until_the_new_ring_opens() {
    let (mut session, _) = registered();
    let close = escape_from(PROCESS, &driver::close(NAME));
    let _ = session.handle_message(&close, Some(ReplyTicket::default()), &mut Vec::new());
    let old = display_mode(&mut session);
    assert_eq!(u32_at(&old, 0), Ok(Status::SUCCESS.0));
    assert_eq!(u32_at(&old, 24), Ok(120_000));
    let (status, _) = register(&mut session, &Register { refresh_millihertz: 240_000, ..ring(Look::SDR) });
    assert_eq!(status, STATUS_OK);
    let new = display_mode(&mut session);
    assert_eq!(u32_at(&new, 0), Ok(Status::SUCCESS.0));
    assert_eq!(u32_at(&new, 24), Ok(240_000));
}

#[test]
fn the_display_mode_goes_with_the_drivers_process() {
    let (mut session, _) = registered();
    session.process_going(PROCESS);
    assert!(is_refused(&display_mode(&mut session)));
}

#[test]
fn the_display_mode_is_refused_after_a_close_and_a_refused_ring() {
    let (mut session, _) = registered();
    let close = escape_from(PROCESS, &driver::close(NAME));
    let _ = session.handle_message(&close, Some(ReplyTicket::default()), &mut Vec::new());
    let (status, _) = register(&mut session, &Register { width: 0, ..ring(Look::SDR) });
    assert_ne!(status, STATUS_OK);
    assert!(is_refused(&display_mode(&mut session)));
}

#[test]
fn the_display_mode_is_refused_when_the_driver_gave_no_rate() {
    let (mut session, _) = stamped(NAME.generation);
    let (status, _) = register(&mut session, &Register { refresh_millihertz: 0, ..ring(Look::SDR) });
    assert_eq!(status, STATUS_OK);
    assert!(is_refused(&display_mode(&mut session)));
}

#[test]
fn a_restart_forgets_the_display_mode() {
    let (mut session, _) = registered();
    session.guest_reset();
    assert!(is_refused(&display_mode(&mut session)));
}

#[test]
fn an_older_rings_buffer_with_the_same_stamp_loses_to_the_newest() {
    let (mut session, older) = stamped(NAME.generation);
    let mut newer = Vec::new();
    for slot in 0..SLOTS {
        let (_, handle) = allocate(&mut session, private(SLOT_BYTES));
        map(&mut session, handle, 0, 0, 0);
        let memory = session.allocations[&handle].memory.unwrap();
        session
            .backend
            .memory_starts
            .insert(memory, driver::stamp(Stamp { generation: NAME.generation, slot }));
        newer.push(handle);
    }
    assert_eq!(register(&mut session, &ring(Look::SDR)).0, STATUS_OK);
    let found: Vec<u32> =
        session.frames.indirect.as_ref().unwrap().slots.iter().map(|slot| slot.allocation).collect();
    assert_eq!(found, newer, "not the older ring's {older:?}");
}
