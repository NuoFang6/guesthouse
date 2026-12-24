// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What becomes of an inner guest that the outer system lets at a port, a register or a device itself. The outer system
//! is a few instructions for AMD's virtualization, with tables that say exactly what it lets through.

use super::*;

// The outer guest's memory.
const VMCB: u64 = 0x1_0000;
const HOST_SAVE: u64 = 0x1_1000;
/// Which ports and which MSRs of the inner guest the outer system wants to hear of. It's all zeros, so none.
const PORT_MAP: u64 = 0x1_2000;
const MSR_MAP: u64 = 0x1_5000;
const TABLES: u64 = 0x1_8000;
const INNER_TABLES: u64 = 0x1_c000;

/// Where each page of the inner guest is in the outer one. The last may only be read.
const PAGES: [(u64, u64); 5] = [
    (0, 0x2_3000),
    (CODE, 0x2_0000),
    (RAM_PAGE, 0x2_1000),
    (DEVICE_PAGE, DEVICE),
    (READ_ONLY_PAGE, 0x2_2000),
];
const RAM_PAGE: u64 = 0x2000;
const DEVICE_PAGE: u64 = 0x3000;
const READ_ONLY_PAGE: u64 = 0x4000;
const NO_PAGE: u64 = 0x5000;
const MORE_PAGE: u64 = 0x6000;
/// RAM of the outer guest's after the piece that it starts in.
const MORE: u64 = 0x20_0000;
/// In all pages of the outer guest that have the number of one of the inner guest's.
const OUTERS: u32 = 0x6f75_7465;
/// In the inner guest's own.
const INNERS: u32 = 0x696e_6e65;

const VMMCALL: [u8; 3] = [0x0f, 0x01, 0xd9];
/// Why the inner guest was left, as the processor numbers it.
const VMMCALL_EXIT: u64 = 0x81;
const INTERRUPT_EXIT: u64 = 0x60;

fn place_of(page: u64) -> u64 {
    PAGES.into_iter().find(|&(inner, _)| inner == page).unwrap().1
}

struct Inner {
    guest: Asked,
}

#[derive(Debug, PartialEq)]
enum End {
    /// The outer system has it back, for this reason.
    Left(u64),
    Exit(WhpExit),
}

