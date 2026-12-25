// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use guesthouse_gpupv::handles::type_of;
use guesthouse_gpupv::standin::ITS_WORK_HANGS;
use guesthouse_messages::notice::Notice;
use guesthouse_messages::standard::StandardSurface;
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_TERMINATE, TerminateProcess,
};

use super::*;
use crate::devices::vmbus::GuestBuffer;
use crate::pci::PciDevice;

/// As if the process had crashed.
pub(super) fn kill(number: u32) {
    // SAFETY: the number is of a process of this test's, which is still there.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, number);
        assert!(!process.is_null());
        assert_ne!(TerminateProcess(process, 7), 0);
        windows_sys::Win32::Foundation::CloseHandle(process);
    }
}

/// All that the process has open, as if somebody else had it too.
fn all_handles_of(number: u32) -> Vec<OwnedHandle> {
    const MOST: u64 = 0x1000;
    // SAFETY: the number is of a process of this test's, which is still there.
    let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, number) };
    assert!(!process.is_null());
    // SAFETY: opened just now, and nothing else owns it.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let copy = |handle: u64| {
        let mut ours: HANDLE = std::ptr::null_mut();
        // SAFETY: Windows checks the handle, there is a place for the new one, and nothing else owns that.
        unsafe {
            let (from, me) = (process.as_raw_handle(), GetCurrentProcess());
            let ok = DuplicateHandle(from, handle as HANDLE, me, &raw mut ours, 0, 0, DUPLICATE_SAME_ACCESS);
            (ok != 0).then(|| OwnedHandle::from_raw_handle(ours))
        }
    };
    (4..MOST).step_by(4).filter_map(copy).collect()
}

fn encoded(notice: Notice) -> Vec<u8> {
    let mut bytes = Vec::new();
    notice.encode(&mut bytes);
    bytes
}

pub fn wake(event: u64) -> Vec<u8> {
    encoded(Notice::WakeEvent { event, release: 1 })
}

pub fn context(guest: &Guest, program: u32, device: u32) -> u32 {
    let mut create = Message::new(Command::CreateContext).u32(4, device).u32(12, 1).u32(24, 0x40);
    let private = create.bytes.len();
    create.bytes.resize(private + 0x40, 0);
    set_u32(&mut create.bytes, private, 0x40);
    let context = u32_at(&guest.ask(program, &create), HEADER_SIZE).unwrap();
    assert_ne!(context, 0);
    context
}

#[test]
fn both_channels_are_offered_as_windows_does() {
    let guest = Guest::new(Vendor::Amd);
    let [global, vgpu] = guest.card.channels().map(|channel| channel.config());
    assert_eq!((global.mmio_size_mb, vgpu.mmio_size_mb), (8192, 0));
    assert_eq!((global.channel_flags, vgpu.channel_flags), (0x2000, 0x2000));
    // The card says which channel is its own.
    let named = [192, 200].map(|at| guest.card.render().config_read(at, 8).to_le_bytes()).concat();
    assert_eq!(named, vgpu.instance_id.as_bytes());
    assert_ne!(global.class_id, vgpu.class_id);
}

