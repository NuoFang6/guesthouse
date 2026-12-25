use guesthouse_messages::wire::set_u32;

use super::*;
use crate::kernel::Call;

/// One good message of each kind that names something, with what it needs.
struct Everything {
    guest: Guest,
    messages: Vec<(&'static str, Message)>,
}

fn everything(vendor: Vendor) -> Everything {
    let mut guest = Guest::new(vendor);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x2000);
    let fence = guest.fence(device).handle;
    let paging = guest.ask(&Message::new(Command::CreatePagingQueue).u32(0, device).u32(4, 0));
    let paging = u32_at(&paging, 0).unwrap();
    let private = guest.private_data(0x1000);
    let on = |command| Message::new(command);
    let messages = vec![
        ("allocations", create_allocations(device, 0, 1, &[&private, &private])),
        // Before the lock, as what the guest sees stays on the card.
        ("eviction", on(Command::Evict).u32(0, device).u32(4, 0).u32(8, 1).then_u32(&[allocation])),
        ("lock", on(Command::LockForCpu).u32(0, device).u32(4, allocation)),
        ("context", create_context(device, &guest.context_data())),
        ("priority", on(Command::SetContextPriority).u32(0, context).u32(4, 1).u32(8, 1)),
        ("work", submit(context, &empty_work())),
        ("fence", create_fence(device, 0, 0)),
        ("signal", signal(0, &[context], &[fence], &[1])),
        ("signal by the processor", signal(device, &[], &[fence], &[1])),
        ("wait", wait_on_cpu(device, &[fence], &[1], 1)),
        ("wait of a context", wait_on_gpu(context, &[fence], &[1])),
        ("token", on(Command::PresentToken).u32(0, context).u64(24, 0)),
        ("paging queue", on(Command::CreatePagingQueue).u32(0, device).u32(4, 0)),
        ("residency", on(Command::MakeResident).u32(0, 0).u32(4, paging).u32(12, 1).then_u32(&[allocation])),
        (
            "map",
            on(Command::MapGpuAddresses).u32(0, paging).u32(32, allocation).u64(48, 1).u64(56, 1).u64(64, 0),
        ),
        ("reserve", on(Command::ReserveGpuAddresses).u64(32, 0x1_0000).u64(40, 0).u64(48, 0)),
        ("limit", on(Command::SetQueuedLimit).u32(0, device).u32(4, 2).u32(8, 0)),
        ("clock", on(Command::QueryClockCalibration).u32(4, 0)),
        ("memory", on(Command::QueryVideoMemory).u32(4, 0).u32(8, 0)),
        ("offer", on(Command::OfferAllocations).u32(0, device).u32(4, 1).u64(12, 0).then_u32(&[allocation])),
        ("state", on(Command::Unknown(28)).u32(0, device).u32(4, 1)),
    ];
    Everything { guest, messages }
}

/// Where a message's answer has its status, or a handle that is zero after a failure.
fn failed(message: &Message, answer: &[u8]) -> bool {
    let is_failure = |at| u32_at(answer, at).is_ok_and(|status| (status as i32) < 0);
    match message.command {
        Command::CreateContext => u32_at(answer, HEADER_SIZE) == Ok(0),
        Command::CreateSyncObject
        | Command::CreatePagingQueue
        | Command::Evict
        | Command::ReserveGpuAddresses
        | Command::QueryVideoMemory => answer.iter().all(|&byte| byte == 0),
        Command::MakeResident | Command::MapGpuAddresses => is_failure(16),
        Command::SetQueuedLimit => is_failure(16),
        Command::Unknown(28) => is_failure(56),
        _ => is_failure(0),
    }
}

#[test]
fn each_message_is_answered_as_it_should_be() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let Everything { mut guest, messages } = everything(vendor);
        for (name, message) in &messages {
            let answer = guest.ask(message);
            assert!(!failed(message, &answer), "{name}: {answer:x?}");
        }
        guest.finish();
    }
}

/// Cut anywhere, a message is refused, or it was only its padding. It never does more than it did whole.
#[test]
fn a_message_that_is_cut_short_never_gets_to_the_driver_in_part() {
    let Everything { mut guest, messages } = everything(Vendor::Amd);
    for (name, message) in &messages {
        // Whatever the card would say about it, its last word is a part of what it needs, but for two whose
        // last word is padding, or has a value that is taken when it's not there.
        if ["fence", "limit", "memory", "clock", "state", "lock"].contains(name) {
            continue;
        }
        let calls = guest.standin.calls().len();
        for cut in 1..message.bytes.len() - HEADER_SIZE {
            let short = message.clone().cut(cut);
            let answer = guest.ask(&short);
            // A private escape or a single flag byte may still be whole.
            if !failed(&short, &answer) {
                assert!(cut < 8, "{name} was done with {cut} bytes missing");
            }
        }
        if name.starts_with("allocations") {
            assert_eq!(guest.standin.calls().len(), calls, "{name}");
        }
    }
    guest.finish();
}

