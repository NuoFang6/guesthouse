//! What a Windows guest may ask for after its desktop's first picture, by Microsoft's public documents. Not yet
//! tested on a card.

use guesthouse_messages::allocation::PRIMARY;

use super::rows::{Desktop, Heard, byte};
use super::*;
use crate::kernel::Call;
use crate::picture::pages::PIXEL;

const GDI: u32 = 4;
const NEW_RESOURCE: u32 = 0x1;
const SHARED_BY_HANDLE: u32 = 0x42;
const ACROSS_CARDS: u32 = 0x800;
const GUEST_BACKED: u32 = 0x20020;

fn escape(flags: u32, data: &[u8]) -> Message {
    let size = data.len() as u32;
    Message::new(Command::DriverEscape).u32(8, 0).u32(12, flags).u32(16, size).u32(20, 0).then(data)
}

/// An escape that asks for the card to be at rest is answered like any other. An unknown one comes back as failed.
#[test]
fn an_escape_for_a_card_at_rest_is_answered_like_any_other() {
    const RESULT: usize = 0x48;
    let mut guest = Guest::new(Vendor::Amd);
    let calls = guest.standin.calls().len();
    let mut data = vec![0; 0x80 + 16];
    for (at, value) in [(0, 0x80), (4, 0x0001_0000), (8, 0x0600_7703)] {
        set_u32(&mut data, at, value);
    }
    let answer = guest.ask(&escape(0, &data));
    assert_ne!(u32_at(&answer, RESULT), Ok(0));
    assert_eq!(guest.ask(&escape(1, &data)), answer);
    // The others aren't supported.
    for flags in [2, 4, 8, 0x20, 0x80, 0x100, 0x8000_0001] {
        assert_eq!(guest.ask(&escape(flags, &data)), data, "{flags:#x}");
    }
    assert_eq!(guest.standin.calls().len(), calls);
    guest.finish();
}

/// The stand-in knows only the call that counts among a program's own contexts, as the driver's half does.
#[test]
fn a_priority_over_the_whole_pc_counts_among_the_programs_own() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let priority = |value: i32, own: u32| {
        Message::new(Command::SetContextPriority).u32(0, context).u32(4, value as u32).u32(8, own)
    };
    for (value, own, status) in [
        (7, 1, Status::SUCCESS),
        (8, 1, Status::INVALID_PARAMETER),
        (1, 0, Status::SUCCESS),
        (31, 0, Status::SUCCESS),
        (i32::MIN, 0, Status::SUCCESS),
    ] {
        assert_eq!(guest.status(&priority(value, own)), status, "{value}, {own}");
    }
    let asked = guest.standin.calls().iter().filter(|call| **call == Call::SetContextPriority).count();
    assert_eq!(asked, 4);
    guest.finish();
}

/// The stand-in calls it wrong if it hears of the flag.
#[test]
fn memory_that_may_come_with_anything_in_it_is_asked_for_empty() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let private = guest.private_data(0x1000);
    let answer = guest.ask(&create_allocations(device, 0, 0x4_0000, &[&private]));
    assert_eq!(status_at(&answer, 0), Status::SUCCESS);
    assert_ne!(entry(&answer, 0).handle, 0);
    let said = lock(&guest.program.session.pen.said).clone();
    let left_out = "allocations without a resource, made with flags 0x40000 for its resource and 0x0 of its own, of \
                    which Windows got 0x0 and 0x0, so without 0x40000 and 0x0";
    assert!(said.iter().any(|line| line == left_out), "{said:?}");
    guest.finish();
}