/// Windows lends the card a list of pages over one of its channels and names it by its handle, where Linux sends the
/// numbers themselves.
#[test]
fn a_surface_gets_the_pages_of_a_list_that_the_guest_has_lent_the_card() {
    const STAGING: u32 = 3;
    const IN_THE_GUEST: u32 = 0x20020;
    let guest = Guest::new(Vendor::Amd);
    let device = guest.device(0);
    let (width, height, pitch) = (64, 32, 256);
    let surface =
        StandardSurface { kind: STAGING, width, height, format: 0, pitch, refresh: (0, 0), source: 0 };
    let data = surface.record_data();
    let create = Message::new(Command::CreateAllocation).u32(0, device).u32(16, 1).u32(20, IN_THE_GUEST);
    let mut create = create.u64(32, 0).u32(40, 0).u32(44, data.len() as u32).u32(48, 0);
    create.bytes.extend_from_slice(&data);
    let handle = u32_at(&guest.ask(0, &create), 0x10).unwrap();
    assert_ne!(handle, 0);

    let memory = &guest.card.programs.common().memory;
    let list = |numbers: &[u64]| GuestBuffer::of(memory, numbers);
    guest.vgpu.lend(1, list(&[5, 6]));
    guest.vgpu.lend(2, list(&[5]));
    guest.global.lend(3, list(&[9, 7]));
    let gone = list(&[5, 6]);
    gone.take_back();
    guest.vgpu.lend(4, gone);
    let set = |list| Message::new(Command::SetGuestPageList).u32(0, device).u32(4, handle).u32(8, list);
    for (what, number) in [("none that is lent", 0), ("too short", 2), ("one that it has back", 4)] {
        assert_eq!(guest.status(0, &set(number)), Status::INVALID_PARAMETER, "{what}");
    }
    let mut cut = set(1);
    cut.bytes.truncate(HEADER_SIZE + 8);
    assert_eq!(guest.status(0, &cut), Status::INVALID_PARAMETER);
    // Over the card's own channel, and over that of the guest's graphics kernel.
    assert_eq!(guest.status(0, &set(1)), Status::SUCCESS);
    assert_eq!(guest.status(0, &set(3)), Status::SUCCESS);
    drop(guest);
}

#[test]
fn two_programs_have_processes_of_their_own_and_share_a_fence() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let guest = Guest::new(vendor);
        let (one, two) = (guest.program(), guest.program());
        let (first, second) = (guest.device(one), guest.device(two));
        assert_ne!(guest.windows_number(one), guest.windows_number(two));
        assert_ne!(guest.windows_number(one), std::process::id());

        let made = guest.fence(one, first);
        assert_eq!(guest.card.programs.common().log.types(), ["Section"], "as the stand-in shares it");
        let opened = guest.ask(two, &open_fence(second, made.number));
        assert_eq!(u32_at(&opened, 4), Ok(Status::SUCCESS.0));
        let (theirs, at) = (u32_at(&opened, 0).unwrap(), u64_at(&opened, 16).unwrap());
        assert_ne!(made.at, at, "each has a page of its own to read it");
        assert!(at >= PLACE.0 && at + PAGE <= PLACE.0 + PLACE.1);

        assert_eq!(guest.status(two, &wait_on_cpu(second, theirs, 5, 0xE)), Status::SUCCESS);
        assert_eq!(guest.status(one, &raise(first, made.handle, 5)), Status::SUCCESS);
        assert_eq!((guest.mapped.read(made.at), guest.mapped.read(at)), (5, 5));
        guest.wait_for(|packet| (packet.payload == wake(0xE)).then_some(()));

        // The maker goes, and the other keeps it.
        guest.end(one);
        assert_eq!(guest.mapped.count(), 1);
        assert_eq!(guest.status(two, &raise(second, theirs, 6)), Status::SUCCESS);
        assert_eq!(guest.mapped.read(at), 6);
        guest.end(two);
        guest.is_at_rest();
    }
}

/// Each kind of message that asks for that, and the same event more than once.
#[test]
fn the_guests_kernel_hears_what_a_programs_messages_asked_for() {
    let guest = Guest::new(Vendor::Amd);
    let one = guest.program();
    let device = guest.device(one);
    let (context, fence) = (context(&guest, one, device), guest.fence(one, device));
    let token = Message::new(Command::PresentToken).u32(0, context).u64(8, 1).u64(16, 2).u64(24, 3);
    let event = Message::new(Command::SignalSyncObject).u32(4, 2).u32(8, 1).u64(24, 0xEE).u32(32, context);
    let wait = wait_on_cpu(device, fence.handle, 5, 0xE);
    for message in [&token, &event, &wait, &wait] {
        assert_eq!(guest.status(one, message), Status::SUCCESS);
    }
    assert_eq!(guest.status(one, &raise(device, fence.handle, 5)), Status::SUCCESS);
    let set = encoded(Notice::WakeEvent { event: 0xEE, release: 0 });
    for notice in [encoded(Notice::PresentDone { token: [1, 2, 3] }), set, wake(0xE), wake(0xE)] {
        guest.wait_for(|packet| (packet.payload == notice).then_some(()));
    }
    assert_eq!(guest.card.programs.common().asked.load(Ordering::Relaxed), 0);
    guest.end(one);
    guest.is_at_rest();
}

