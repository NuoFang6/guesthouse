// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What is done for a guest has to work also where it hasn't been in its RAM yet.

use super::super::super::memory::Access;
use super::*;

const MIB: u64 = 1 << 20;
const RAM: u64 = 16 * MIB;
/// Two pieces of the RAM that the guest doesn't get to by itself before they are needed.
const PLACE: u64 = 4 * MIB;
const NEXT: u64 = 8 * MIB;
const STAY: [u8; 2] = [0xeb, 0xfe];
/// An address of the guest that has its page table in the first piece, and its page in the second.
const FAR: u64 = 1 << 30;

fn put_far_away(mem: &GuestMemory, what: &[u8]) {
    let write = |address: u64, value: u64| mem.write_bytes(address, &value.to_le_bytes()).unwrap();
    write(PAGE_TABLES + 0x1008, PLACE | 7);
    write(PLACE, NEXT | 0x87);
    mem.write_bytes(NEXT, what).unwrap();
}

impl Code {
    fn tell(&mut self, address: u64) -> &mut Self {
        self.raw(&[0x8b, 0x04, 0x25]).raw(&(address as u32).to_le_bytes()); // mov eax, [address]
        self.raw(&[0xe7, 0x10 + MESSAGE as u8]) // out MESSAGE, eax
    }

    fn store(&mut self, address: u64, value: u32) -> &mut Self {
        self.raw(&[0xc7, 0x04, 0x25]).raw(&(address as u32).to_le_bytes()); // mov dword [address]
        self.raw(&value.to_le_bytes())
    }
}

/// Run the code until the guest has written to its ports `writes` times, and return what it wrote: with both pieces
/// there, with only the first, and with none. All of the RAM is in its page tables.
fn in_each_way(
    long: bool,
    code: &Code,
    writes: usize,
    prepare: impl Fn(&GuestMemory),
) -> Option<[Vec<(u64, usize, u64)>; 3]> {
    let run = |there: usize| {
        let vm = vm_with(1, &code.0, RAM as usize)?;
        let guest = guest_from(vm, long, 0, |_, bus| Some(bus as Arc<dyn VmbusExitHandler>));
        for piece in 1..RAM / (2 * MIB) {
            let entry = ((piece * 2 * MIB) | 0x87).to_le_bytes();
            guest.vm.mem.write_bytes(PAGE_TABLES + 0x2000 + piece * 8, &entry).unwrap();
        }
        prepare(&guest.vm.mem);
        let partition = &*guest.vm.partition;
        for place in [PLACE, NEXT].into_iter().take(there) {
            assert_eq!(partition.mappings.access(partition, place, 0), Access::Again);
        }
        guest.cpus.start();
        guest.wait_until("the guest is through", || guest.vm.ports.seen().len() >= writes);
        Some(guest.vm.ports.seen())
    };
    Some([run(2)?, run(1)?, run(0)?])
}

#[test]
fn a_call_finds_its_numbers_where_the_guest_has_not_been() {
    for long in [true, false] {
        for input in [POST, SLOW_SIGNAL] {
            let mut code = Code::default();
            code.set_hypercalls_up();
            if long {
                code.hypercall(input, PLACE)
            } else {
                code.hypercall_32(input, [PLACE, 0])
            };
            code.raw(&STAY);
            let numbers = |mem: &GuestMemory| mem.write_bytes(PLACE, &CONNECTION.to_le_bytes()).unwrap();
            let Some(seen) = in_each_way(long, &code, 1, numbers) else { return };
            assert_eq!(seen, [[(RESULT, 4, ANSWER)]; 3], "0x{input:x}, 64-bit: {long}");
        }
    }
}