/// Each number of a message that is a handle, changed to that of something else.
#[test]
fn a_handle_of_the_wrong_kind_or_of_nothing_is_refused() {
    let Everything { mut guest, messages } = everything(Vendor::Amd);
    let known: Vec<u32> = {
        let objects = lock(&guest.program.session.objects);
        let mut all: Vec<u32> = objects.devices.keys().copied().collect();
        all.extend(objects.contexts.keys());
        all.extend(objects.allocations.keys());
        all.extend(objects.sync_objects.keys());
        all.extend(objects.paging_queues.keys());
        all
    };
    let mut tried = 0;
    for (name, message) in &messages {
        for at in (HEADER_SIZE..message.bytes.len() - 3).step_by(4) {
            let now = u32_at(&message.bytes, at).unwrap();
            if !known.contains(&now) {
                continue;
            }
            for other in known.iter().copied().chain([0x99, u32::MAX]).filter(|&other| other != now) {
                let mut wrong = message.clone();
                set_u32(&mut wrong.bytes, at, other);
                let answer = guest.ask(&wrong);
                if *name == "offer" {
                    // It says that nobody needs these for now, which is only taken note of.
                    continue;
                }
                assert!(failed(message, &answer), "{name} took {other:#x} for {now:#x}");
                tried += 1;
            }
        }
    }
    assert!(tried > 80, "{tried} were tried");
    guest.finish();
}

/// Any number of a message changed to extremes. Most are refused, some are fine, and the stand-in sees nothing
/// that it shouldn't in either case.
#[test]
fn no_number_gets_past_the_checks() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let Everything { mut guest, messages } = everything(vendor);
        for (name, message) in &messages {
            for at in (HEADER_SIZE..message.bytes.len() - 3).step_by(4) {
                for value in [0, 1, 2, 0x7F, 0x80, 0x1000, 0x10_0000, 0x7FFF_FFFF, 0x8000_0000, u32::MAX] {
                    let mut wrong = message.clone();
                    set_u32(&mut wrong.bytes, at, value);
                    guest.ask(&wrong);
                    assert_eq!(guest.standin.wrong(), [""; 0], "{name} with {value:#x} at {at:#x}");
                }
            }
        }
        guest.finish();
    }
}

#[test]
fn another_devices_things_are_refused() {
    let mut guest = Guest::new(Vendor::Amd);
    let (one, two) = (guest.device(), guest.device());
    let allocation = guest.allocation(one, 0x1000);
    let context = guest.context(one);
    let paging = guest.ask(&Message::new(Command::CreatePagingQueue).u32(0, two).u32(4, 0));
    let paging = u32_at(&paging, 0).unwrap();
    for message in [
        Message::new(Command::LockForCpu).u32(0, two).u32(4, allocation),
        Message::new(Command::MakeResident).u32(0, two).u32(4, paging).u32(12, 1).then_u32(&[allocation]),
        Message::new(Command::Evict).u32(0, two).u32(4, 0).u32(8, 1).then_u32(&[allocation]),
        Message::new(Command::MapGpuAddresses).u32(0, paging).u32(32, allocation).u64(48, 1).u64(64, 0),
        destroy_allocations(two, 0, &[allocation]),
    ] {
        assert!(failed(&message, &guest.ask(&message)), "{:?}", message.command);
    }
    let other = guest.context(two);
    let both = submit(context, &empty_work()).u32(24, 2).u32(32, other);
    assert_eq!(guest.status(&both), Status::INVALID_PARAMETER);
    guest.finish();
}

#[test]
fn work_with_wrong_private_data_never_gets_to_the_driver() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let empty = [empty_work(), vec![0]].concat();
    for private in [&b""[..], &[0xFF; 64], &empty] {
        assert_eq!(guest.status(&submit(context, private)), Status::INVALID_PARAMETER);
    }
    let good = submit(context, &empty_work());
    let too_long = good.clone().u32(296, 9);
    let far = good.clone().u64(0, 1 << 48).u32(8, 0x100);
    let most = good.clone().u32(24, 65);
    let primary = good.clone().u32(300, 1).u32(304, context);
    let history = good.clone().u32(368, 2);
    let flags = good.clone().u32(12, 1 << 7);
    for wrong in [too_long, far, most, primary, history, flags] {
        assert_ne!(guest.status(&wrong), Status::SUCCESS);
    }
    assert!(!guest.standin.calls().contains(&Call::Submit));
    // A frame's token is for the guest's own compositor, and the stand-in calls it wrong if it gets one.
    assert_eq!(guest.status(&good.u32(12, 0b10).u64(16, 0x1234)), Status::SUCCESS);
    guest.finish();
}

