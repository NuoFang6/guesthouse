use super::*;
use guesthouse_backend::{FileRange, WINDOW_BASE};

#[test]
fn the_fence_block_goes_to_the_card_as_pages_of_the_window_file() {
    let mut session = session();
    let before = session.backend().adopted.len();
    let (_, _, fence) = create_fence(&mut session, 0);
    let adopted = &session.backend().adopted[before..];
    let whole_block = [FileRange { offset: fence - WINDOW_BASE, length: FENCE_AREA }];
    assert_eq!(adopted, [(FENCE_AREA, Some(whole_block.to_vec()))]);
    // Every space maps it, so the backend may give each its own.
    let block = session.fences.block.unwrap().memory;
    assert_eq!(session.backend().adopted_for_every_space, [block]);
}

#[test]
fn monitored_fences_start_at_the_value_asked() {
    let mut session = session();
    let (_, gpu_address, fence) = create_fence(&mut session, 7);
    assert_eq!(fence, IO_SPACE);
    assert_eq!(gpu_address, crate::GPU_RANGES[0].start);
    assert_eq!(session.memory().read_u64(fence).unwrap(), 7);
}

#[test]
fn each_fence_gets_its_own_page_in_the_block() {
    let mut session = session();
    let (_, first_gpu, first) = create_fence(&mut session, 0);
    let (_, second_gpu, second) = create_fence(&mut session, 0);
    assert_eq!(second - first, crate::FENCE_PAGE);
    assert_eq!(second_gpu - first_gpu, crate::FENCE_PAGE);
}

#[test]
fn a_freed_fence_comes_back_zeroed() {
    let mut session = session();
    let (handle, _, fence) = create_fence(&mut session, 9);
    destroy_sync(&mut session, handle);
    let (_, _, again) = create_fence(&mut session, 0);
    assert_eq!(again, fence);
    assert_eq!(session.memory().read_u64(again).unwrap(), 0);
}

#[test]
fn a_fence_stays_until_its_last_handle() {
    let mut session = session();
    let (handle, _, fence) = create_fence(&mut session, 0);
    let mut open = message(Command::OpenSyncObject, 0x20);
    set_u32(&mut open, 0x1C, handle);
    let reply = send(&mut session, &open);
    assert_eq!(u32_at(&reply, 4), Ok(SUCCESS));
    assert_eq!(u64_at(&reply, 16), Ok(fence));
    destroy_sync(&mut session, handle);
    assert_ne!(create_fence(&mut session, 0).2, fence);
    destroy_sync(&mut session, u32_at(&reply, 0).unwrap());
    assert_eq!(create_fence(&mut session, 0).2, fence);
}

#[test]
fn opening_an_unknown_sync_object_is_refused() {
    let mut open = message(Command::OpenSyncObject, 0x20);
    set_u32(&mut open, 0x1C, 0x999);
    assert_eq!(u32_at(&send(&mut session(), &open), 4), Ok(Status::INVALID_PARAMETER.0));
}

#[test]
fn fences_only_go_up() {
    let mut session = session();
    let (handle, _, fence) = create_fence(&mut session, 0);
    send(&mut session, &signal_message(&[handle], &[], &[5]));
    assert_eq!(session.memory().read_u64(fence).unwrap(), 5);
    send(&mut session, &signal_message(&[handle], &[], &[3]));
    assert_eq!(session.memory().read_u64(fence).unwrap(), 5);
}

#[test]
fn a_signal_reaches_a_fence_through_a_shared_handle() {
    let mut session = session();
    let (handle, _, fence) = create_fence(&mut session, 0);
    let mut request = message(Command::CreateSharedObject, 0x20);
    set_u32(&mut request, 0x18, handle);
    let shared = status_of(&send(&mut session, &request));
    let mut signal = message(Command::SignalFence, 0x28);
    set_u32(&mut signal, 0x18, shared);
    set_u64(&mut signal, 0x20, 8);
    send(&mut session, &signal);
    assert_eq!(session.memory().read_u64(fence).unwrap(), 8);
}

fn notification(session: &mut TestSession, event: u64) -> u32 {
    let mut request = message(Command::CreateSyncObject, 0x30);
    set_u32(&mut request, 0x20, 4);
    set_u64(&mut request, 0x28, event);
    status_of(&send(session, &request))
}

#[test]
fn a_notification_wakes_its_event_even_with_no_values() {
    let mut session = session();
    let handle = notification(&mut session, 0xE1);
    send(&mut session, &signal_message(&[handle], &[], &[]));
    let notices: Vec<_> = session.take_notices().collect();
    assert_eq!(notices, [Notice::WakeEvent { event: 0xE1, release: 0 }]);
}

