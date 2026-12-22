//! A paused guest's video memory going to host RAM and back on a card whose driver can't move it.

use super::super::*;
use crate::session::moved_out::WORTH_MOVING;

const BIG: u64 = 4 * WORTH_MOVING;
const PLACED: u64 = 0x5_0000_0000;
const ROOM: u64 = 1 << 40;

/// A session on such a card, with room in host RAM.
fn copying_session() -> TestSession {
    prepared(session())
}

fn prepared(mut session: TestSession) -> TestSession {
    session.backend_mut().moves_by_copy = true;
    session.backend_mut().spill_allowed = true;
    session.host_ram_budget = Some(ROOM);
    // Made on the first copy otherwise, which would change the counts below.
    session.own_space().unwrap();
    session
}

/// Pauses and polls until there is nothing left to move.
fn pause_until_quiet(session: &mut TestSession) {
    let now = Instant::now();
    session.pause(now);
    while session.poll(now) == Waiting::Urgent {}
}

/// Each address the allocation is mapped at: the space, where, and how long.
fn places(session: &TestSession, handle: u32) -> Vec<(guesthouse_backend::SpaceId, u64, u64)> {
    let mappings = session.allocations[&handle].mappings.iter();
    mappings.map(|mapping| (mapping.space, mapping.address, mapping.length)).collect()
}

fn mapped(session: &mut TestSession) -> u32 {
    let (_, handle) = allocate(session, private(BIG));
    assert_eq!(map(session, handle, 0, 0, 0).1, SUCCESS);
    handle
}

#[test]
fn a_pause_moves_an_allocation_to_host_ram_and_back_at_the_same_addresses() {
    let mut session = copying_session();
    let handle = mapped(&mut session);
    assert_eq!(map(&mut session, handle, PLACED, 1, 2), (PLACED, SUCCESS));
    let before = places(&session, handle);
    let (card, blocks) =
        (session.allocations[&handle].memory.unwrap(), session.backend().live_memory_blocks());

    pause_until_quiet(&mut session);
    let host = session.allocations[&handle].memory.unwrap();
    assert_eq!(session.backend().spilled, [host]);
    assert_eq!(session.backend().preserved, [(card, host, BIG)]);
    assert_eq!(places(&session, handle), before);
    assert_eq!((session.video_use().on_card, session.video_use().spilled), (0, BIG));
    assert_eq!(session.released_video_memory(), BIG);
    assert_eq!(session.backend().release_calls, 0, "the backend isn't asked to do it as well");

    session.resume(Instant::now());
    let back = session.allocations[&handle].memory.unwrap();
    assert_eq!(session.backend().preserved[1..], [(host, back, BIG)]);
    assert_eq!(places(&session, handle), before);
    for &(space, address, length) in &before {
        assert_eq!(session.backend().mapped_length(space, address), Some(length));
    }
    assert_eq!((session.video_use().on_card, session.video_use().spilled), (BIG, 0));
    assert_eq!(session.backend().live_memory_blocks(), blocks, "neither the first nor the host's is left");
}

#[test]
fn what_is_small_locked_or_fed_by_the_guest_itself_stays_on_the_card() {
    for reason in ["small", "locked", "in video for the cpu", "fed by the guest", "queue failed"] {
        let mut session = copying_session();
        let handle = if reason == "small" {
            allocate(&mut session, private(WORTH_MOVING / 2)).1
        } else {
            mapped(&mut session)
        };
        let space = session.allocations[&handle].mappings.first().map(|mapping| mapping.space);
        match reason {
            "small" => {}
            "locked" => assert_eq!(lock(&mut session, handle).0, SUCCESS),
            "in video for the cpu" => {
                session.allocations.get_mut(&handle).unwrap().in_video_for_cpu = true;
            }
            "fed by the guest" => {
                session.ring_spaces.insert(space.unwrap());
            }
            "queue failed" => {
                let context = create_context(&mut session, 0);
                let (queue, _, _) = create_queue(&mut session, context);
                session.queues.get_mut(&queue).unwrap().failed = true;
            }
            _ => unreachable!(),
        }
        let memory = session.allocations[&handle].memory;
        let copies = session.backend().preserved.len();
        pause_until_quiet(&mut session);
        assert_eq!(session.allocations[&handle].memory, memory, "{reason}");
        assert_eq!(session.backend().preserved.len(), copies, "{reason}");
        session.resume(Instant::now());
        assert_eq!(session.allocations[&handle].memory, memory, "{reason}");
    }
}

#[test]
fn the_display_drivers_slots_stay_as_the_viewer_holds_their_files() {
    let (session, _) = super::super::indirect::registered();
    let mut session = prepared(session);
    let slots: Vec<_> = session.frames.indirect.as_ref().unwrap().slots.clone();
    assert!(slots.iter().all(|slot| slot.size >= WORTH_MOVING));
    pause_until_quiet(&mut session);
    session.resume(Instant::now());
    for slot in slots {
        assert_eq!(session.allocations[&slot.allocation].memory, Some(slot.memory));
    }
}