/// A guest with `code` in its inner guest, which runs in real mode. A timer of the outer system's interrupts it if it
/// lets that. `None` where it can't be tried.
fn inner(code: &[u8]) -> Option<Inner> {
    if !host_is_amd() {
        not_for_this_pc("it's made for AMD's virtualization");
        return None;
    }
    if let Err(err) = WhpPartition::can_nest() {
        skipped(&err.to_string());
        return None;
    }
    let guest = asked(true)?;
    let mem = &guest.vm.mem;
    #[rustfmt::skip]
    let outer = [
        0xb9, 0x80, 0x00, 0x00, 0xc0, // mov ecx, 0xc0000080   EFER
        0x0f, 0x32,                   // rdmsr
        0x0d, 0x00, 0x10, 0x00, 0x00, // or eax, 0x1000        SVME
        0x0f, 0x30,                   // wrmsr
        0xb9, 0x17, 0x01, 0x01, 0xc0, // mov ecx, 0xc0010117   VM_HSAVE_PA
        0xb8, 0x00, 0x10, 0x01, 0x00, // mov eax, 0x11000, HOST_SAVE
        0x31, 0xd2,                   // xor edx, edx
        0x0f, 0x30,                   // wrmsr
        0xb9, 0x1b, 0x00, 0x00, 0x00, // mov ecx, 0x1b         APIC_BASE
        0x0f, 0x32,                   // rdmsr
        0x0d, 0x00, 0x0c, 0x00, 0x00, // or eax, 0xc00         on, as an x2APIC
        0x0f, 0x30,                   // wrmsr
        0x31, 0xd2,                   // xor edx, edx
        0xb9, 0x0f, 0x08, 0x00, 0x00, // mov ecx, 0x80f        spurious vector, on
        0xb8, 0xff, 0x01, 0x00, 0x00, // mov eax, 0x1ff
        0x0f, 0x30,                   // wrmsr
        0xb9, 0x32, 0x08, 0x00, 0x00, // mov ecx, 0x832        the timer, once
        0xb8, 0x40, 0x00, 0x00, 0x00, // mov eax, 0x40
        0x0f, 0x30,                   // wrmsr
        0xb9, 0x38, 0x08, 0x00, 0x00, // mov ecx, 0x838        in about 10 ms
        0xb8, 0x40, 0x42, 0x0f, 0x00, // mov eax, 1000000
        0x0f, 0x30,                   // wrmsr
        0xb8, 0x00, 0x00, 0x01, 0x00, // mov eax, VMCB
        0x0f, 0x01, 0xd8,             // vmrun rax
        0xe6, 0x13,                   // out 0x13, al
        0xf4,                         // hlt
    ];
    mem.write_bytes(CODE, &outer).unwrap();
    let word = |at, value| mem.write_u64_le(at, value).unwrap();
    // The outer system's addresses are the guest's own, in one large page.
    word(TABLES, (TABLES + 0x1000) | 3);
    word(TABLES + 0x1000, (TABLES + 0x2000) | 3);
    word(TABLES + 0x2000, 0x83);
    // The inner guest's are looked up as a user's.
    for level in 0..3 {
        word(INNER_TABLES + level * 0x1000, (INNER_TABLES + (level + 1) * 0x1000) | 7);
    }
    for (inner, outer) in PAGES {
        word(INNER_TABLES + 0x3000 + inner / 4096 * 8, outer | if inner == READ_ONLY_PAGE { 5 } else { 7 });
    }
    for page in [RAM_PAGE, DEVICE_PAGE, READ_ONLY_PAGE] {
        mem.write_bytes(page, &OUTERS.to_le_bytes().repeat(16)).unwrap();
    }
    for page in [RAM_PAGE, READ_ONLY_PAGE] {
        mem.write_bytes(place_of(page), &INNERS.to_le_bytes().repeat(16)).unwrap();
    }
    mem.write_bytes(0x2_0000, code).unwrap();
    // A fault of the inner guest's: out 0x12, al; vmmcall.
    mem.write_u32_le(0x2_3000 + 13 * 4, 0x1100).unwrap();
    mem.write_bytes(0x2_0100, &[&[0xe6, 0x12], &VMMCALL[..]].concat()).unwrap();

    // What it wants to hear of: interrupts, ports and MSRs by the maps, VMRUN, which it has to, and VMMCALL.
    word(VMCB + 0x08, (3 << 27 | 1) << 32);
    word(VMCB + 0x10, 3);
    word(VMCB + 0x40, PORT_MAP);
    word(VMCB + 0x48, MSR_MAP);
    word(VMCB + 0x58, 1);
    word(VMCB + 0x90, 1);
    word(VMCB + 0xb0, INNER_TABLES);
    let segment = |at, attributes: u64| {
        word(VMCB + 0x400 + at, 0xffff << 32 | attributes << 16);
        word(VMCB + 0x400 + at + 8, 0);
    };
    segment(0x10, 0x9b);
    for data in [0x00, 0x20, 0x30, 0x40, 0x50] {
        segment(data, 0x93);
    }
    segment(0x80, 0); // The IDT, at 0.
    segment(0x90, 0x8b);
    for (at, value) in [
        (0xd0, 1 << 12), // EFER, with SVME, which it has to have
        (0x158, 0x10),   // CR0
        (0x160, 0x400),  // DR7
        (0x168, 0xffff_0ff0),
        (0x170, 2), // RFLAGS
        (0x178, CODE),
        (0x1d8, 0x1800),
        (0x268, 0x0007_0406_0007_0406),
    ] {
        word(VMCB + 0x400 + at, value);
    }

    let number = |value| WHV_REGISTER_VALUE { Reg64: value };
    let flat = |selector, attributes| {
        let mut value = super::segment(0, u32::MAX, attributes);
        value.Segment.Selector = selector;
        value
    };
    let state = [
        (WHvX64RegisterCr3, number(TABLES)),
        (WHvX64RegisterCr4, number(1 << 5)),
        (WHvX64RegisterEfer, number(1 << 8 | 1 << 10)),
        (WHvX64RegisterCr0, number(1 << 31 | 1 << 4 | 1)),
        (WHvX64RegisterCs, flat(8, 0xa09b)),
        (WHvX64RegisterSs, flat(0x10, 0xc093)),
        (WHvX64RegisterDs, flat(0x10, 0xc093)),
        (WHvX64RegisterEs, flat(0x10, 0xc093)),
        (WHvX64RegisterRip, number(CODE)),
        (WHvX64RegisterRsp, number(0x8000)),
        (WHvX64RegisterRflags, number(2)),
    ];
    let (names, values) = (state.map(|(name, _)| name), state.map(|(_, value)| value));
    guest.vm.partition.set_registers(0, &names, &values).unwrap();
    Some(Inner { guest })
}

