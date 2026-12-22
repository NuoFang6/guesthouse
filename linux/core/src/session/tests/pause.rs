//! A pause of the whole VM, which may last hours: no deadline runs out while it lasts, and each has
//! as long left afterwards as it had before.

mod moved_out;

use super::*;
use crate::pending::{GATE_TIMEOUT, QUEUE_TIMEOUT};
use crate::{FAULT_WINDOW, MOST_FAULTS};

const AN_HOUR: Duration = Duration::from_secs(3600);
const A_SECOND: Duration = Duration::from_secs(1);

fn running_session() -> TestSession {
    let mut session = session();
    session.backend_mut().run_work = true;
    session
}

/// A queue of its own context. Returns (queue, context, fence).
fn queue_of(session: &mut TestSession) -> (u32, u32, u64) {
    let context = create_context(session, 0);
    let (queue, _, fence) = create_queue(session, context);
    (queue, context, fence)
}

#[test]
fn a_gate_held_across_an_hour_long_pause_stays_shut_and_opens_on_its_fence() {
    let mut session = running_session();
    let start = Instant::now();
    let (queue, context, _) = queue_of(&mut session);
    let (sync, _, fence) = create_fence(&mut session, 0);
    gpu_wait(&mut session, context, sync, 4);
    submit(&mut session, queue, 1);
    session.pause(start);
    assert_eq!(session.poll(start + AN_HOUR), Waiting::Nothing, "a settled pause sleeps without polling");
    assert!(session.backend().doorbells.is_empty(), "the gate's time ran out while paused");
    session.resume(start + AN_HOUR);
    let _ = session.poll(start + AN_HOUR + GATE_TIMEOUT - A_SECOND);
    assert!(session.backend().doorbells.is_empty(), "it has its time left");
    session.memory_mut().write_u64(fence, 4).unwrap();
    let _ = session.poll(start + AN_HOUR + GATE_TIMEOUT - A_SECOND);
    assert_eq!(session.backend().doorbells, [(queue, 1)]);
    assert!(session.gates.is_empty());
}

#[test]
fn a_gate_held_across_a_pause_gives_up_once_its_time_left_has_gone() {
    let mut session = running_session();
    let start = Instant::now();
    let (queue, context, _) = queue_of(&mut session);
    let (sync, _, _) = create_fence(&mut session, 0);
    gpu_wait(&mut session, context, sync, 4);
    submit(&mut session, queue, 1);
    session.pause(start);
    session.resume(start + AN_HOUR);
    let _ = session.poll(start + AN_HOUR + GATE_TIMEOUT + A_SECOND);
    assert_eq!(session.backend().doorbells, [(queue, 1)]);
}

#[test]
fn a_queue_with_work_in_flight_across_a_pause_is_not_failed_and_keeps_its_time() {
    let mut session = running_session();
    let start = Instant::now();
    let (queue, _, _) = queue_of(&mut session);
    submit(&mut session, queue, 1);
    session.pause(start + 2 * A_SECOND);
    let _ = session.poll(start + AN_HOUR);
    assert!(!session.queues[&queue].failed);
    assert!(!session.queues_settled());
    session.resume(start + AN_HOUR);
    let _ = session.poll(start + AN_HOUR + 2 * A_SECOND);
    assert!(!session.queues[&queue].failed, "it had three seconds left when paused");
    let _ = session.poll(start + AN_HOUR + 4 * A_SECOND);
    assert!(session.queues[&queue].failed);
    assert!(!session.gpu_work_stopped());
}

#[test]
fn fences_reached_while_paused_are_seen() {
    let mut session = running_session();
    let (queue, context, queue_fence) = queue_of(&mut session);
    let (sync, _, fence) = create_fence(&mut session, 0);
    submit(&mut session, queue, 1);
    send(&mut session, &signal_message(&[sync], &[context], &[7]));
    let start = Instant::now();
    session.pause(start);
    assert!(!session.queues_settled());
    session.memory_mut().write_u64(queue_fence, 1).unwrap();
    assert_eq!(session.poll(start + AN_HOUR), Waiting::Nothing, "nothing is left to watch");
    assert_eq!(session.memory().read_u64(fence).unwrap(), 7, "what waited for the work went on");
    assert!(session.queues_settled());
    assert!(session.is_paused());
}