#[test]
fn a_program_knows_only_its_own_handles() {
    let guest = Guest::new(Vendor::Amd);
    let (one, two) = (guest.program(), guest.program());
    let (first, second) = (guest.device(one), guest.device(two));
    let fence = guest.fence(one, first);
    // Each has a device by some number. What is on it's another matter.
    assert_ne!(guest.status(two, &raise(second, fence.handle, 5)), Status::SUCCESS);
    assert_eq!(guest.mapped.read(fence.at), 0);
    // Nobody shares anything by this number, and there is no such program.
    assert_ne!(u32_at(&guest.ask(two, &open_fence(second, 0x0100_FFC0)), 4), Ok(0));
    assert_eq!(guest.ask(0x4000_FFC0, &Message::new(Command::CreateDevice).u32(0, 0)), [0; 4]);
}

#[test]
fn a_process_that_dies_takes_nothing_with_it_but_its_program() {
    let guest = Guest::new(Vendor::Amd);
    let (one, two) = (guest.program(), guest.program());
    let (first, second) = (guest.device(one), guest.device(two));
    let (lost, kept) = (guest.fence(one, first), guest.fence(two, second));
    let opened = guest.ask(two, &open_fence(second, lost.number));
    assert_eq!((u32_at(&opened, 4), guest.mapped.count()), (Ok(0), 3));

    kill(guest.windows_number(one));
    // Whether it's asked before that is seen or after, the guest gets an answer to each message.
    let asked: Vec<u64> = (0..50).map(|value| guest.send(one, &raise(first, lost.handle, value))).collect();
    for transaction in asked {
        assert_eq!(u32_at(&guest.answer(transaction), 0), Ok(Status::UNSUCCESSFUL.0));
    }
    let until = Instant::now() + PATIENCE;
    while guest.mapped.count() == 3 {
        assert!(Instant::now() < until, "its memory is still in the guest");
        thread::sleep(Duration::from_millis(1));
    }
    // The other goes on, with what the lost one had shared too.
    assert_eq!(guest.status(two, &raise(second, kept.handle, 3)), Status::SUCCESS);
    assert_eq!(guest.mapped.read(kept.at), 3);
    let theirs = u32_at(&opened, 0).unwrap();
    assert_eq!(guest.status(two, &raise(second, theirs, 4)), Status::SUCCESS);
    // It isn't started again behind the guest's back: its things are gone.
    assert_eq!(guest.ask(one, &Message::new(Command::CreateDevice).u32(0, 0)), [0; 4]);
    guest.end(one);
    guest.is_at_rest();
}

/// The VMM waits for the process itself, and not only for its pipes.
#[test]
fn a_process_that_dies_while_somebody_else_has_its_pipes_is_gone_too() {
    let guest = Guest::new(Vendor::Amd);
    let one = guest.program();
    let device = guest.device(one);
    let fence = guest.fence(one, device);
    assert_eq!(guest.mapped.count(), 1);
    let number = guest.windows_number(one);
    let its = all_handles_of(number);
    let files = its.iter().filter(|handle| type_of(handle.as_handle()).is_ok_and(|name| name == "File"));
    assert!(files.count() >= 3, "its pipes aren't among them");
    kill(number);
    // The pipe hasn't room for them all, and nobody reads there any more.
    const DATA: usize = 8192;
    let escape = Message::new(Command::DriverEscape).u32(16, DATA as u32).room_for(24 + DATA);
    let asked: Vec<u64> = (0..20).map(|_| guest.send(one, &escape)).collect();
    asked.into_iter().for_each(|transaction| drop(guest.answer(transaction)));
    assert_eq!(guest.status(one, &raise(device, fence.handle, 1)), Status::UNSUCCESSFUL);
    assert_eq!(guest.mapped.count(), 0);
    guest.end(one);
    guest.is_at_rest();
    drop(its);
}

