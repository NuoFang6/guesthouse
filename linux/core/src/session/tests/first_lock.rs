//! What a first lock waits for before it moves an allocation: only work an engine was handed after
//! the allocation was mapped in its space.

use super::*;

/// A running session with one queue, and an allocation of a page mapped in the guest's space.
fn with_queue() -> (TestSession, u32, u64) {
    let mut session = session();
    session.backend_mut().run_work = true;
    let context = create_context(&mut session, 0);
    let (queue, _, fence) = create_queue(&mut session, context);
    (session, queue, fence)
}

fn mapped_allocation(session: &mut TestSession) -> u32 {
    let (_, allocation) = allocate(session, private(0x1000));
    map(session, allocation, 0, 0, 0);
    allocation
}

fn lock_answer(session: &mut TestSession, allocation: u32) -> Answer {
    let mut request = message(Command::LockForCpu, 0x20);
    set_u32(&mut request, 0x1C, allocation);
    session.handle_message(&request, Some(ReplyTicket::default()), &mut Vec::new())
}

#[test]
fn work_handed_to_the_engine_after_the_mapping_holds_the_lock_until_it_ends() {
    let (mut session, queue, fence) = with_queue();
    let allocation = mapped_allocation(&mut session);
    submit(&mut session, queue, 1);
    assert_eq!(lock_answer(&mut session, allocation), Answer::Held);
    session.memory_mut().write_u64(fence, 1).unwrap();
    let _ = session.poll(Instant::now());
    let _ = session.poll(Instant::now());
    assert_eq!(session.take_replies().count(), 1);
    assert_eq!(session.backend().preserved.len(), 1);
}

#[test]
fn work_held_back_behind_a_wait_does_not_hold_the_lock() {
    let (mut session, queue, _) = with_queue();
    let (sync, _, _) = create_fence(&mut session, 0);
    let allocation = mapped_allocation(&mut session);
    gpu_wait(&mut session, queue, sync, 1);
    submit(&mut session, queue, 1);
    assert!(session.gates.contains_key(&queue), "the work waits here, not on the engine");
    assert_eq!(lock_answer(&mut session, allocation), Answer::Now);
    assert_eq!(session.backend().preserved.len(), 1, "started, so it is copied all the same");
}

#[test]
fn work_held_back_and_let_go_after_the_mapping_holds_the_lock() {
    let (mut session, queue, _) = with_queue();
    let (sync, _, sync_fence) = create_fence(&mut session, 0);
    gpu_wait(&mut session, queue, sync, 1);
    submit(&mut session, queue, 1);
    let allocation = mapped_allocation(&mut session);
    session.memory_mut().write_u64(sync_fence, 1).unwrap();
    let _ = session.poll(Instant::now());
    assert!(!session.gates.contains_key(&queue), "rung once the wait was over");
    assert_eq!(lock_answer(&mut session, allocation), Answer::Held, "it may name what was mapped first");
}

#[test]
fn work_handed_over_before_the_mapping_does_not_hold_the_lock() {
    let (mut session, queue, _) = with_queue();
    submit(&mut session, queue, 1);
    let allocation = mapped_allocation(&mut session);
    assert_eq!(lock_answer(&mut session, allocation), Answer::Now);
}

#[test]
fn work_in_a_space_the_allocation_has_left_does_not_hold_the_lock() {
    let (mut session, queue, _) = with_queue();
    let allocation = mapped_allocation(&mut session);
    submit(&mut session, queue, 1);
    let mut other = message(Command::CreateContext, 0x34);
    set_u32(&mut other, 8, PROCESS + 0x1000);
    send(&mut session, &other);
    let mapping = session.allocations[&allocation].mappings[0];
    let other_space = session.space_for(PROCESS + 0x1000).unwrap();
    let moved = crate::tables::Mapping { space: other_space, ..mapping };
    session.allocations.get_mut(&allocation).unwrap().mappings = vec![moved];
    assert_eq!(lock_answer(&mut session, allocation), Answer::Now);
}

/// A session whose QEMU lays video memory into the window, with allocations the driver asked to
/// have in CPU-visible video memory.
fn in_video_session(qemu_knows: bool) -> TestSession {
    let mut session = session();
    session.config.vram_lock = true;
    session.backend_mut().cpu_in_video = true;
    if qemu_knows {
        session.qemu_knows_window_maps();
    }
    session
}