impl Inner {
    /// Until the outer system has it back, or it's over in another way. A second is enough for all of it.
    fn run(&mut self) -> End {
        let canceller = self.guest.vcpu.canceller();
        let (done, waiting) = mpsc::channel::<()>();
        let watchdog = std::thread::spawn(move || {
            if waiting.recv_timeout(Duration::from_secs(1)) == Err(mpsc::RecvTimeoutError::Timeout) {
                canceller.cancel().unwrap();
            }
        });
        let end = loop {
            match self.guest.vcpu.run() {
                WhpExit::Handled if self.guest.vm.ports.seen().iter().any(|&(port, ..)| port == 3) => {
                    break End::Left(self.guest.vm.mem.read_u64_le(VMCB + 0x70).unwrap());
                }
                WhpExit::Handled => {}
                other => break End::Exit(other),
            }
        };
        drop(done);
        watchdog.join().unwrap();
        end
    }

    fn words(&self, at: u64) -> [u32; 3] {
        [0, 4, 8].map(|offset| self.guest.vm.mem.read_u32_le(at + offset).unwrap())
    }

    /// That the outer guest's memory is as it was, where it has the number of a page of the inner guest's.
    fn check_outers(&self) {
        for page in [RAM_PAGE, DEVICE_PAGE, READ_ONLY_PAGE] {
            assert_eq!(self.words(page), [OUTERS; 3], "0x{page:x}");
        }
    }
}

fn then_ends(code: &[u8]) -> Vec<u8> {
    [code, &VMMCALL].concat()
}

/// Copies two words from one page to another with one instruction.
fn copies(from: u64, to: u64) -> Vec<u8> {
    let [from, to] = [from, to].map(|at| (at as u16).to_le_bytes());
    #[rustfmt::skip]
    let code = [
        0xbe, from[0], from[1], // mov si, from
        0xbf, to[0], to[1],     // mov di, to
        0xb9, 0x02, 0x00,       // mov cx, 2
        0xfc,                   // cld
        0xf3, 0x66, 0xa5,       // rep movsd
    ];
    then_ends(&code)
}

#[test]
fn an_inner_guest_reaches_the_ports_and_registers_that_it_is_let_at() {
    #[rustfmt::skip]
    let code = then_ends(&[
        0xb0, 0x2a,                         // mov al, 0x2a
        0xe6, 0x10,                         // out 0x10, al
        0xe4, 0x11,                         // in al, 0x11
        0xe6, 0x10,                         // out 0x10, al
        0x66, 0xb9, 0x15, 0x00, 0x01, 0xc0, // mov ecx, 0xc0010015
        0x0f, 0x32,                         // rdmsr
        0x66, 0xe7, 0x10,                   // out 0x10, eax
        0x66, 0xb9, 0x34, 0x12, 0x00, 0x00, // mov ecx, 0x1234
        0x0f, 0x32,                         // rdmsr
    ]);
    let Some(mut inner) = inner(&code) else { return };
    assert_eq!(inner.run(), End::Left(VMMCALL_EXIT));
    // The fault for the register that nobody has is the inner guest's own.
    let ports = inner.guest.vm.ports.seen();
    assert_eq!(
        ports.iter().map(|&(port, size, _)| (port, size)).collect::<Vec<_>>(),
        [(0, 1), (0, 1), (0, 4), (2, 1), (3, 1)]
    );
    assert_eq!(ports[..3].iter().map(|&(.., value)| value).collect::<Vec<_>>(), [0x2a, 0x51, 1 << 24]);
    inner.check_outers();
}

#[test]
fn an_inner_guest_reaches_a_device_and_its_own_memory_by_both_tables() {
    #[rustfmt::skip]
    let code = then_ends(&[
        0x66, 0xa1, 0x08, 0x30, // mov eax, [0x3008]
        0x66, 0xe7, 0x10,       // out 0x10, eax
        0x66, 0xa3, 0x20, 0x30, // mov [0x3020], eax
    ]);
    let Some(mut one) = inner(&code) else { return };
    assert_eq!(one.run(), End::Left(VMMCALL_EXIT));
    assert_eq!(one.guest.vm.ports.seen()[0], (0, 4, 0x1122_334c));
    assert_eq!(one.guest.vm.device.seen(), [(0x20, 4, 0x1122_334c)]);
    one.check_outers();
    drop(one);

    let mut one = inner(&copies(DEVICE_PAGE, RAM_PAGE)).unwrap();
    assert_eq!(one.run(), End::Left(VMMCALL_EXIT));
    assert_eq!(one.words(place_of(RAM_PAGE)), [0x1122_3344, 0x1122_3348, INNERS]);
    one.check_outers();
    drop(one);

    let mut one = inner(&copies(RAM_PAGE, DEVICE_PAGE)).unwrap();
    assert_eq!(one.run(), End::Left(VMMCALL_EXIT));
    let written = u64::from(INNERS);
    assert_eq!(one.guest.vm.device.seen(), [(0, 4, written), (4, 4, written)]);
    one.check_outers();
}