/// Each of these gets a no, and the program keeps its device and can go on.
#[test]
fn what_is_not_supported_gets_a_no_and_costs_nothing() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let private = guest.private_data(0x1000);

    // A program's own memory: one row, as long as the memory, in no format.
    let describe = Message::new(Command::DescribeStandardAllocation).u32(0, GDI).u32(4, 1024).u32(8, 0);
    let answer =
        guest.ask(&describe.u32(16, 0x1_0000).u32(20, 1).u32(24, 0).u32(28, 0).u32(32, 0).u32(36, 0));
    assert_eq!(status_at(&answer, 0), Status::SUCCESS);
    let own = answer[36..36 + u32_at(&answer, 4).unwrap() as usize].to_vec();
    let own_flags = NEW_RESOURCE | SHARED_BY_HANDLE | ACROSS_CARDS | GUEST_BACKED;
    // Neither half of that flag gets by, alone or with a window's flags.
    let window = NEW_RESOURCE | SHARED_BY_HANDLE | ACROSS_CARDS | 0x414;

    // What the display's driver sends to draw with the card, and for its turn on it.
    let (draw, turn) = (Message::new(Command::Unknown(40)), Message::new(Command::Unknown(47)));
    let left = guest.standin.left().len();
    for (name, message) in [
        ("a program's own memory", create_allocations(device, 0, own_flags, &[&own])),
        (
            "a window's picture in the program's own memory",
            create_allocations(device, 0, window | 0x20, &[&own]),
        ),
        ("the same in a section", create_allocations(device, 0, window | 0x2_0000, &[&own])),
        (
            "memory for two cards that nobody can open",
            create_allocations(device, 0, NEW_RESOURCE | ACROSS_CARDS, &[&private]),
        ),
        (
            "memory for two cards by a number",
            create_allocations(device, 0, NEW_RESOURCE | 0x2 | ACROSS_CARDS, &[&private]),
        ),
        ("memory for two cards without a resource", create_allocations(device, 0, ACROSS_CARDS, &[&private])),
        ("a surface that a screen could show", create_allocations(device, 0, 0x20_0000, &[&private])),
        ("the display's drawing", draw.u32(0, device).u32(4, context)),
        ("the display's turn", turn.u32(0, device).u32(4, context)),
        ("statistics", Message::new(Command::QueryStatistics).u32(0x324, 0)),
    ] {
        assert_eq!(guest.status(&message), Status::NOT_SUPPORTED, "{name}");
    }
    // A fence that a screen's rhythm raises. The answer has a handle and no status.
    assert_eq!(u32_at(&guest.ask(&create_sync_object(device, 6, 0, 0)), 0), Ok(0));

    assert_eq!(guest.standin.left().len(), left);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    guest.finish();
}

/// Direct3D gives back all it has after it lost its device, with which Windows has taken that back already.
#[test]
fn what_went_with_a_device_is_given_back_with_few_words() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let fences: Vec<u32> = (0..50).map(|_| guest.fence(device).handle).collect();
    let paging = guest.ask(&Message::new(Command::CreatePagingQueue).u32(0, device).u32(4, 0));
    let paging = u32_at(&paging, 0).unwrap();
    assert_eq!(guest.status(&Message::new(Command::DestroyDevice).u32(0, device)), Status::SUCCESS);
    let lines = |guest: &Guest| guest.program.session.lines.load(Ordering::Relaxed);
    let before = lines(&guest);
    for fence in fences {
        let back = Message::new(Command::DestroySyncObject).u32(0, fence);
        assert_eq!(guest.status(&back), Status::INVALID_PARAMETER, "the guest hears it each time");
    }
    for _ in 0..2 {
        let back = Message::new(Command::DestroyPagingQueue).u32(0, paging);
        assert_eq!(guest.status(&back), Status::INVALID_PARAMETER);
    }
    assert_eq!(lines(&guest) - before, 3);
    guest.finish();
}

/// What the compositor's frames have.
const SIDES: (u32, u32) = (800, 600);