#[test]
fn no_escape_gets_past_here() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::new(vendor);
        let device = guest.device();
        let allocation = guest.allocation(device, 0x1000);
        let calls = guest.standin.calls().len();
        let escape = |kind: u32, flags: u32, data: &[u8]| {
            let size = data.len() as u32;
            Message::new(Command::DriverEscape)
                .u32(8, kind)
                .u32(12, flags)
                .u32(16, size)
                .u32(20, 0)
                .then(data)
        };
        // One that nobody knows goes back as it came, padded.
        assert_eq!(guest.ask(&escape(0, 0, &[7; 12])), [[7; 12].as_slice(), &[0; 4]].concat());
        assert_eq!(guest.ask(&escape(3, 0, &[7; 8])), [7; 8]);
        assert_eq!(guest.ask(&escape(0, 1, &[7; 8])), [7; 8]);
        // The driver asks for the host's number of an allocation, which is the one it has.
        let mut data = [0; 8];
        set_u32(&mut data, 4, allocation);
        assert_eq!(guest.ask(&escape(0, 0x40, &data)), data);
        assert_eq!(guest.standin.calls().len(), calls);
        guest.finish();
    }
}

/// The driver's own no is for NVIDIA's guests alone. The same question from one of AMD's comes back as it was sent, and
/// AMD's own questions get the answers they always got.
#[test]
fn only_nvidias_driver_hears_its_own_no() {
    use crate::vendor::amd::private_data;
    let escape = |data: &[u8]| {
        let size = data.len() as u32;
        Message::new(Command::DriverEscape).u32(8, 0).u32(12, 0).u32(16, size).u32(20, 0).then(data)
    };
    let mut asked = vec![0x11; 0x34];
    set_u32(&mut asked, 0x10, 0x0100_0152);
    let mut no = asked.clone();
    [(0x08, 0x30), (0x14, 1), (0x2C, -23i32 as u32)]
        .iter()
        .for_each(|&(at, value)| set_u32(&mut no, at, value));
    // The answer is padded.
    no.resize(0x38, 0);
    asked.resize(0x38, 0);

    let mut guest = Guest::new(Vendor::Nvidia);
    let calls = guest.standin.calls().len();
    (0..3).for_each(|_| assert_eq!(guest.ask(&escape(&asked[..0x34])), no));
    let said = lock(&guest.program.session.odd).clone();
    assert_eq!(said.iter().filter(|line| line.contains("the driver's own no")).count(), 1, "{said:?}");
    assert_eq!(guest.standin.calls().len(), calls);
    guest.finish();

    let mut guest = Guest::new(Vendor::Amd);
    let calls = guest.standin.calls().len();
    assert_eq!(guest.ask(&escape(&asked[..0x34])), asked);
    let mut own = vec![0; 0x90];
    [(0, 0x80), (4, 0x0001_0000), (8, 0x0600_7703)]
        .iter()
        .for_each(|&(at, value)| set_u32(&mut own, at, value));
    let mut answer = own.clone();
    assert!(private_data::escape::answer(&mut answer).is_ok());
    assert_ne!(answer, own);
    assert_eq!(guest.ask(&escape(&own)), answer);
    let said = lock(&guest.program.session.odd).clone();
    assert!(!said.iter().any(|line| line.contains("the driver's own no")), "{said:?}");
    assert_eq!(guest.standin.calls().len(), calls);
    guest.finish();
}

#[test]
fn a_full_window_and_a_failing_driver_leave_nothing_behind() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, 0x1000);
    let left = guest.standin.left().len();
    guest.window.full.store(true, Ordering::Relaxed);
    assert_eq!(u32_at(&guest.ask(&create_fence(device, 3, 0)), 0), Ok(0));
    let lock_message = Message::new(Command::LockForCpu).u32(0, device).u32(4, allocation);
    assert_eq!(guest.status(&lock_message), Status::NO_MEMORY);
    guest.window.full.store(false, Ordering::Relaxed);
    assert_eq!(guest.standin.left().len(), left);
    for call in [Call::CreateSyncObject, Call::CreateContext, Call::CreateAllocation, Call::CreateDevice] {
        guest.standin.fail_next(call, Status::NO_MEMORY);
    }
    let private = guest.private_data(0x1000);
    assert_eq!(u32_at(&guest.ask(&create_fence(device, 0, 0)), 0), Ok(0));
    assert_eq!(u32_at(&guest.ask(&create_context(device, &context_data())), 24), Ok(0));
    assert_eq!(guest.status(&create_allocations(device, 0, 0, &[&private])), Status::NO_MEMORY);
    assert_eq!(u32_at(&guest.ask(&Message::new(Command::CreateDevice).u32(0, 0)), 0), Ok(0));
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS, "the rest goes on");
    guest.finish();
}