#[test]
fn an_inner_guest_copies_between_a_port_and_its_own_memory() {
    #[rustfmt::skip]
    let code = then_ends(&[
        0xfc,             // cld
        0xbe, 0x00, 0x20, // mov si, 0x2000
        0xba, 0x10, 0x00, // mov dx, 0x10
        0xb9, 0x02, 0x00, // mov cx, 2
        0xf3, 0x6e,       // rep outsb
        0xbf, 0x08, 0x20, // mov di, 0x2008
        0xb9, 0x04, 0x00, // mov cx, 4
        0xf3, 0x6c,       // rep insb
    ]);
    let Some(mut one) = inner(&code) else { return };
    assert_eq!(one.run(), End::Left(VMMCALL_EXIT));
    let [first, second, ..] = INNERS.to_le_bytes().map(u64::from);
    assert_eq!(one.guest.vm.ports.seen()[..2], [(0, 1, first), (0, 1, second)]);
    assert_eq!(one.words(place_of(RAM_PAGE)), [INNERS, INNERS, 0x5050_5050]);
    one.check_outers();
    drop(one);

    let mut one = inner(&code).unwrap();
    one.guest.vcpu.serves_inner_guests = false;
    let end = one.run();
    assert!(matches!(end, End::Exit(WhpExit::Fatal(_))), "{end:?}");
    assert!(one.guest.vm.ports.seen().is_empty());
}

/// The instruction doesn't come to its end, so the test cancels it.
#[test]
fn an_inner_guest_copies_nothing_from_a_device_to_where_it_may_not_write() {
    for to in [READ_ONLY_PAGE, NO_PAGE] {
        let Some(mut inner) = inner(&copies(DEVICE_PAGE, to)) else { return };
        assert_eq!(inner.run(), End::Exit(WhpExit::Cancelled));
        assert_eq!(inner.words(place_of(READ_ONLY_PAGE)), [INNERS; 3]);
        assert_eq!(inner.guest.vm.mem.read_u32_le(NO_PAGE), Some(0));
        inner.check_outers();
    }
}

#[test]
fn a_device_in_an_inner_guest_is_an_error_where_that_was_not_tried() {
    let Some(mut inner) = inner(&copies(DEVICE_PAGE, RAM_PAGE)) else { return };
    inner.guest.vcpu.serves_inner_guests = false;
    let end = inner.run();
    assert!(
        matches!(&end, End::Exit(WhpExit::Fatal(why)) if why.contains("a virtual machine in the guest")),
        "{end:?}"
    );
    assert_eq!(inner.words(place_of(RAM_PAGE)), [INNERS; 3]);
    inner.check_outers();
}

/// As [`inner`], with more RAM where the outer guest hasn't been. The inner guest has it at `page`.
fn inner_with_more(code: &[u8], page: u64) -> Option<(Inner, Arc<GuestMemory>)> {
    let inner = inner(code)?;
    let vm = &inner.guest.vm;
    let more = Arc::new(GuestMemory::new_shm(MORE, 0x20_0000).unwrap());
    vm.mapper.map_guest_memory(&more).unwrap();
    vm.mem.write_u64_le(INNER_TABLES + 0x3000 + page / 4096 * 8, MORE | 7).unwrap();
    Some((inner, more))
}

fn check_it_got_more(mut inner: Inner) {
    assert_eq!(inner.run(), End::Left(VMMCALL_EXIT));
    // The outer system's own piece, and this one. By the inner guest's address it would have been the first again.
    assert_eq!(inner.guest.vm.partition.mappings.given(), 2);
    assert_eq!(inner.words(MORE_PAGE), [0; 3]);
    inner.check_outers();
}