/// Gives a new process a queue whose work never finishes, and lets it time out at `at`.
fn hang_one(session: &mut TestSession, process: u32, at: Instant) {
    let mut context = message(Command::CreateContext, 0x34);
    set_u32(&mut context, 8, process);
    let context = u32_at(&send(session, &context), 0x18).unwrap();
    let mut request = message(Command::CreateHardwareQueue, 0x48);
    set_u32(&mut request, 8, process);
    set_u32(&mut request, 0x38, context);
    set_u32(&mut request, 0x40, 4);
    let queue = u32_at(&send(session, &request), 0x1C).unwrap();
    submit(session, queue, 1);
    let _ = session.poll(at);
    assert!(session.queues[&queue].failed);
}

/// Faults just before a pause and one just after it, which are close together once the pause is
/// taken out, and far apart if it isn't.
fn faults_around_an_hour(pause: bool) -> bool {
    let mut session = running_session();
    let start = Instant::now();
    let first = start + QUEUE_TIMEOUT + A_SECOND;
    for process in 0..MOST_FAULTS as u32 - 1 {
        hang_one(&mut session, 100 + process, first);
    }
    if pause {
        session.pause(first);
        let _ = session.poll(first + AN_HOUR);
        session.resume(first + AN_HOUR);
    }
    hang_one(&mut session, 200, first + AN_HOUR + 2 * A_SECOND);
    session.gpu_work_stopped()
}

#[test]
fn the_fault_rate_does_not_count_paused_time() {
    assert!(AN_HOUR > FAULT_WINDOW);
    assert!(faults_around_an_hour(true), "two seconds of running apart");
    assert!(!faults_around_an_hour(false), "an hour apart");
}

#[test]
fn pausing_twice_keeps_the_first_pause() {
    let mut session = running_session();
    let start = Instant::now();
    let (queue, _, _) = queue_of(&mut session);
    submit(&mut session, queue, 1);
    session.pause(start);
    session.pause(start + AN_HOUR);
    session.resume(start + AN_HOUR);
    let _ = session.poll(start + AN_HOUR + QUEUE_TIMEOUT - A_SECOND);
    assert!(!session.queues[&queue].failed, "the whole hour was taken out");
}

#[test]
fn going_on_twice_or_without_a_pause_changes_nothing() {
    let mut session = running_session();
    let start = Instant::now();
    let (queue, _, _) = queue_of(&mut session);
    submit(&mut session, queue, 1);
    session.resume(start + AN_HOUR);
    assert!(!session.is_paused());
    let _ = session.poll(start + QUEUE_TIMEOUT + A_SECOND);
    assert!(session.queues[&queue].failed, "no pause, so no time was taken out");

    let mut session = running_session();
    let (queue, _, _) = queue_of(&mut session);
    submit(&mut session, queue, 1);
    session.pause(start);
    session.resume(start + AN_HOUR);
    session.resume(start + 2 * AN_HOUR);
    let _ = session.poll(start + AN_HOUR + QUEUE_TIMEOUT + A_SECOND);
    assert!(session.queues[&queue].failed, "only the one hour was taken out");
}

#[test]
fn a_queue_with_nothing_given_is_settled() {
    let mut session = running_session();
    let _ = queue_of(&mut session);
    assert!(session.queues_settled());
}

#[test]
fn video_memory_is_released_only_after_queues_settle_and_restored_on_resume() {
    let mut session = running_session();
    let alloc = allocate(&mut session, private(64 * 1024));
    assert_eq!(session.video_use().on_card, 64 * 1024);
    session.host_ram_budget = Some(1024 * 1024);
    session.backend_mut().release_bytes = 64 * 1024;
    let (queue, _, queue_fence) = queue_of(&mut session);
    let start = Instant::now();
    submit(&mut session, queue, 1);

    session.pause(start);
    assert_eq!(session.backend().release_calls, 0, "work is still on the card");
    assert_eq!(session.poll(start + A_SECOND), Waiting::Background, "keeps polling until settled");
    assert_eq!(session.backend().release_calls, 0);

    session.memory_mut().write_u64(queue_fence, 1).unwrap();
    assert_eq!(session.poll(start + 2 * A_SECOND), Waiting::Urgent, "there may be more to move");
    assert_eq!(session.backend().release_calls, 1);
    assert_eq!(session.poll(start + 2 * A_SECOND), Waiting::Nothing, "stops polling once all is away");
    assert_eq!(session.poll(start + 3 * A_SECOND), Waiting::Nothing);
    assert_eq!(session.backend().release_calls, 2, "asked until nothing moved, and not again");
    assert_eq!(session.backend().last_ram_budget, Some(1024 * 1024));
    assert_eq!(session.video_use().on_card, 0);
    assert_eq!(session.video_use().spilled, 64 * 1024);

    session.resume(start + AN_HOUR);
    assert_eq!(session.backend().restore_calls, 1);
    assert_eq!(session.video_use().on_card, 64 * 1024);
    assert_eq!(session.video_use().spilled, 0);
    let _ = alloc;
}

