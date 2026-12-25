// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the guest's programs are given together and what they are refused, with a process for each.

use super::*;

const MIB: u64 = 1 << 20;
/// A resource that others can open by a handle.
const SHARED: u32 = 0x42;

fn destroy(resource: &Resource) -> Message {
    let message = Message::new(Command::DestroyAllocation).u32(0, resource.device).u32(4, resource.handle);
    message.u32(8, 0).u32(12, 0b11)
}

fn open(device: u32, number: u32) -> Message {
    Message::new(Command::OpenResource).u32(0, device).u32(4, 0).u32(8, number).u32(12, 1).u64(16, 0)
}

/// Memory of so many bytes, and the number that others can open it by.
fn shared_memory(guest: &Guest, program: u32, device: u32, bytes: u64) -> (Resource, u32) {
    let resource = guest.memory(program, device, bytes, SHARED).unwrap();
    let share = Message::new(Command::CreateSharedObject).u32(0, resource.handle);
    let number = u32_at(&guest.ask(program, &share), 0).unwrap();
    assert_ne!(number, 0);
    (resource, number)
}

#[test]
fn what_a_guest_with_a_card_frees_stays_with_it() {
    let all = MIB as usize;
    let without = GuestMemory::new_shm(0, all).unwrap();
    assert_eq!(without.discard_range(0, all), Some(all));
    let guest = Guest::new(Vendor::Amd);
    assert_eq!(guest.card.programs.common().memory.discard_range(0, all), Some(0));
}

#[test]
fn all_programs_share_the_memory_that_the_guest_may_have() {
    let guest = Guest::made(Kernel::StandIn, Vendor::Amd, None, Some(64 * MIB));
    let (one, two) = (guest.program(), guest.program());
    let (first, second) = (guest.device(one), guest.device(two));
    let budget = |program| {
        let ask = Message::new(Command::QueryVideoMemory).u32(4, 0).u32(8, 0);
        u64_at(&guest.ask(program, &ask), 0).unwrap()
    };
    assert_eq!((budget(one), budget(two)), (64 * MIB, 64 * MIB));
    let kept = guest.memory(one, first, 40 * MIB, 0).unwrap();
    // Each could have that, but not both. Their drivers hear of it before.
    assert_eq!((budget(one), budget(two)), (64 * MIB, 24 * MIB));
    assert_eq!(guest.memory(two, second, 40 * MIB, 0).unwrap_err(), Status::NO_MEMORY);
    guest.memory(two, second, 24 * MIB, 0).unwrap();
    assert_eq!(guest.memory(one, first, MIB, 0).unwrap_err(), Status::NO_MEMORY);
    // What one gives back, or leaves behind, the other can have.
    assert_eq!(guest.status(one, &destroy(&kept)), Status::SUCCESS);
    guest.memory(two, second, 32 * MIB, 0).unwrap();
    guest.end(two);
    guest.memory(one, first, 60 * MIB, 0).unwrap();
    guest.end(one);
    guest.is_at_rest();
}

/// The others go on when one has all that it may have.
#[test]
fn a_program_that_makes_more_and_more_is_refused_in_the_end() {
    let guest = Guest::new(Vendor::Amd);
    let (one, two) = (guest.program(), guest.program());
    let first = guest.device(one);
    let create = Message::new(Command::CreateDevice).u32(0, 0);
    let made = (0..300).take_while(|_| guest.ask(one, &create) != [0; 4]).count();
    assert_eq!(made, 255, "and the one before");
    guest.device(two);
    let destroy = Message::new(Command::DestroyDevice).u32(0, first);
    assert_eq!(guest.status(one, &destroy), Status::SUCCESS);
    guest.device(one);
    guest.end(one);
    guest.end(two);
    guest.is_at_rest();
}

/// What is shared is on an account for as long as anybody has it or it has a name.
#[test]
fn shared_memory_counts_until_nobody_has_it() {
    let guest = Guest::made(Kernel::StandIn, Vendor::Amd, None, Some(64 * MIB));
    let programs = [0; 3].map(|_| guest.program());
    let devices = programs.map(|program| guest.device(program));
    let accounts = &guest.card.programs.common().accounts;
    let end_name = |number| guest.status(0, &Message::new(Command::DestroySharedObject).u32(0, number));
    let (shared, number) = shared_memory(&guest, programs[0], devices[0], 40 * MIB);
    let opened = guest.ask(programs[1], &open(devices[1], number));
    assert_eq!(u32_at(&opened, 4), Ok(Status::SUCCESS.0));
    assert_eq!(accounts.all(Goods::Memory), 40 * MIB, "it's there once");

    assert_eq!(guest.status(programs[0], &destroy(&shared)), Status::SUCCESS);
    // It has a name and one program has it, and then only that program.
    let end = Message::new(Command::DestroyProcess);
    for one_less in [&|| end_name(number), &|| guest.status(programs[1], &end)] as [&dyn Fn() -> Status; 2] {
        assert_eq!(guest.memory(programs[0], devices[0], 40 * MIB, 0).unwrap_err(), Status::NO_MEMORY);
        assert_eq!(one_less(), Status::SUCCESS);
    }
    let (_, number) = shared_memory(&guest, programs[0], devices[0], 40 * MIB);

    // The same if the maker's process is gone.
    let opened = guest.ask(programs[2], &open(devices[2], number));
    assert_eq!(u32_at(&opened, 4), Ok(Status::SUCCESS.0));
    assert_eq!(end_name(number), Status::SUCCESS);
    guest.end(programs[0]);
    assert_eq!(guest.memory(programs[2], devices[2], 40 * MIB, 0).unwrap_err(), Status::NO_MEMORY);
    guest.end(programs[2]);
    guest.is_at_rest();
}

