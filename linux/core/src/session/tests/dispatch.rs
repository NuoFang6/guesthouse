//! Which commands are answered, and what is said about the ones that are not.

use super::*;

#[test]
fn unknown_commands_are_not_supported() {
    let reply = send(&mut session(), &message(Command::Unknown(69), HEADER_SIZE));
    assert_eq!(status_of(&reply), Status::NOT_SUPPORTED.0);
}

#[test]
fn a_list_lent_over_vmbus_is_as_unknown_as_any_other_command() {
    let mut session = session();
    let unknown = send(&mut session, &message(Command::Unknown(69), HEADER_SIZE));
    let list = message(Command::SetGuestPageList, HEADER_SIZE + 16);
    assert_eq!(send(&mut session, &list), unknown);
    assert!(session.unknown_commands.contains(&45), "and the log says so");
}

#[test]
fn a_feature_question_is_answered_with_the_first_os_feature_on() {
    let mut asked = message(Command::IsFeatureEnabledGlobal, HEADER_SIZE + 8);
    set_u32(&mut asked, HEADER_SIZE, 0x1000_0000);
    let reply = send(&mut session(), &asked);
    assert_eq!(status_of(&reply), Status::SUCCESS.0);
    assert_eq!(reply.len(), 16);
}

#[test]
fn a_refused_command_is_shown_whole_in_hex_and_a_long_one_is_cut() {
    assert_eq!(Refused(&[0x00, 0xbb, 0x0f]).to_string(), "00bb0f");
    let long = Refused(&[0xaa; 1025]).to_string();
    assert_eq!(long.len(), 2 * 1024 + 3);
    assert!(long.ends_with("aa..."));
}

#[test]
fn something_too_short_to_read_is_not_supported() {
    assert_eq!(status_of(&send(&mut session(), &[0; 8])), Status::NOT_SUPPORTED.0);
}

#[test]
fn a_message_cut_short_fails_plainly() {
    let reply = send(&mut session(), &message(Command::CreateSyncObject, HEADER_SIZE));
    assert_eq!(reply, Status::UNSUCCESSFUL.0.to_le_bytes());
}

#[test]
fn plain_commands_answer_success() {
    for command in [Command::FlushDevice, Command::UnlockForCpu, Command::IsSyncObjectSignaled] {
        assert_eq!(send(&mut session(), &message(command, HEADER_SIZE)), SUCCESS.to_le_bytes());
    }
}

#[test]
fn residency_answers_have_two_values_and_a_status() {
    let reply = send(&mut session(), &message(Command::MakeResident, HEADER_SIZE));
    assert_eq!(reply, [0; 24]);
}

#[test]
fn registry_keys_answer_is_a_count_then_a_status() {
    assert_eq!(send(&mut session(), &message(Command::GetRegistryKeys, HEADER_SIZE)), [0; 8]);
}

#[test]
fn each_object_gets_its_own_handle() {
    let mut session = session();
    let first = send(&mut session, &message(Command::CreateDevice, HEADER_SIZE));
    let second = send(&mut session, &message(Command::CreateDevice, HEADER_SIZE));
    assert_eq!(status_of(&second) - status_of(&first), 0x40);
}

#[test]
fn a_command_without_a_handler_is_answered_as_not_supported_and_noted_once() {
    let mut session = session();
    let request = message(Command::Unknown(4242), HEADER_SIZE);
    for _ in 0..2 {
        assert_eq!(status_of(&send(&mut session, &request)), Status::NOT_SUPPORTED.0);
    }
    assert_eq!(session.unknown_commands.len(), 1);
    assert!(session.unknown_commands.contains(&4242));
}

fn priority_message(command: Command, resource: u32, handles: &[u32], priorities: &[u32]) -> Vec<u8> {
    let mut request = message(command, HEADER_SIZE + 4);
    request.extend_from_slice(&resource.to_le_bytes());
    request.extend_from_slice(&(handles.len() as u32).to_le_bytes());
    for word in handles.iter().chain(priorities) {
        request.extend_from_slice(&word.to_le_bytes());
    }
    request
}