/// The compositor's first frame as it was seen on a card, up to its copy, and then what is likely to come: it has the
/// card say when it's done, waits for that, and gives a token for the next one. There are three of them, each on a surface
/// of its own. All of it goes well, but for the copy if that is to go otherwise. Gives the surface that they are copied to,
/// and what describes that.
fn three_frames(guest: &mut Guest, device: u32, context: u32, copied: Status) -> (u32, Vec<u8>) {
    let surface = |guest: &mut Guest, kind: u32, format: u32, entry_flags: u32| {
        let ask = Message::new(Command::DescribeStandardAllocation).u32(0, kind).u32(4, 1024).u32(8, 0);
        let ask = ask.u32(16, SIDES.0).u32(20, SIDES.1).u32(24, format).u32(28, 60).u32(32, 1).u32(36, 0);
        let answer = guest.ask(&ask);
        assert_eq!(status_at(&answer, 0), Status::SUCCESS);
        let private = answer[36..36 + u32_at(&answer, 4).unwrap() as usize].to_vec();
        let make = create_allocations(device, 0, NEW_RESOURCE | SHARED_BY_HANDLE, &[&private]);
        let answer = guest.ask(&make.u32(40, entry_flags));
        assert_eq!(status_at(&answer, 0), Status::SUCCESS);
        (entry(&answer, 0).handle, private)
    };
    let screens = [0; 3].map(|_| surface(guest, 1, 21, PRIMARY).0);
    let (staging, private) = surface(guest, 3, 22, 0);
    let fence = guest.fence(device);
    let lock = Message::new(Command::LockForCpu).u32(0, device).u32(4, staging).u64(8, 0);
    assert_eq!(status_at(&guest.ask(&lock), 0), Status::SUCCESS);

    for (number, screen) in (1..).zip(screens) {
        assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
        let copy = Message::new(Command::CopyToStaging).u32(0, device).u32(4, context).u32(8, screen);
        let copy = copy.u32(12, staging).u32(24, SIDES.0).u32(28, SIDES.1).u32(40, SIDES.0).u32(44, SIDES.1);
        assert_eq!(guest.status(&copy.u32(52, 0)), copied, "frame {number}");
        assert_eq!(guest.status(&signal(0, &[context], &[fence.handle], &[number])), Status::SUCCESS);
        assert_eq!(guest.status(&wait_on_cpu(device, &[fence.handle], &[number], number)), Status::SUCCESS);
        assert_eq!(guest.heard(), Notice::WakeEvent { event: number, release: 1 });
        let token = Message::new(Command::PresentToken).u32(0, context).u64(8, number).u64(16, 7).u64(24, 9);
        assert_eq!(guest.status(&token), Status::SUCCESS);
        assert_eq!(guest.heard(), Notice::PresentDone { token: [number, 7, 9] });
    }
    (staging, private)
}

#[test]
fn the_desktops_own_frames_are_copied_and_nothing_is_refused() {
    let mut desktop = Desktop::of(Guest::numbered(Vendor::Amd, 0x180));
    let (device, context) = (desktop.device, desktop.context);
    let (staging, private) = three_frames(&mut desktop.guest, device, context, Status::SUCCESS);
    // Each came from its own surface.
    let copied = desktop.heard().into_iter().filter_map(|heard| match heard {
        Heard::Copy(order) => Some((order.surface, order.size)),
        _ => None,
    });
    assert_eq!(copied.collect::<Vec<_>>(), [1, 2, 3].map(|surface| (surface, SIDES)));
    // And the picture is there, as the copier drew it.
    let pitch = crate::picture::in_rows(Vendor::Amd, &private).unwrap().pitch as usize;
    let line = SIDES.0 as usize * PIXEL;
    let there = desktop.reads(staging, pitch * SIDES.1 as usize);
    for (y, row) in there.chunks(pitch).enumerate() {
        assert!(row[..line].iter().enumerate().all(|(x, &is)| is == byte(y * line + x)), "row {y}");
    }
    desktop.finish();
}

/// It hears that there is no copy, and all else of its frames goes on.
#[test]
fn without_a_copier_only_the_copies_of_the_desktops_frames_are_refused() {
    let mut guest = Guest::numbered(Vendor::Amd, 0x180);
    guest.window.lacks_copier.store(true, Ordering::Relaxed);
    let device = guest.device();
    let context = guest.context(device);
    three_frames(&mut guest, device, context, Status::NOT_SUPPORTED);
    guest.finish();
}