fn wait_until_nothing_is_shared(guest: &Guest) {
    let until = Instant::now() + PATIENCE;
    while guest.card.programs.common().shares.count() > 0 {
        assert!(Instant::now() < until, "it's still shared");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Whoever has all that memory, ending the guest's programs gives some back. So must what only has a name.
#[test]
fn a_guest_loses_the_card_when_the_pc_is_out_of_memory() {
    let guest = Guest::new(Vendor::Amd);
    let (one, two) = (guest.program(), guest.program());
    let device = guest.device(one);
    let (shared, _) = shared_memory(&guest, one, device, MIB);
    assert_eq!(guest.status(one, &destroy(&shared)), Status::SUCCESS);
    shared_memory(&guest, two, guest.device(two), MIB);
    guest.end(one);
    let common = guest.card.programs.common();
    assert!(common.pc.left().unwrap() > 0);
    assert_eq!((common.shares.count(), common.brake.is_on()), (2, false));
    common.pc.is_short.store(true, Ordering::Relaxed);
    wait_until_nothing_is_shared(&guest);
    assert!(common.brake.is_on());
    assert_eq!(guest.ask(0, &Message::new(Command::CreateProcess)), [0; 4]);
    guest.is_at_rest();
}

/// Its graphics driver may be started anew without the guest. The next one knows nothing of what the last one named,
/// and begins with the same numbers.
#[test]
fn what_the_guests_kernel_named_goes_with_it() {
    let guest = Guest::new(Vendor::Amd);
    for _ in 0..3 {
        shared_memory(&guest, 0, guest.device(0), MIB);
        let one = guest.program();
        shared_memory(&guest, one, guest.device(one), MIB);
        guest.end(one);
        assert_eq!(guest.card.programs.common().shares.count(), 2);
        guest.card.channels.iter().for_each(|channel| channel.on_close());
        guest.open();
    }
    wait_until_nothing_is_shared(&guest);
    guest.is_at_rest();
}

/// A program of the last one may still have open what that shared, and by the same numbers.
#[test]
fn the_guests_next_kernel_waits_for_the_programs_of_the_last() {
    let guest = Guest::new(Vendor::Amd);
    let (_, number) = shared_memory(&guest, 0, guest.device(0), MIB);
    let one = guest.program();
    let device = guest.device(one);
    guest.fence(one, device);
    let opened = guest.ask(one, &open(device, number));
    assert_eq!(u32_at(&opened, 4), Ok(Status::SUCCESS.0));

    // It can't end while the guest sees its fence.
    guest.mapped.stuck.store(true, Ordering::Relaxed);
    guest.card.channels.iter().for_each(|channel| channel.on_close());
    guest.open();
    let create = guest.send(0, &Message::new(Command::CreateDevice).u32(0, 0));
    let until = Instant::now() + PATIENCE;
    while guest.mapped.refused.load(Ordering::Relaxed) < 3 {
        assert!(Instant::now() < until, "nobody tried");
        thread::sleep(Duration::from_millis(1));
    }
    guest.heard.borrow_mut().extend(std::iter::from_fn(|| guest.vgpu.pop_to_guest()));
    assert!(guest.heard.borrow().iter().all(|packet| packet.transaction_id != create), "it didn't wait");
    guest.mapped.stuck.store(false, Ordering::Relaxed);
    let device = u32_at(&guest.answer(create), 0).unwrap();
    shared_memory(&guest, 0, device, MIB);
    assert_eq!(guest.card.programs.common().shares.count(), 1);
    guest.card.channels.iter().for_each(|channel| channel.on_close());
    guest.is_at_rest();
}

/// The guest needn't wait until a program has opened it before it takes the name back and destroys the memory.
#[test]
fn shared_memory_counts_while_a_program_is_about_to_open_it() {
    let guest = Guest::made(Kernel::StandIn, Vendor::Amd, None, Some(64 * MIB));
    let (one, two) = (guest.program(), guest.program());
    let (first, second) = (guest.device(one), guest.device(two));
    let (shared, number) = shared_memory(&guest, one, first, 40 * MIB);
    // So much to do before that the process can't have opened it by then.
    let budget = Message::new(Command::QueryVideoMemory).u32(4, 0).u32(8, 0);
    (0..5000).for_each(|_| _ = guest.send(two, &budget));
    let opening = guest.send(two, &open(second, number));
    // The other channel doesn't wait for this one. By this answer all before it was read.
    guest.ask(one, &budget);
    let end_name = Message::new(Command::DestroySharedObject).u32(0, number);
    assert_eq!(guest.status(0, &end_name), Status::SUCCESS);
    assert_eq!(guest.status(one, &destroy(&shared)), Status::SUCCESS);
    assert_eq!(guest.memory(one, first, 40 * MIB, 0).unwrap_err(), Status::NO_MEMORY);
    assert_eq!(u32_at(&guest.answer(opening), 4), Ok(Status::SUCCESS.0));
    assert_eq!(guest.memory(one, first, 40 * MIB, 0).unwrap_err(), Status::NO_MEMORY);
    guest.end(two);
    guest.memory(one, first, 40 * MIB, 0).unwrap();
    guest.end(one);
    guest.is_at_rest();
}