fn entry_flags(session: &mut TestSession) -> (u32, u32, u32) {
    let reply = send(session, &create_message(0, &[private(0x1000)]));
    assert_eq!(status_of(&reply), SUCCESS);
    (u32_at(&reply, 4).unwrap(), u32_at(&reply, 0x10).unwrap(), u32_at(&reply, 0x18).unwrap())
}

#[test]
fn a_lock_leaves_video_memory_in_place_and_its_range_comes_back_once_qemu_restored_it() {
    let mut session = in_video_session(true);
    let (resource, handle, flags) = entry_flags(&mut session);
    assert_eq!(flags & CACHED_FOR_CPU, 0, "the guest maps the BAR write-combined");
    let (status, address) = lock(&mut session, handle);
    assert_eq!(status, SUCCESS);
    assert_eq!(session.memory().overlays, vec![(address, 0x1000)]);
    let events = session.take_window_events();
    assert!(matches!(events[..], [WindowEvent::Map { address: at, length: 0x1000, .. }] if at == address));
    assert!(session.backend().preserved.is_empty(), "nothing is copied to guest pages");
    assert_eq!(session.window_counts(), (1, 0));

    destroy(&mut session, resource, &[]);
    assert!(session.memory().overlays.is_empty(), "the daemon's view has the window's pages again");
    let events = session.take_window_events();
    assert!(matches!(events[..], [WindowEvent::Restore { address: at, length: 0x1000 }] if at == address));
    assert_eq!(session.window_counts(), (0, 1));

    // Until QEMU says it has restored the range, the next lock gets another one.
    let (_, handle, _) = entry_flags(&mut session);
    let (_, other) = lock(&mut session, handle);
    assert_ne!(other, address);
    session.window_restored(address);
    assert_eq!(session.window_counts(), (1, 0));
    let (_, handle, _) = entry_flags(&mut session);
    assert_eq!(lock(&mut session, handle).1, address, "handed out again once restored");
}

#[test]
fn without_a_qemu_that_knows_the_events_a_lock_moves_to_guest_pages_as_before() {
    let mut session = in_video_session(false);
    let (_, handle, flags) = entry_flags(&mut session);
    assert_eq!(flags & CACHED_FOR_CPU, CACHED_FOR_CPU);
    let (status, _) = lock(&mut session, handle);
    assert_eq!(status, SUCCESS);
    assert!(session.memory().overlays.is_empty());
    assert!(session.take_window_events().is_empty());
}

#[test]
fn memory_the_driver_wants_in_system_memory_moves_to_guest_pages_as_before() {
    let mut session = in_video_session(true);
    session.backend_mut().cpu_in_video = false;
    let (_, handle, flags) = entry_flags(&mut session);
    assert_eq!(flags & CACHED_FOR_CPU, CACHED_FOR_CPU);
    lock(&mut session, handle);
    assert!(session.memory().overlays.is_empty());
    assert!(session.take_window_events().is_empty());
}

#[test]
fn a_restore_qemu_was_never_asked_for_changes_nothing() {
    let mut session = in_video_session(true);
    session.window_restored(0x100_0000_0000);
    assert_eq!(session.window_counts(), (0, 0));
}

#[test]
fn a_failed_lock_copy_keeps_the_source_and_gives_back_the_window() {
    let mut session = session();
    let (_, handle) = allocate(&mut session, private(0x10000));
    let (mapped, _) = map(&mut session, handle, 0, 0, 0);
    let source = session.allocations[&handle].memory;
    session.work_started = 1;
    session.backend_mut().fail_next_preserve = true;
    assert_eq!(lock(&mut session, handle), (Status::UNSUCCESSFUL.0, 0));
    let allocation = &session.allocations[&handle];
    assert_eq!(allocation.memory, source);
    assert_eq!(allocation.guest_address, None);
    assert_eq!(allocation.mappings[0].address, mapped);
    assert_eq!(session.backend().live_memory_blocks(), 2);
    assert_eq!(lock(&mut session, handle), (SUCCESS, IO_SPACE + FENCE_AREA));
    assert_eq!(session.backend().live_memory_blocks(), 2);
    assert_eq!(session.backend().preserved.len(), 1);
}