/// The stand-in resets the card for this, because of the device's work.
fn hang(device: u32) -> Message {
    Message::new(Command::MarkDeviceFailed).u32(0, device).u32(4, ITS_WORK_HANGS)
}

#[test]
fn a_guest_whose_work_hangs_the_card_twice_loses_it() {
    let guest = Guest::new(Vendor::Amd);
    let programs = [0; 3].map(|_| guest.program());
    let devices = programs.map(|program| guest.device(program));
    let kept = guest.fence(programs[2], devices[2]);
    let brake = &guest.card.programs.common().brake;

    // Once can happen to anybody. The program is told, and the others go on.
    assert_eq!(guest.status(programs[0], &hang(devices[0])), Status::SUCCESS);
    guest.end(programs[0]);
    assert!(!brake.is_on());
    assert_eq!(guest.status(programs[2], &raise(devices[2], kept.handle, 3)), Status::SUCCESS);
    assert_eq!(guest.mapped.read(kept.at), 3);

    // The second time nobody asks how it went, and the card is gone for all programs.
    assert_eq!(guest.status(programs[1], &hang(devices[1])), Status::SUCCESS);
    let until = Instant::now() + PATIENCE;
    while guest.mapped.count() > 0 {
        assert!(Instant::now() < until, "the guest still has the card");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(brake.is_on());
    let create = Message::new(Command::CreateDevice).u32(0, 0);
    for program in [0, programs[1], programs[2]] {
        assert_eq!(guest.ask(program, &create), [0; 4]);
    }
    guest.is_at_rest();

    // A restart of the guest doesn't bring it back.
    guest.card.channels.iter().for_each(|channel| channel.on_reset());
    guest.is_at_rest();
    guest.open();
    assert_eq!(guest.ask(0, &Message::new(Command::CreateProcess)), [0; 4]);
    assert_eq!(guest.ask(0, &create), [0; 4]);
}

/// The guest says of each new program whether it's a 32-bit one, and that decides which of the driver's files it hears of.
#[test]
fn only_programs_that_the_guest_calls_32_bit_ones_hear_of_the_files_for_32_bits() {
    const FLAGS: usize = 0x232 - HEADER_SIZE;
    const DIRECT3D_11: u32 = 2;
    const SIZE: u32 = 524;
    let guest = Guest::new(Vendor::Amd);
    let ask = Message::new(Command::QueryAdapter).u32(0, 1).u32(4, SIZE).u32(8, DIRECT3D_11);
    let ask = ask.room_for(8 + SIZE as usize);
    // That flag alone, all others without it, none and all.
    let (yes, no) = ("eleven-32.dll", "standin.dll");
    for (flags, name) in [(4, yes), (!4, no), (0, no), (!0, yes)] {
        let create = Message::new(Command::CreateProcess).u32(FLAGS, flags);
        let program = u32_at(&guest.ask(0, &create), 0).unwrap();
        let answer = guest.ask(program, &ask);
        assert_eq!(u32_at(&answer, 0), Ok(Status::SUCCESS.0));
        let expected: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        assert_eq!(answer[8..8 + expected.len()], expected, "{flags:#x}");
        guest.end(program);
    }
    guest.is_at_rest();
}

/// It ends when Windows counts too many resets, whatever the programs' processes say. Whatever else ends it, nobody
/// could start a program any more.
#[test]
fn a_guest_loses_the_card_with_the_process_that_starts_its_programs() {
    let guest = Guest::new(Vendor::Amd);
    let one = guest.program();
    let device = guest.device(one);
    guest.fence(one, device);
    kill(guest.starters_number());
    let until = Instant::now() + PATIENCE;
    while guest.mapped.count() > 0 || !guest.card.programs.common().brake.is_on() {
        assert!(Instant::now() < until, "the guest still has the card");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(guest.ask(0, &Message::new(Command::CreateProcess)), [0; 4]);
    assert_eq!(guest.ask(0, &Message::new(Command::CreateDevice).u32(0, 0)), [0; 4]);
    guest.is_at_rest();
}

#[test]
fn a_program_that_ends_in_the_middle_leaves_nothing() {
    let guest = Guest::new(Vendor::Amd);
    let one = guest.program();
    let device = guest.device(one);
    let fence = guest.fence(one, device);
    // These wait for what never comes.
    for event in 1..20 {
        assert_eq!(guest.status(one, &wait_on_cpu(device, fence.handle, 100, event)), Status::SUCCESS);
    }
    let last = guest.send(one, &raise(device, fence.handle, 1));
    guest.end(one);
    guest.answer(last);
    assert_eq!(guest.mapped.count(), 0, "it's out of the guest before the guest hears that it has ended");
    // To end it once more, or one that never was, does nothing.
    guest.end(one);
    guest.end(0x1234);
    guest.is_at_rest();
}

#[test]
fn the_next_guest_finds_the_card_as_the_first_did() {
    let guest = Guest::new(Vendor::Amd);
    for _ in 0..3 {
        let one = guest.program();
        let (kernels, device) = (guest.device(0), guest.device(one));
        let fence = guest.fence(one, device);
        // The guest's kernel raises it by the number it's shared by.
        let raise = Message::new(Command::SignalFence).u32(0, fence.number).u64(8, 4);
        assert_eq!(guest.status(0, &raise), Status::SUCCESS);
        assert_eq!(guest.mapped.read(fence.at), 4);
        assert_ne!(kernels, 0);
        // It is reset, without a word to anybody.
        guest.send(one, &wait_on_cpu(device, fence.handle, 9, 1));
        guest.card.channels.iter().for_each(|channel| channel.on_reset());
        for channel in [&guest.global, &guest.vgpu] {
            while channel.pop_to_guest().is_some() {}
        }
        guest.heard.borrow_mut().clear();
        guest.is_at_rest();
        // What the last one asked is answered to nobody.
        assert!([&guest.global, &guest.vgpu].iter().all(|channel| channel.pop_to_guest().is_none()));
        guest.open();
        assert_eq!(guest.ask(one, &Message::new(Command::CreateDevice).u32(0, 0)), [0; 4], "it's unknown");
    }
}

/// Its program goes on in the guest, and may be using what it saw.
#[test]
fn where_a_process_had_its_memory_the_guest_finds_no_other_programs() {
    let guest = Guest::new(Vendor::Amd);
    let (one, two) = (guest.program(), guest.program());
    let fence = guest.fence(one, guest.device(one));
    let card = &guest.card;
    let window = &card.programs.common().window;
    let fill_in = |at| card.lost_memory().upgrade().unwrap().fill_in(at);
    assert!(!fill_in(fence.at));
    // SAFETY: the number is of a process that this test's guest started, and that is still there.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, guest.windows_number(one));
        assert_ne!(windows_sys::Win32::System::Threading::TerminateProcess(process, 7), 0);
        windows_sys::Win32::Foundation::CloseHandle(process);
    }
    let until = Instant::now() + PATIENCE;
    while window.shown() != (0, 1) {
        assert!(Instant::now() < until, "{:?}", window.shown());
        thread::sleep(Duration::from_millis(1));
    }
    assert!(fill_in(fence.at));
    assert_eq!(guest.mapped.read(fence.at), 0);
    let others = guest.fence(two, guest.device(two));
    assert_ne!(others.at / PAGE, fence.at / PAGE);
    // The guest ends the program too, and the place is free.
    guest.end(one);
    assert_eq!((window.shown(), guest.mapped.count()), ((1, 0), 1));
    assert!(!fill_in(fence.at));
    guest.end(two);
    guest.is_at_rest();
}

#[test]
fn memory_that_cant_be_taken_from_the_guest_is_never_given_back() {
    for reset in [false, true] {
        let guest = Guest::new(Vendor::Amd);
        let one = guest.program();
        let device = guest.device(one);
        let fence = guest.fence(one, device);
        let process = guest.windows_number(one);
        guest.mapped.stuck.store(true, Ordering::Relaxed);
        let end = guest.send(one, &Message::new(Command::DestroyProcess));
        let until = Instant::now() + PATIENCE;
        while guest.mapped.refused.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < until, "nobody tried");
            thread::sleep(Duration::from_millis(1));
        }
        if reset {
            guest.card.channels.iter().for_each(|channel| channel.on_reset());
            let refused = guest.card.wait_at_rest(Duration::from_millis(500)).unwrap_err();
            assert!(refused.starts_with('1'), "{refused}");
        }
        // The process is still there, as the guest still reads its memory.
        assert_eq!(guest.mapped.read(fence.at), 0);
        // SAFETY: only asks whether there is one by this number.
        let still = unsafe { OpenProcess(PROCESS_TERMINATE, 0, process) };
        assert!(!still.is_null());
        // SAFETY: opened just now.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(still) };
        guest.mapped.stuck.store(false, Ordering::Relaxed);
        if reset {
            guest.is_at_rest();
            assert!(!guest.heard.borrow().iter().any(|packet| packet.transaction_id == end));
        } else {
            assert_eq!(u32_at(&guest.answer(end), 0), Ok(Status::SUCCESS.0));
            assert_eq!(guest.mapped.count(), 0);
        }
    }
}