#[test]
fn the_pages_of_hyper_v_can_be_where_the_guest_has_not_been() {
    const MESSAGES: u64 = PLACE;
    const EVENTS: u64 = PLACE + 0x1000;
    const HYPERCALLS: u64 = PLACE + 0x2000;
    const TIME: u64 = PLACE + 0x3000;
    const NEIGHBOUR: u64 = PLACE + 0x4000;
    // Of a SINT that nobody uses.
    const SLOT: u64 = MESSAGES + 8 * 256;
    let mut code = Code::default();
    code.write_msr(0x4000_0083, MESSAGES | 1).write_msr(0x4000_0082, EVENTS | 1).write_msr(0x4000_0080, 1);
    code.write_msr(0x4000_0000, 0x8100 << 48 | 1 << 16).write_msr(0x4000_0001, HYPERCALLS | 1);
    code.write_msr(0x4000_0021, TIME | 1);
    code.store(SLOT, 0x1122_3344).store(EVENTS, 0x5566);
    code.store(NEIGHBOUR, 0x7788).tell(NEIGHBOUR).tell(SLOT).tell(EVENTS);
    code.load(FAST_SIGNAL, CONNECTION.into()).raw(&[0x48, 0xb8]).raw(&HYPERCALLS.to_le_bytes()); // mov rax
    code.raw(&[0xff, 0xd0, 0xe7, 0x10 + RESULT as u8]); // call rax; out RESULT, eax
    // Without them it finds its own memory in their place, as it was.
    code.write_msr(0x4000_0083, 0).tell(SLOT);
    code.raw(&[0x31, 0xc0, 0x83, 0x3c, 0x25]).raw(&(TIME as u32).to_le_bytes()).raw(&[0]); // xor eax, eax; cmp dword [TIME], 0
    code.raw(&[0x0f, 0x95, 0xc0, 0xe7, 0x10 + ROOM as u8]).raw(&STAY); // setne al; out ROOM, eax
    let before = |mem: &GuestMemory| mem.write_u32_le(SLOT, 0x99).unwrap();
    let Some(seen) = in_each_way(true, &code, 6, before) else { return };
    let wanted = [
        (MESSAGE, 4, 0x7788),
        (MESSAGE, 4, 0x1122_3344),
        (MESSAGE, 4, 0x5566),
        (RESULT, 4, ANSWER),
        (MESSAGE, 4, 0x99),
        (ROOM, 4, 1),
    ];
    assert_eq!(seen, [wanted; 3]);
}

/// The guest leaves at such an instruction before it gets to the memory, or to the page tables for that.
#[test]
fn a_string_goes_to_a_port_from_where_the_guest_has_not_been() {
    let mut code = Code::default();
    code.raw(&[0x48, 0xc7, 0xc6]).raw(&(FAR as u32).to_le_bytes()); // mov rsi, FAR
    code.raw(&[0xba, 0x10, 0, 0, 0, 0xb9, 3, 0, 0, 0, 0xfc, 0xf3, 0x6e]).raw(&STAY); // mov edx, 0x10; mov ecx, 3; cld; rep outsb
    let Some(seen) = in_each_way(true, &code, 3, |mem| put_far_away(mem, b"abc")) else { return };
    let wanted = [(0, 1, 0x61), (0, 1, 0x62), (0, 1, 0x63)];
    assert_eq!(seen, [wanted; 3]);
}

#[test]
fn a_string_comes_from_a_port_to_where_the_guest_has_not_been() {
    let mut code = Code::default();
    code.raw(&[0x48, 0xc7, 0xc7]).raw(&(FAR as u32).to_le_bytes()); // mov rdi, FAR
    code.raw(&[0xba, 0x10, 0, 0, 0, 0xb9, 3, 0, 0, 0, 0xfc, 0xf3, 0x6c]); // mov edx, 0x10; mov ecx, 3; cld; rep insb
    code.tell(FAR).raw(&STAY);
    let Some(seen) = in_each_way(true, &code, 1, |mem| put_far_away(mem, b"abcd")) else { return };
    assert_eq!(seen, [[(MESSAGE, 4, 0x6450_5050)]; 3]);
}