pub(super) fn wait_message(objects: &[u32], values: &[u64], any: bool, event: u64) -> Vec<u8> {
    let mut request = message(Command::WaitOnCpu, 0x38);
    set_u32(&mut request, 0x1C, objects.len() as u32);
    set_u32(&mut request, 0x20, u32::from(any));
    set_u64(&mut request, 0x28, event);
    request[0x30] = 1;
    objects.iter().for_each(|object| request.extend_from_slice(&object.to_le_bytes()));
    values.iter().for_each(|value| request.extend_from_slice(&value.to_le_bytes()));
    request
}

#[test]
fn a_wait_already_satisfied_wakes_at_once() {
    let mut session = session();
    let (handle, _, _) = create_fence(&mut session, 5);
    send(&mut session, &wait_message(&[handle], &[5], false, 0xE));
    let notices: Vec<_> = session.take_notices().collect();
    assert_eq!(notices, [Notice::WakeEvent { event: 0xE, release: 1 }]);
}

#[test]
fn a_queue_progress_fence_can_be_signalled_and_waited_on() {
    let mut session = session();
    let context = create_context(&mut session, 0);
    let (_, progress, fence) = create_queue(&mut session, context);
    send(&mut session, &signal_message(&[progress], &[context], &[5]));
    assert_eq!(session.memory().read_u64(fence).unwrap(), 5);
    send(&mut session, &wait_message(&[progress], &[5], false, 0xE));
    let notices: Vec<_> = session.take_notices().collect();
    assert_eq!(notices, [Notice::WakeEvent { event: 0xE, release: 1 }]);
}

#[test]
fn a_wait_on_all_needs_every_fence() {
    let mut session = session();
    let (first, _, first_fence) = create_fence(&mut session, 0);
    let (second, _, second_fence) = create_fence(&mut session, 0);
    send(&mut session, &wait_message(&[first, second], &[1, 1], false, 0xE));
    session.memory_mut().write_u64(first_fence, 1).unwrap();
    assert!(session.poll(Instant::now()).any());
    assert_eq!(session.take_notices().count(), 0);
    session.memory_mut().write_u64(second_fence, 1).unwrap();
    assert!(!session.poll(Instant::now()).any());
    assert_eq!(session.take_notices().count(), 1);
}

#[test]
fn a_wait_on_any_needs_one_fence() {
    let mut session = session();
    let (first, _, fence) = create_fence(&mut session, 0);
    let (second, _, _) = create_fence(&mut session, 0);
    send(&mut session, &wait_message(&[first, second], &[1, 1], true, 0xE));
    assert_eq!(session.take_notices().count(), 0);
    session.memory_mut().write_u64(fence, 1).unwrap();
    let _ = session.poll(Instant::now());
    assert_eq!(session.take_notices().count(), 1);
}

#[test]
fn an_unknown_object_counts_as_reached() {
    let mut session = session();
    send(&mut session, &wait_message(&[0x999], &[100], false, 0xE));
    assert_eq!(session.take_notices().count(), 1);
}

#[test]
fn a_queues_progress_object_can_be_waited_on() {
    let mut session = session();
    session.backend_mut().run_work = true;
    let context = create_context(&mut session, 0);
    let (queue, progress, fence) = create_queue(&mut session, context);
    submit(&mut session, queue, 2);
    send(&mut session, &wait_message(&[progress], &[2], false, 0xE));
    assert_eq!(session.take_notices().count(), 0);
    session.memory_mut().write_u64(fence, 2).unwrap();
    let _ = session.poll(Instant::now());
    assert_eq!(session.take_notices().count(), 1);
}

#[test]
fn paging_queues_reuse_their_fences_apart_from_the_others() {
    let mut session = session();
    let reply = send(&mut session, &message(Command::CreatePagingQueue, HEADER_SIZE));
    assert_eq!(reply.len(), 24);
    let (queue, fence) = (status_of(&reply), u64_at(&reply, 8).unwrap());
    session.memory_mut().write_u64(fence, 3).unwrap();
    let mut destroy = message(Command::DestroyPagingQueue, 0x20);
    set_u32(&mut destroy, 0x18, queue);
    send(&mut session, &destroy);
    assert_ne!(create_fence(&mut session, 0).2, fence);
    let reply = send(&mut session, &message(Command::CreatePagingQueue, HEADER_SIZE));
    assert_eq!(u64_at(&reply, 8), Ok(fence));
    assert_eq!(session.memory().read_u64(fence).unwrap(), 0);
}