/// Also where an inner guest may use no device: the missing RAM must not be taken for one.
#[test]
fn an_inner_guest_gets_ram_where_the_outer_one_has_not_been() {
    const THERE: u32 = 0x6d6f_7265;
    for serves_inner_guests in [true, false] {
        let words = |more: &GuestMemory| [0, 4, 8].map(|offset| more.read_u32_le(MORE + offset).unwrap());
        let Some((mut inner, more)) = inner_with_more(&copies(RAM_PAGE, MORE_PAGE), MORE_PAGE) else {
            return;
        };
        inner.guest.vcpu.serves_inner_guests = serves_inner_guests;
        check_it_got_more(inner);
        assert_eq!(words(&more), [INNERS, INNERS, 0]);

        let (mut inner, more) = inner_with_more(&copies(MORE_PAGE, RAM_PAGE), MORE_PAGE).unwrap();
        inner.guest.vcpu.serves_inner_guests = serves_inner_guests;
        more.write_bytes(MORE, &THERE.to_le_bytes().repeat(2)).unwrap();
        let mem = Arc::clone(&inner.guest.vm.mem);
        check_it_got_more(inner);
        assert_eq!(mem.read_u64_le(place_of(RAM_PAGE)), Some(u64::from(THERE) << 32 | u64::from(THERE)));
    }
}

#[test]
fn an_inner_guest_finds_its_code_and_its_tables_where_the_outer_one_has_not_been() {
    let code = then_ends(&[]);
    let Some((inner, more)) = inner_with_more(&code, CODE) else { return };
    more.write_bytes(MORE, &code).unwrap();
    check_it_got_more(inner);

    let (inner, more) = inner_with_more(&code, MORE_PAGE).unwrap();
    let mem = &inner.guest.vm.mem;
    more.write_u64_le(MORE, mem.read_u64_le(INNER_TABLES).unwrap()).unwrap();
    mem.write_u64_le(VMCB + 0xb0, MORE).unwrap();
    check_it_got_more(inner);
}

/// The emulator looks for the place itself then, before the inner guest has been there. That one finds the same after it.
#[test]
fn an_inner_guest_copies_from_a_port_to_where_the_outer_one_has_not_been() {
    #[rustfmt::skip]
    let code = then_ends(&[
        0xfc,             // cld
        0xbf, 0x00, 0x60, // mov di, MORE_PAGE
        0xba, 0x10, 0x00, // mov dx, 0x10
        0xb9, 0x04, 0x00, // mov cx, 4
        0xf3, 0x6c,       // rep insb
        0x66, 0xa1, 0x00, 0x60, // mov eax, [MORE_PAGE]
        0x66, 0xe7, 0x10,       // out 0x10, eax
    ]);
    let Some((inner, more)) = inner_with_more(&code, MORE_PAGE) else { return };
    let ports = Arc::clone(&inner.guest.vm.ports);
    check_it_got_more(inner);
    assert_eq!(ports.seen()[0], (0, 4, 0x5050_5050));
    assert_eq!(more.read_u64_le(MORE), Some(0x5050_5050));
}

/// The outer guest's own devices aren't in question then.
#[test]
fn a_guest_that_may_have_inner_ones_reaches_its_devices_itself() {
    if let Err(err) = WhpPartition::can_nest() {
        return skipped(&err.to_string());
    }
    let Some(mut guest) = asked(true) else { return };
    guest.vcpu.serves_inner_guests = false;
    let segment = segment(DEVICE, 0xffff, 0x93);
    start_in_real_mode(&guest.vm.partition, 0, DEVICE).unwrap();
    guest.vm.partition.set_registers(0, &[WHvX64RegisterDs], &[segment]).unwrap();
    // mov eax, [8]; out 0x10, eax
    guest.vm.mem.write_bytes(CODE, &[0x66, 0xa1, 0x08, 0x00, 0x66, 0xe7, 0x10]).unwrap();
    while guest.vm.ports.seen().is_empty() {
        assert_eq!(guest.vcpu.run(), WhpExit::Handled);
    }
    assert_eq!(guest.vm.ports.seen(), [(0, 4, 0x1122_334c)]);
}

/// The outer system doesn't ask to hear of the halt itself, only of its timer's interrupt.
#[test]
fn an_inner_guest_that_halts_is_woken_by_a_timer() {
    let Some(mut one) = inner(&then_ends(&[0xfb, 0xf4])) else { return }; // sti; hlt
    assert_eq!(one.run(), End::Left(INTERRUPT_EXIT));
    drop(one);

    // Without interrupts it halts for ever, which ends nothing.
    let mut one = inner(&then_ends(&[0xf4])).unwrap();
    assert_eq!(one.run(), End::Exit(WhpExit::Cancelled));
}