#[test]
fn a_program_that_ends_in_the_middle_leaves_nothing() {
    let Everything { mut guest, messages } = everything(Vendor::Amd);
    guest.standin.hold_work(true);
    for (_, message) in &messages {
        guest.ask(message);
    }
    assert!(guest.standin.left().len() > 10);
    let end = Message::new(Command::DestroyProcess);
    assert_eq!(guest.status(&end), Status::SUCCESS);
    assert_eq!(guest.standin.left(), [""; 0]);
    guest.finish();
}

#[test]
fn messages_that_nobody_knows_are_answered() {
    let mut guest = Guest::new(Vendor::Amd);
    assert_eq!(guest.status(&Message::new(Command::Unknown(4000))), Status::NOT_SUPPORTED);
    let none = guest.send(&[0; 5], None).bytes;
    assert_eq!(status_at(&none, 0), Status::NOT_SUPPORTED);
    guest.finish();
}

/// A question that holds addresses is refused, and so is each kind that isn't on the list.
#[test]
fn no_question_with_an_address_gets_to_windows() {
    let mut guest = Guest::new(Vendor::Amd);
    let before = guest.standin.questions().len();
    let mut ask = |kind: u32, data: &[u8]| {
        let message = Message::new(Command::QueryAdapter).u32(0, kind).u32(4, data.len() as u32);
        let answer = guest.ask(&message.then(data));
        assert_eq!(answer[4..], *data, "{kind}");
        status_at(&answer, 0)
    };
    let mut to_an_address = Vec::new();
    put_u64(&mut to_an_address, 0);
    put_u64(&mut to_an_address, 0x1234_5678_0000);
    put_u64(&mut to_an_address, 0x1234_5678_1000);
    assert_eq!(ask(41, &to_an_address), Status::NOT_SUPPORTED);
    // Every kind there is and some that there aren't, with a size that none has.
    for kind in (0..200).filter(|&kind| ![0, 48].contains(&kind)) {
        assert_ne!(ask(kind, &[0; 23]), Status::SUCCESS, "{kind}");
    }
    assert_eq!(guest.standin.questions()[before..], []);
    guest.finish();
}

/// Private data has to be in the form that this card's driver reads. Which card it is comes from the card, and
/// not from the guest.
#[test]
fn an_allocation_in_another_cards_form_never_gets_to_the_driver() {
    use crate::vendor::amd::private_data::adapter::*;
    let made =
        |guest: &Guest| guest.standin.calls().iter().filter(|call| **call == Call::CreateAllocation).count();
    // RDNA3, then RDNA2, where a plain one is unusual.
    for (family, other, wrapped_is, odd) in
        [(145, 149, Status::INVALID_PARAMETER, 0), (149, 145, Status::SUCCESS, 1)]
    {
        let mut guest = Guest::of_family(family);
        let device = guest.device();
        let plain = guest.private_data(0x1000);
        let wrapped = amd::allocation::sample::wrapped(&plain);
        let look = |guest: &mut Guest, when: &str| {
            let before = made(guest);
            let status = guest.status(&create_allocations(device, 0, 0, &[&wrapped]));
            assert_eq!(status, wrapped_is, "{family}, {when}");
            assert_eq!(made(guest) - before, usize::from(status == Status::SUCCESS), "{family}, {when}");
            assert_eq!(guest.status(&create_allocations(device, 0, 0, &[&plain])), Status::SUCCESS);
        };
        look(&mut guest, "before it asked");
        // A question that has an answer of the guest's own in it already.
        guest.standin.be_silent();
        let mut own_answer = vec![0; HEADER_SIZE + BLOCK_SIZE];
        crate::standin::describe_amd(&mut own_answer, other);
        let size = own_answer.len() as u32;
        let ask = Message::new(Command::QueryAdapter).u32(0, QUERY_TYPE).u32(4, size).then(&own_answer);
        assert_eq!(guest.status(&ask), Status::SUCCESS);
        look(&mut guest, "after it answered itself");
        let said = lock(&guest.program.session.odd).clone();
        assert_eq!(said.len(), odd, "{family}: {said:?}");
        guest.finish();
    }
}