/// A guest's kernel and its first program come at the same moment, and its desktop's programs in a crowd.
#[test]
fn many_programs_can_start_at_once() {
    let guest = Guest::new(Vendor::Amd);
    let programs: Vec<u32> = (0..12).map(|_| guest.program()).collect();
    let create = Message::new(Command::CreateDevice).u32(0, 0);
    let asked: Vec<u64> = programs.iter().map(|&program| guest.send(program, &create)).collect();
    for transaction in asked {
        assert_ne!(guest.answer(transaction), [0; 4]);
    }
    programs.into_iter().for_each(|program| guest.end(program));
    guest.is_at_rest();
}

#[test]
fn a_guest_that_doesnt_read_its_answers_gets_them_later() {
    let guest = Guest::new(Vendor::Amd);
    let one = guest.program();
    let device = guest.device(one);
    let fence = guest.fence(one, device);
    // More than the ring of these tests has room for.
    const DATA: usize = 8192;
    let escape = Message::new(Command::DriverEscape).u32(16, DATA as u32).room_for(24 + DATA);
    let asked: Vec<u64> = (0..1000).map(|_| guest.send(one, &escape)).collect();
    let after = guest.send(one, &raise(device, fence.handle, 8));
    for transaction in asked {
        assert_eq!(guest.answer(transaction).len(), DATA);
    }
    assert_eq!(u32_at(&guest.answer(after), 0), Ok(0));
}

#[test]
fn work_that_is_held_back_ends_up_in_files() {
    let folder = tempfile::tempdir().unwrap();
    let guest = Guest::with(Vendor::Amd, Some(folder.path()));
    let one = guest.program();
    let device = guest.device(one);
    let context = context(&guest, one, device);
    for _ in 0..3 {
        assert_eq!(guest.status(one, &submit(context)), Status::SUCCESS);
    }
    guest.end(one);
    let mut files: Vec<_> =
        std::fs::read_dir(folder.path()).unwrap().map(|file| file.unwrap().path()).collect();
    files.sort();
    assert_eq!(files.len(), 3);
    assert!(files[2].ends_with(format!("work-00002-program-{one:x}.bin")));
    assert!(std::fs::read(&files[2]).unwrap().starts_with(b"work 3 of program"));

    let missing = folder.path().join("missing");
    assert!(super::super::held::Records::new(&missing).is_err());
}