/// A paused session whose guest has `STEPS` steps of video memory, none of it moved yet.
fn paused_with_steps_to_move(start: Instant) -> TestSession {
    let mut session = running_session();
    let _ = allocate(&mut session, private(STEPS * STEP));
    session.host_ram_budget = Some(1024 * 1024);
    session.backend_mut().release_bytes = STEPS * STEP;
    session.backend_mut().release_step = STEP;
    session.pause(start);
    session
}

const STEP: u64 = 64 * 1024;
const STEPS: u64 = 4;

#[test]
fn a_pause_answers_before_any_video_memory_moves_and_moves_one_step_a_poll() {
    let start = Instant::now();
    let mut session = paused_with_steps_to_move(start);
    assert_eq!(session.backend().release_calls, 0, "the app hears that the daemon is parked first");
    assert!(session.is_paused() && session.queues_settled());
    for step in 1..=STEPS {
        assert_eq!(session.poll(start), Waiting::Urgent);
        assert_eq!(session.released_video_memory(), step * STEP);
    }
    assert_eq!(session.poll(start), Waiting::Nothing);
    assert_eq!(session.video_use().on_card, 0);
    session.resume(start + AN_HOUR);
    assert_eq!(session.backend().restore_calls, 1);
}

#[test]
fn a_vm_that_goes_on_between_two_steps_gets_back_what_had_moved_and_no_more_leaves() {
    let start = Instant::now();
    let mut session = paused_with_steps_to_move(start);
    let _ = session.poll(start);
    assert_eq!(session.released_video_memory(), STEP);
    session.resume(start + A_SECOND);
    assert_eq!(session.backend().restore_calls, 1);
    assert_eq!(session.released_video_memory(), 0);
    let _ = session.poll(start + A_SECOND);
    assert_eq!(session.backend().release_calls, 1, "nothing leaves the card while the VM runs");
}

#[test]
fn a_step_host_ram_has_no_room_for_ends_the_release_and_keeps_what_moved() {
    let start = Instant::now();
    let mut session = paused_with_steps_to_move(start);
    let _ = session.poll(start);
    session.host_ram_budget = Some(0);
    assert_eq!(session.poll(start), Waiting::Nothing);
    assert_eq!(session.released_video_memory(), STEP);
    session.resume(start + A_SECOND);
    assert_eq!(session.backend().restore_calls, 1);
}

#[test]
fn video_memory_stays_on_card_when_host_ram_budget_is_too_small() {
    let mut session = running_session();
    let _ = allocate(&mut session, private(64 * 1024));
    session.host_ram_budget = Some(32 * 1024);
    session.backend_mut().release_bytes = 64 * 1024;
    let start = Instant::now();
    session.pause(start);
    assert_eq!(session.backend().release_calls, 0);
    assert_eq!(session.video_use().on_card, 64 * 1024);
    assert_eq!(session.poll(start + A_SECOND), Waiting::Nothing);
    session.resume(start + A_SECOND);
    assert_eq!(session.backend().restore_calls, 0);
}

#[test]
fn parses_mem_available_from_proc_meminfo() {
    let sample = "MemTotal:       32768000 kB\nMemFree:        10000000 kB\nMemAvailable:   24576000 kB\n";
    assert_eq!(crate::session::pause::parse_mem_available_bytes(sample), Some(24_576_000 * 1024));
    assert_eq!(crate::session::pause::parse_mem_available_bytes("MemTotal: 100 kB\n"), None);
}