#[test]
fn a_move_that_fails_leaves_the_allocation_as_it_was() {
    for failure in ["copy", "map"] {
        let mut session = copying_session();
        let handle = mapped(&mut session);
        let (memory, places) = (session.allocations[&handle].memory, places(&session, handle));
        let blocks = session.backend().live_memory_blocks();
        session.backend_mut().fail_next_preserve = failure == "copy";
        session.backend_mut().fail_next_map = failure == "map";
        pause_until_quiet(&mut session);
        assert_eq!(session.allocations[&handle].memory, memory, "{failure}");
        assert!(!session.allocations[&handle].spilled, "{failure}");
        assert_eq!(session.backend().live_memory_blocks(), blocks, "{failure}");
        for (space, address, length) in places {
            assert_eq!(session.backend().mapped_length(space, address), Some(length), "{failure}");
        }
        session.resume(Instant::now());
        // The next pause tries it again.
        pause_until_quiet(&mut session);
        assert!(session.allocations[&handle].spilled, "{failure}");
    }
}

#[test]
fn what_the_card_has_no_room_for_any_more_stays_in_host_ram_and_works() {
    let mut session = copying_session();
    let handle = mapped(&mut session);
    pause_until_quiet(&mut session);
    let host = session.allocations[&handle].memory;
    session.backend_mut().fail_next_allocation = true;
    session.resume(Instant::now());
    assert_eq!(session.allocations[&handle].memory, host);
    assert_eq!((session.video_use().on_card, session.video_use().spilled), (0, BIG));
    for (space, address, length) in places(&session, handle) {
        assert_eq!(session.backend().mapped_length(space, address), Some(length));
    }
    assert_eq!(lock(&mut session, handle).0, SUCCESS, "the CPU can have it as any other spilled one");
}

#[test]
fn what_stayed_in_host_ram_is_tried_again_at_the_end_of_the_next_pause() {
    let mut session = copying_session();
    let handle = mapped(&mut session);
    pause_until_quiet(&mut session);
    session.backend_mut().fail_next_allocation = true;
    session.resume(Instant::now());
    assert!(session.allocations[&handle].spilled);
    pause_until_quiet(&mut session);
    session.resume(Instant::now());
    assert!(!session.allocations[&handle].spilled);
    assert_eq!((session.video_use().on_card, session.video_use().spilled), (BIG, 0));
}

/// A guest that something else let go on before the daemon heard of it.
#[test]
fn nothing_comes_back_under_work_that_runs_already() {
    let mut session = copying_session();
    session.backend_mut().run_work = true;
    let handle = mapped(&mut session);
    let context = create_context(&mut session, 0);
    let (queue, _, fence) = create_queue(&mut session, context);
    pause_until_quiet(&mut session);
    let host = session.allocations[&handle].memory;
    submit(&mut session, queue, 1);
    session.resume(Instant::now());
    assert_eq!(session.allocations[&handle].memory, host, "its work hasn't ended");

    session.memory_mut().write_u64(fence, 1).unwrap();
    pause_until_quiet(&mut session);
    let space = session.allocations[&handle].mappings[0].space;
    session.ring_spaces.insert(space);
    session.resume(Instant::now());
    assert_eq!(session.allocations[&handle].memory, host, "nothing says whether its work has ended");

    session.ring_spaces.clear();
    session.pause(Instant::now());
    session.resume(Instant::now());
    assert!(!session.allocations[&handle].spilled);
}

#[test]
fn an_allocation_the_guest_dropped_or_locked_as_it_was_held_is_left_alone() {
    let mut session = copying_session();
    let (resource, dropped) = allocate(&mut session, private(BIG));
    let locked = mapped(&mut session);
    pause_until_quiet(&mut session);
    destroy(&mut session, resource, &[dropped]);
    assert_eq!(lock(&mut session, locked).0, SUCCESS);
    let memory = session.allocations[&locked].memory;
    let copies = session.backend().preserved.len();
    session.resume(Instant::now());
    assert_eq!(session.allocations[&locked].memory, memory);
    assert_eq!(session.backend().preserved.len(), copies);
}

#[test]
fn a_step_moves_no_more_than_host_ram_has_room_for() {
    let mut session = copying_session();
    let handles = [mapped(&mut session), mapped(&mut session)];
    let now = Instant::now();
    session.pause(now);
    session.host_ram_budget = Some(2 * BIG);
    assert_eq!(session.poll(now), Waiting::Urgent);
    assert!(handles.iter().all(|handle| session.allocations[handle].spilled), "both fit");

    let mut session = copying_session();
    let handles = [mapped(&mut session), mapped(&mut session)];
    session.host_ram_budget = Some(2 * BIG - 1);
    pause_until_quiet(&mut session);
    assert!(!handles.iter().any(|handle| session.allocations[handle].spilled), "all or nothing at first");
}