/// It has a size limit, and the log says that there was some.
#[test]
fn a_resources_own_driver_data_has_a_limit_and_is_said_once() {
    const NEW: u32 = 0x1;
    const SHARED: u32 = 0x3;
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::new(vendor);
        let device = guest.device();
        let private = guest.private_data(0x1000);
        let mut make = |flags: u32, bytes: usize| {
            let message = Message::new(Command::CreateAllocation)
                .u32(0, device)
                .u32(12, bytes as u32)
                .u32(16, 1)
                .u32(20, flags)
                .u64(32, 0)
                .then_u32(&[0, private.len() as u32, 0])
                .then(&vec![7; bytes])
                .then(&private);
            let status = guest.status(&message);
            let calls = guest.standin.calls();
            let made = calls.iter().filter(|call| **call == Call::CreateAllocation).count();
            // NVIDIA's rules say the form of the allocation's data besides, which is something else.
            let odd = lock(&guest.program.session.odd);
            let said = odd.iter().filter(|what| !what.contains("private data of an allocation, "));
            (status, made, said.count())
        };
        assert_eq!(make(NEW, 0), (Status::SUCCESS, 1, 0));
        assert_eq!(make(NEW, 16), (Status::SUCCESS, 2, 1));
        assert_eq!(make(NEW, 16), (Status::SUCCESS, 3, 1), "it's said already");
        assert_eq!(make(SHARED, 16), (Status::SUCCESS, 4, 2), "it's for something else");
        assert_eq!(make(NEW, 0x1_0000), (Status::SUCCESS, 5, 3));
        assert_eq!(make(NEW, 0x1_0001), (Status::INVALID_PARAMETER, 5, 3));
        guest.finish();
    }
}

/// The stand-in calls it wrong if it gets a number that Windows has no name for.
#[test]
fn a_kind_of_program_that_nobody_knows_is_not_named_to_the_driver() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    for (hint, is_said) in [(0, 0), (12, 0), (20, 0), (21, 1), (21, 1), (u32::MAX, 2)] {
        let answer = guest.ask(&create_context(device, &context_data()).u32(20, hint));
        assert_ne!(u32_at(&answer, HEADER_SIZE), Ok(0), "{hint}");
        assert_eq!(guest.odd().len(), is_said, "{hint}");
    }
    guest.finish();
}

/// They are what a Linux guest's kernel asks to say which card it has.
#[test]
fn a_guest_hears_the_cards_name_and_driver_model() {
    const NAME: usize = 8192;
    let mut guest = Guest::new(Vendor::Amd);
    let mut ask = |kind: u32, size: usize| {
        let message = Message::new(Command::QueryAdapter).u32(0, kind).u32(4, size as u32);
        let answer = guest.ask(&message.then(&vec![0; size]));
        (status_at(&answer, 0), answer[4..].to_vec())
    };
    let (status, name) = ask(66, NAME);
    assert_eq!(status, Status::SUCCESS);
    let units = name.as_chunks().0.iter().map(|&unit| u16::from_le_bytes(unit));
    let name: Vec<u16> = units.take_while(|&unit| unit != 0).collect();
    assert_eq!(String::from_utf16(&name).unwrap(), crate::standin::CARDS_NAME);
    let (status, model) = ask(13, 4);
    assert_eq!((status, u32_at(&model, 0)), (Status::SUCCESS, Ok(3100)));
    // As many letters as there are bytes.
    let (status, name) = ask(66, NAME / 2);
    assert_ne!(status, Status::SUCCESS);
    assert_eq!(name, [0; NAME / 2]);
    guest.finish();
}

#[test]
fn amds_driver_gets_each_part_of_the_cards_description() {
    use crate::vendor::amd::private_data::adapter::*;
    let mut guest = Guest::new(Vendor::Amd);
    let mut ask = |more: usize| {
        let size = HEADER_SIZE + more;
        let message = Message::new(Command::QueryAdapter).u32(0, QUERY_TYPE).u32(4, size as u32);
        let answer = guest.ask(&message.then(&vec![0; size]));
        assert_eq!(answer.len(), 4 + size);
        status_at(&answer, 0)
    };
    for more in [0, DIRECTORY_SIZE, ADAPTER_RECORD_SIZE, BLOCK_SIZE, 0x203] {
        assert_eq!(ask(more), Status::SUCCESS, "{more:#x}");
    }
    assert_eq!(ask(BLOCK_SIZE + 4), Status::NOT_SUPPORTED);
    guest.finish();
}