#[test]
fn allocation_priorities_are_kept_and_read_back() {
    use guesthouse_messages::priority::NORMAL_PRIORITY;
    const SET: Command = Command::SetAllocationPriority;
    const GET: Command = Command::GetAllocationPriority;
    let mut session = session();
    let (resource, first) = allocate(&mut session, private(0x1000));
    let (_, second) = allocate(&mut session, private(0x1000));
    let read = |session: &mut TestSession, handles: &[u32]| {
        let answer = send(session, &priority_message(GET, resource, handles, &[]));
        assert_eq!(status_of(&answer), SUCCESS);
        (0..handles.len().max(1)).map(|index| u32_at(&answer, 4 + 4 * index).unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(read(&mut session, &[first, second]), [NORMAL_PRIORITY; 2]);
    let set = priority_message(SET, resource, &[first, second], &[0x1000_0000, 0x5000_0000]);
    assert_eq!(send(&mut session, &set), SUCCESS.to_le_bytes());
    assert_eq!(read(&mut session, &[first, second]), [0x1000_0000, 0x5000_0000]);
    assert_eq!(read(&mut session, &[second, first]), [0x5000_0000, 0x1000_0000]);
    // A resource named alone sets everything in it, and answers for its first allocation.
    let all = priority_message(SET, resource, &[], &[0x7000_0000]);
    assert_eq!(send(&mut session, &all), SUCCESS.to_le_bytes());
    assert_eq!(read(&mut session, &[]), [0x7000_0000]);
    assert_eq!(read(&mut session, &[first]), [0x7000_0000]);
}

#[test]
fn an_allocation_property_update_from_the_guest_is_answered_with_no_fence_to_wait_for() {
    const RECORDED: [&str; 2] = [
        "ac10010000000000805b034000000000380000000000000000770340809003400000008000000000000000000000000000000000000000000600000000000000",
        "08bc01000000000080c30440000000003800000000000000c0ee044080fb04400000008000000000000000000000000000000000000000000600000000000000",
    ];
    let mut session = session();
    for hex in RECORDED {
        let bytes: Vec<u8> =
            (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect();
        assert_eq!(send(&mut session, &bytes), [0; 16]);
    }
    assert!(session.unknown_commands.is_empty());
    let short = message(Command::UpdateAllocationProperty, HEADER_SIZE + 8);
    assert_eq!(status_of(&send(&mut session, &short)), Status::UNSUCCESSFUL.0);
}

#[test]
fn a_context_scheduling_priority_is_asked_for_and_normal() {
    let request = message(Command::GetContextSchedulingPriority, HEADER_SIZE + 8);
    assert_eq!(send(&mut session(), &request), [0; 8]);
}

#[test]
fn offered_allocations_are_taken_back_intact_with_no_fence() {
    let mut session = session();
    let mut offer = message(Command::OfferAllocations, HEADER_SIZE + 20);
    offer[HEADER_SIZE + 4] = 1;
    offer.extend_from_slice(&0x40u32.to_le_bytes());
    assert_eq!(send(&mut session, &offer), SUCCESS.to_le_bytes());
    let mut reclaim = message(Command::ReclaimAllocations, HEADER_SIZE + 16);
    reclaim[HEADER_SIZE + 8] = 1;
    reclaim[HEADER_SIZE + 13] = 1;
    reclaim.extend_from_slice(&0x40u32.to_le_bytes());
    assert_eq!(send(&mut session, &reclaim), [0; 16]);
    let short = message(Command::ReclaimAllocations, HEADER_SIZE + 8);
    assert_eq!(status_of(&send(&mut session, &short)), Status::UNSUCCESSFUL.0);
}

#[test]
fn a_short_priority_request_fails() {
    let mut session = session();
    let short = priority_message(Command::SetAllocationPriority, 1, &[2], &[]);
    assert_eq!(status_of(&send(&mut session, &short)), Status::UNSUCCESSFUL.0);
}

#[test]
fn a_device_answers_the_queued_limit_it_was_given() {
    use guesthouse_messages::queue::{
        DEFAULT_QUEUED_PRESENT_LIMIT, GET_QUEUED_PRESENT_LIMIT, SET_QUEUED_PRESENT_LIMIT,
    };
    const DEVICE: usize = HEADER_SIZE;
    const KIND: usize = HEADER_SIZE + 4;
    const LIMIT: usize = HEADER_SIZE + 8;
    let mut session = session();
    let device = status_of(&send(&mut session, &message(Command::CreateDevice, HEADER_SIZE)));
    let mut read = message(Command::SetQueuedLimit, HEADER_SIZE + 0x10);
    set_u32(&mut read, DEVICE, device);
    set_u32(&mut read, KIND, GET_QUEUED_PRESENT_LIMIT);
    set_u32(&mut read, LIMIT, 0xDEAD_BEEF);
    let answer = send(&mut session, &read);
    assert_eq!(u32_at(&answer, LIMIT - DEVICE), Ok(DEFAULT_QUEUED_PRESENT_LIMIT), "not the guest's field");
    assert_eq!(u32_at(&answer, 0x10), Ok(SUCCESS));
    let mut set = read.clone();
    set_u32(&mut set, KIND, SET_QUEUED_PRESENT_LIMIT);
    set_u32(&mut set, LIMIT, 1);
    assert_eq!(send(&mut session, &set)[..0x10], set[DEVICE..DEVICE + 0x10]);
    assert_eq!(u32_at(&send(&mut session, &read), LIMIT - DEVICE), Ok(1));
    let mut other = read.clone();
    set_u32(&mut other, DEVICE, device + 1);
    assert_eq!(u32_at(&send(&mut session, &other), LIMIT - DEVICE), Ok(DEFAULT_QUEUED_PRESENT_LIMIT));
    let mut destroy = message(Command::DestroyDevice, HEADER_SIZE + 4);
    set_u32(&mut destroy, DEVICE, device);
    assert_eq!(status_of(&send(&mut session, &destroy)), SUCCESS);
    assert_eq!(u32_at(&send(&mut session, &read), LIMIT - DEVICE), Ok(DEFAULT_QUEUED_PRESENT_LIMIT));
}

#[test]
fn a_32_bit_process_is_remembered_for_the_vendor() {
    let mut session = session();
    let mut request = message(Command::CreateProcess, 0x233);
    request[0x232] = 4;
    let process = status_of(&send(&mut session, &request));
    assert!(session.processes_32_bit.contains(&process));
    let mut request = message(Command::DestroyProcess, HEADER_SIZE);
    set_u32(&mut request, 8, process);
    send(&mut session, &request);
    assert!(!session.processes_32_bit.contains(&process));
}

#[test]
fn a_process_is_known_by_its_pid_in_the_guest_until_it_goes() {
    let mut session = session();
    let mut request = message(Command::CreateProcess, 0x233);
    set_u32(&mut request, 0x20, 6600);
    let process = status_of(&send(&mut session, &request));
    assert_eq!(session.guest_pids.get(&process), Some(&6600));
    let mut request = message(Command::DestroyProcess, HEADER_SIZE);
    set_u32(&mut request, 8, process);
    send(&mut session, &request);
    assert_eq!(session.guest_pids.get(&process), None);
}