/// A copy that doesn't finish takes seconds, and a few of them stop all of the guest's GPU work.
#[test]
fn once_the_card_fails_a_copy_or_a_map_nothing_more_is_asked_of_it() {
    for failure in ["copy", "map"] {
        let mut session = copying_session();
        let handles: Vec<u32> = (0..3).map(|_| mapped(&mut session)).collect();
        let out = |session: &TestSession| {
            handles.iter().filter(|&handle| session.allocations[handle].spilled).count()
        };
        let fail = |session: &mut TestSession| {
            session.backend_mut().fail_next_preserve = failure == "copy";
            session.backend_mut().fail_next_map = failure == "map";
        };
        fail(&mut session);
        pause_until_quiet(&mut session);
        assert_eq!(out(&session), 0, "{failure} on the way out");
        session.resume(Instant::now());

        pause_until_quiet(&mut session);
        assert_eq!(out(&session), 3, "the next pause asks again");
        fail(&mut session);
        session.resume(Instant::now());
        assert_eq!(out(&session), 3, "{failure} on the way back");

        pause_until_quiet(&mut session);
        session.resume(Instant::now());
        assert_eq!(out(&session), 0, "{failure}: and the end of the next pause brings them all back");
    }
}

#[test]
fn the_way_back_never_goes_over_the_machines_cap() {
    let mut session = prepared(session_with(Some(BIG)));
    let first = mapped(&mut session);
    pause_until_quiet(&mut session);
    // Sent before the guest was held, and read when the first was out already.
    let second = mapped(&mut session);
    session.resume(Instant::now());
    assert_eq!(session.video_use().on_card, BIG);
    assert!(session.allocations[&first].spilled && !session.allocations[&second].spilled);

    pause_until_quiet(&mut session);
    session.resume(Instant::now());
    assert_eq!((session.video_use().on_card, session.video_use().spilled), (BIG, BIG));
}

#[test]
fn the_card_keeps_some_room_or_as_little_as_it_had() {
    const MIB: u64 = 1 << 20;
    // What was free before the pause, what is free as it ends, and how many of three come back.
    for (before, room, back) in [
        (1024 * MIB, 140 * MIB, 3),
        (1024 * MIB, 139 * MIB, 2),
        (1024 * MIB, 131 * MIB, 0),
        (1024 * MIB, 127 * MIB, 0),
        (2 * MIB, 14 * MIB, 3),
        (2 * MIB, 13 * MIB, 2),
        (0, 12 * MIB, 3),
    ] {
        let mut session = copying_session();
        let handles: Vec<u32> = (0..3).map(|_| mapped(&mut session)).collect();
        session.backend_mut().card_free = Some(before);
        pause_until_quiet(&mut session);
        // What the sensor says is old by now, so it is not gone by.
        session.backend_mut().card_free = Some(0);
        session.backend_mut().video_room = Some(room);
        session.resume(Instant::now());
        let on_card = handles.iter().filter(|&handle| !session.allocations[handle].spilled).count();
        assert_eq!(on_card, back, "{before:#x} {room:#x}");
        let used = back as u64 * BIG;
        assert_eq!(session.backend().video_room, Some(room - used), "what was held is free again");
    }
}

#[test]
fn a_process_that_lost_an_address_comes_off_the_gpu_before_the_guest_goes_on() {
    let mut session = copying_session();
    let handle = mapped(&mut session);
    let context = create_context(&mut session, 0);
    let (queue, _, _) = create_queue(&mut session, context);
    pause_until_quiet(&mut session);
    // The card's memory can't be mapped there, and then nor can the host's.
    session.backend_mut().refused_maps = 2;
    session.resume(Instant::now());
    assert!(session.queues[&queue].failed);
    assert!(session.allocations[&handle].spilled);
}

#[test]
fn the_daemons_own_map_of_a_surface_stays_uncached() {
    let mut session = copying_session();
    let mut block = surface_private(1024, 1024);
    // The stand-in's data says here that the card may cache it.
    block[16] = 1;
    let (_, handle) = allocate(&mut session, block);
    let (guests, _) = map(&mut session, handle, 0, 0, 0);
    let own = session.surface_address(handle).unwrap();
    pause_until_quiet(&mut session);
    session.resume(Instant::now());
    let how = |of: u64| -> Vec<bool> {
        let all = session.backend().mapped_cached.iter();
        all.filter(|&&(address, _)| address == of).map(|&(_, cached)| cached).collect()
    };
    assert_eq!(how(guests), [true; 3], "at first, on the way out and on the way back");
    assert_eq!(how(own), [false; 3]);
}
