// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A small 64-bit guest that sets its SynIC up as the TLFS describes, and talks to a bus that only takes notes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::super::cpuid::host_is_amd;
use super::super::tests::{CODE, Vm, vm};
use super::super::{WhpResetCause, WhpVcpuManager};
use super::*;
use crate::devices::vmbus::{
    HV_MESSAGE_TYPE_VMBUS, HV_STATUS_INVALID_CONNECTION_ID, HVCALL_POST_MESSAGE, HVCALL_SIGNAL_EVENT,
    VMBUS_MESSAGE_SINT,
};
use crate::mem::GuestMemory;
use crate::os::{AsRawObject, new_notify_event, take_event};
use crate::pio::{PioDevice, PioRouterBuilder};

// The guest's memory, a page for each.
const HANDLER: u64 = 0x2000;
const PROGRAM: u64 = 0x3000;
const MESSAGES: u64 = 0x4000;
const EVENTS: u64 = 0x5000;
const HYPERCALLS: u64 = 0x6000;
const INPUT: u64 = 0x7000;
const STACK_END: u64 = 0x8ff0;
const PAGE_TABLES: u64 = 0x9000; // Three of them.
const GDT: u64 = 0xc000;
const IDT: u64 = 0xd000;
const TASK: u64 = 0xe000;
const IDLE: u64 = 0xf000;

const CONNECTION: u32 = 7;
const VECTOR: u64 = 0x41;
/// What the guest writes to its ports, four bytes wide: the first number of a message, that it made room for
/// another, the flags of its events, and the result of a hypercall.
const MESSAGE: u64 = 0;
const ROOM: u64 = 4;
const FLAGS: u64 = 8;
const RESULT: u64 = 12;

#[derive(Default)]
struct Code(Vec<u8>);

impl Code {
    fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.0.extend_from_slice(bytes);
        self
    }

    fn write_msr(&mut self, msr: u32, value: u64) -> &mut Self {
        self.raw(&[0xb9]).raw(&msr.to_le_bytes()); // mov ecx
        self.raw(&[0xb8]).raw(&(value as u32).to_le_bytes()); // mov eax
        self.raw(&[0xba]).raw(&((value >> 32) as u32).to_le_bytes()); // mov edx
        self.raw(&[0x0f, 0x30]) // wrmsr
    }

    fn load(&mut self, input: u64, parameter: u64) -> &mut Self {
        self.raw(&[0x48, 0xb9]).raw(&input.to_le_bytes()); // mov rcx
        self.raw(&[0x48, 0xba]).raw(&parameter.to_le_bytes()) // mov rdx
    }

    /// Call the page for it, and write the result to its port.
    fn hypercall(&mut self, input: u64, parameter: u64) -> &mut Self {
        self.load(input, parameter).raw(&[0x48, 0xb8]).raw(&HYPERCALLS.to_le_bytes()); // mov rax
        self.raw(&[0xff, 0xd0]).raw(&[0xe7, 0x10 + RESULT as u8]) // call rax; out RESULT, eax
    }

    fn point_rsi_at(&mut self, address: u64) -> &mut Self {
        self.raw(&[0x48, 0xc7, 0xc6]).raw(&(address as u32).to_le_bytes())
    }

    /// The registers for hypercalls.
    fn set_hypercalls_up(&mut self) -> &mut Self {
        self.write_msr(0x4000_0000, 0x8100 << 48 | 1 << 16).write_msr(0x4000_0001, HYPERCALLS | 1)
    }
}

/// Sets everything up on processor `vp`, and then posts a message and signals an event each time it wakes.
fn both_ways(vp: u32) -> Vec<u8> {
    let mut code = Code::default();
    code.write_msr(0x1b, 0xfee0_0000 | 1 << 11 | 1 << 10 | u64::from(vp == 0) << 8); // x2APIC
    code.write_msr(0x80f, 0x1ff); // The local APIC is on.
    code.set_hypercalls_up();
    code.write_msr(0x4000_0083, MESSAGES | 1).write_msr(0x4000_0082, EVENTS | 1);
    code.write_msr(0x4000_0090 + u32::from(VMBUS_MESSAGE_SINT), VECTOR).write_msr(0x4000_0080, 1);
    let again = code.0.len();
    code.hypercall(u64::from(HVCALL_POST_MESSAGE), INPUT);
    code.hypercall(1 << 16 | u64::from(HVCALL_SIGNAL_EVENT), CONNECTION.into());
    code.raw(&[0xfb, 0xf4, 0xfa]); // sti; hlt; cli
    let back = again as i32 - (code.0.len() as i32 + 5);
    code.raw(&[0xe9]).raw(&back.to_le_bytes());
    code.0
}

/// Takes one message and all events, and says so on the ports.
fn handler() -> Vec<u8> {
    let sint = u64::from(VMBUS_MESSAGE_SINT) * 256;
    let mut room = Code::default();
    room.write_msr(HV_X64_MSR_EOM, 0).raw(&[0xb0, 1, 0xe6, 0x10 + ROOM as u8]); // mov al, 1; out ROOM, al
    let mut take = Code::default();
    take.raw(&[0x8b, 0x46, 0x10, 0xe7, 0x10 + MESSAGE as u8]); // mov eax, [rsi + 16]; out MESSAGE, eax
    take.raw(&[0xc7, 0x06, 0, 0, 0, 0, 0x0f, 0xae, 0xf0]); // mov dword [rsi], 0; mfence
    take.raw(&[0xf6, 0x46, 0x05, 0x01]); // test byte [rsi + 5], 1: does another one wait?
    take.raw(&[0x74, room.0.len() as u8]).raw(&room.0); // jz past it
    let mut code = Code::default();
    code.raw(&[0x50, 0x51, 0x52, 0x56]); // push rax, rcx, rdx, rsi
    code.point_rsi_at(MESSAGES + sint).raw(&[0x83, 0x3e, 0x00]); // cmp dword [rsi], 0
    code.raw(&[0x74, take.0.len() as u8]).raw(&take.0); // jz past it
    code.point_rsi_at(EVENTS + sint).raw(&[0x31, 0xc0, 0x87, 0x06, 0x85, 0xc0]); // xor eax, eax; xchg [rsi], eax
    code.raw(&[0x74, 0x02, 0xe7, 0x10 + FLAGS as u8]); // test eax, eax; jz past; out FLAGS, eax
    code.write_msr(0x80b, 0); // The local APIC's end of interrupt.
    code.raw(&[0x5e, 0x5a, 0x59, 0x58, 0x48, 0xcf]); // pop them; iretq
    code.0
}

/// Page tables for the first 2 MiB, segments for the system and for programs, and a stack for faults in those.
fn write_tables(mem: &GuestMemory) {
    let write = |address: u64, value: u64| mem.write_bytes(address, &value.to_le_bytes()).unwrap();
    write(PAGE_TABLES, PAGE_TABLES + 0x1007);
    write(PAGE_TABLES + 0x1000, PAGE_TABLES + 0x2007);
    write(PAGE_TABLES + 0x2000, 0x87);
    write(GDT + 0x10, 0x00af_9b00_0000_ffff);
    write(GDT + 0x18, 0x00cf_9300_0000_ffff);
    write(GDT + 0x20, 0x00af_fb00_0000_ffff);
    write(GDT + 0x28, 0x00cf_f300_0000_ffff);
    mem.write_bytes(TASK + 4, &STACK_END.to_le_bytes()).unwrap();
}

fn set_gate(mem: &GuestMemory, vector: u64, handler: u64) {
    let gate = handler & 0xffff | 0x10 << 16 | 0x8e00 << 32 | (handler >> 16) << 48;
    mem.write_bytes(IDT + vector * 16, &gate.to_le_bytes()).unwrap();
}

/// Has the guest write to [`ROOM`] at such a fault, and do nothing more.
fn catch_invalid_opcodes(mem: &GuestMemory) {
    const INVALID_OPCODE: u64 = 6;
    mem.write_bytes(HANDLER, &[0xe6, 0x10 + ROOM as u8, 0xeb, 0xfe]).unwrap(); // out ROOM, al; jmp to itself
    set_gate(mem, INVALID_OPCODE, HANDLER);
}

/// In 32-bit mode without pages, or in long mode with those of [`write_tables`].
fn start_in(long: bool, partition: &WhpPartition, vp: u32, at: u64) -> Result<(), VmmError> {
    let number = |value| WHV_REGISTER_VALUE { Reg64: value };
    let segment = |base, limit, selector, attributes| WHV_REGISTER_VALUE {
        Segment: WHV_X64_SEGMENT_REGISTER {
            Base: base,
            Limit: limit,
            Selector: selector,
            Anonymous: WHV_X64_SEGMENT_REGISTER_0 { Attributes: attributes },
        },
    };
    let table = |base, limit| WHV_REGISTER_VALUE {
        Table: WHV_X64_TABLE_REGISTER { Limit: limit, Base: base, ..Default::default() },
    };
    let data = segment(0, u32::MAX, 0x18, 0xc093);
    partition.set_registers(
        vp,
        &[
            // All but the first processor would wait for another to start them.
            WHvRegisterInternalActivityState,
            WHvX64RegisterCr3,
            WHvX64RegisterCr4,
            WHvX64RegisterEfer,
            WHvX64RegisterCr0,
            WHvX64RegisterGdtr,
            WHvX64RegisterIdtr,
            WHvX64RegisterTr,
            WHvX64RegisterCs,
            WHvX64RegisterDs,
            WHvX64RegisterEs,
            WHvX64RegisterSs,
            WHvX64RegisterRip,
            WHvX64RegisterRsp,
            WHvX64RegisterRflags,
        ],
        &[
            number(0),
            number(PAGE_TABLES),
            number(1 << 5),                                  // PAE
            number(if long { 1 << 8 | 1 << 10 } else { 0 }), // LME, LMA
            number(u64::from(long) << 31 | 1 << 4 | 1),      // PG, ET, PE
            table(GDT, 0x2f),
            table(IDT, 0xfff),
            segment(TASK, 0x67, 0x30, 0x8b),
            segment(0, u32::MAX, 0x10, if long { 0xa09b } else { 0xc09b }),
            data,
            data,
            data,
            number(at),
            number(STACK_END),
            number(2),
        ],
    )
}

/// Takes note of the guest's calls, and sends it what is in the queue as fast as it takes it.
struct Bus {
    synic: Arc<WhpSynic>,
    /// The only processor that has anything to do with it.
    vp: u32,
    calls: Mutex<Vec<HypercallInfo>>,
    queue: Mutex<VecDeque<u32>>,
    /// How often there was no room.
    full: AtomicU64,
}

const ANSWER: u64 = 0x55;

impl Bus {
    fn send(&self, messages: impl IntoIterator<Item = u32>) {
        let mut queue = lock(&self.queue);
        queue.extend(messages);
        while let Some(message) = queue.front() {
            let payload = message.to_le_bytes();
            match self.synic.post_message(self.vp, VMBUS_MESSAGE_SINT, HV_MESSAGE_TYPE_VMBUS, &payload) {
                Ok(()) => drop(queue.pop_front()),
                Err(VmmError::Busy) => {
                    self.full.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                Err(err) => panic!("{err}"),
            }
        }
    }
}

impl VmbusExitHandler for Bus {
    fn on_synic_msr(&self, update: SynicMsrUpdate) {
        assert_eq!((update.vcpu_idx, update.msr), (self.vp, HV_X64_MSR_EOM));
        self.synic.on_synic_msr(update);
        self.send([]);
    }

    fn on_hypercall(&self, call: HypercallInfo) -> u64 {
        lock(&self.calls).push(call);
        ANSWER
    }
}

struct Guest {
    // Before the partition they run in.
    cpus: WhpVcpuManager,
    bus: Arc<Bus>,
    vm: Vm,
}

/// A guest with one processor that will run `code` in long mode.
fn guest(code: &[u8]) -> Option<Guest> {
    guest_in(true, 0, code)
}

/// A guest that runs `code` on processor `vp`. Those before it do nothing.
fn guest_in(long: bool, vp: u32, code: &[u8]) -> Option<Guest> {
    let vm = vm(vp + 1, code)?;
    write_tables(&vm.mem);
    vm.mem.write_bytes(IDLE, &[0xf4, 0xeb, 0xfd]).unwrap(); // hlt; jmp back to it
    let synic = Arc::new(WhpSynic::new(Arc::clone(&vm.partition)));
    let bus = Bus { synic, vp, calls: Mutex::default(), queue: Mutex::default(), full: AtomicU64::new(0) };
    let bus = Arc::new(bus);
    let mut pio = PioRouterBuilder::new();
    pio.register(0x10, 16, Arc::clone(&vm.ports) as Arc<dyn PioDevice>);
    let cpus = WhpVcpuManager::new(
        Arc::clone(&vm.partition),
        Arc::clone(&vm.irq),
        Arc::clone(&vm.mem),
        Arc::new(pio.build().unwrap()),
        Arc::clone(&vm.mmio),
        Some(Arc::clone(&bus) as Arc<dyn VmbusExitHandler>),
        Box::new(move |index, partition| {
            start_in(long, partition, index, if index == vp { CODE } else { IDLE })
        }),
    );
    Some(Guest { cpus: cpus.unwrap(), bus, vm })
}

impl Guest {
    /// What the guest wrote to one of its ports.
    fn wrote(&self, port: u64) -> Vec<u64> {
        self.vm.ports.seen().iter().filter(|write| write.0 == port).map(|write| write.2).collect()
    }

    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert_eq!(self.cpus.status().exit_reason, None, "{what}");
            assert!(Instant::now() < deadline, "{what}, the guest wrote {:x?}", self.vm.ports.seen());
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn messages_and_events_go_both_ways_also_after_a_pause_and_a_reset() {
    for vp in [0, 1] {
        go_both_ways(vp);
    }
}

fn go_both_ways(vp: u32) {
    let Some(guest) = guest_in(true, vp, &both_ways(vp)) else { return };
    let (bus, cpus) = (&guest.bus, &guest.cpus);
    guest.vm.mem.write_bytes(HANDLER, &handler()).unwrap();
    set_gate(&guest.vm.mem, VECTOR, HANDLER);
    let event = new_notify_event().unwrap();
    bus.synic.register_eventfd(CONNECTION, event.as_raw_object()).unwrap();
    let signal = |flag| bus.synic.signal_event_flag(vp, VMBUS_MESSAGE_SINT, flag);
    let watched = || {
        let names = [WHvX64RegisterDeliverabilityNotifications];
        let register = guest.vm.partition.registers(vp, &names).unwrap()[0];
        // SAFETY: every bit pattern is a valid number.
        (unsafe { register.Reg64 } >> SINTS_SHIFT, *lock(&bus.synic.full[vp as usize]))
    };
    let flags = || guest.wrote(FLAGS).iter().fold(0, |all, flags| all | flags);

    cpus.start();
    let mut sent = 0;
    for start in 1..=2 {
        // The guest's.
        guest.wait_until("the guest posts and signals", || guest.wrote(RESULT).len() >= 2 * start);
        assert_eq!(guest.wrote(RESULT)[..2], [ANSWER, 0]);
        let first = lock(&bus.calls)[0];
        let expected = HypercallInfo {
            vcpu_idx: vp,
            input: HVCALL_POST_MESSAGE.into(),
            params: [INPUT, first.params[1]],
            longmode: true,
            signal_event_inlined: false,
        };
        assert_eq!(first, expected);
        guest.wait_until("its signal sets the event", || take_event(event.as_raw_object()));
        // Ours, more at once than there is room for.
        let calls = lock(&bus.calls).len();
        bus.send(sent..sent + 200);
        sent += 200;
        guest.wait_until("every message arrives", || guest.wrote(MESSAGE).len() == sent as usize);
        signal(5 * start as u16).unwrap();
        signal(31).unwrap();
        guest.wait_until("both events arrive", || {
            flags() & (1 << 31 | 1 << (5 * start)) == 1 << 31 | 1 << (5 * start)
        });
        guest.wait_until("they wake the guest", || lock(&bus.calls).len() > calls);

        cpus.stop().unwrap();
        let before = guest.vm.ports.seen().len();
        bus.send(sent..sent + 3);
        sent += 3;
        signal(17 + start as u16).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(guest.vm.ports.seen().len(), before, "nothing runs in a pause");
        take_event(event.as_raw_object()); // From before. A signal may take a while to get here.
        cpus.cont().unwrap();
        guest.wait_until("they arrive after the pause", || {
            guest.wrote(MESSAGE).len() == sent as usize && flags() & 1 << (17 + start) != 0
        });
        guest.wait_until("and so does the guest's signal", || take_event(event.as_raw_object()));
        if start == 2 {
            break;
        }

        // The guest starts over in a pause, so that nothing is in a hurry.
        cpus.stop().unwrap();
        // One of these has no room, and nobody is to hear of any after the reset.
        while bus.synic.post_message(vp, VMBUS_MESSAGE_SINT, HV_MESSAGE_TYPE_VMBUS, b"late").is_ok() {}
        let sint = 1 << VMBUS_MESSAGE_SINT;
        assert_eq!(watched(), (sint, sint as u16));
        cpus.request_reset(WhpResetCause::Host);
        assert_eq!(cpus.wait_for_reset(), Some(WhpResetCause::Host));
        let devices = || {
            bus.synic.reset();
            Ok(())
        };
        cpus.perform_reset(Duration::from_secs(5), devices).unwrap();
        assert_eq!(watched(), (0, 0));
        assert_eq!(signal(3), Err(VmmError::NoDevice), "the reset turned it off");
        assert_eq!(bus.synic.post_message(vp, VMBUS_MESSAGE_SINT, 1, b"early"), Err(VmmError::NoDevice));
        take_event(event.as_raw_object());
        lock(&bus.calls).clear();
        let results = guest.wrote(RESULT).len();
        cpus.cont().unwrap();
        guest.wait_until("the guest sets it up again", || guest.wrote(RESULT).len() >= results + 2);
    }
    assert_eq!(guest.wrote(MESSAGE), (0..u64::from(sent)).collect::<Vec<_>>(), "each once, and in order");
    assert!(bus.full.load(Ordering::Relaxed) > 0, "there was always room, so nothing had to wait");
    assert!(!guest.wrote(ROOM).is_empty());
    assert_eq!(flags() & 1 << 3, 0);
}

#[test]
fn a_signal_goes_only_to_a_connection_that_is_there() {
    let mut code = Code::default();
    code.set_hypercalls_up();
    // With its number in a register, and the next one's in memory.
    code.hypercall(1 << 16 | u64::from(HVCALL_SIGNAL_EVENT), CONNECTION.into());
    code.hypercall(HVCALL_SIGNAL_EVENT.into(), INPUT).raw(&[0xeb, 0xfe]);
    let Some(guest) = guest(&code.0) else { return };
    let synic = &guest.bus.synic;
    let (event, other) = (new_notify_event().unwrap(), new_notify_event().unwrap());
    synic.register_eventfd(CONNECTION, event.as_raw_object()).unwrap();
    assert_eq!(synic.register_eventfd(CONNECTION, other.as_raw_object()), Err(VmmError::Exists));
    assert!(matches!(
        synic.unregister_eventfd(CONNECTION, other.as_raw_object()),
        Err(VmmError::BadArgument(_))
    ));
    synic.unregister_eventfd(CONNECTION, event.as_raw_object()).unwrap();
    synic.register_eventfd(CONNECTION + 1, event.as_raw_object()).unwrap();
    for (vp, sint) in [(1, VMBUS_MESSAGE_SINT), (0, 16)] {
        assert!(matches!(synic.signal_event_flag(vp, sint, 0), Err(VmmError::BadArgument(_))));
        assert!(matches!(synic.post_message(vp, sint, 1, &[]), Err(VmmError::BadArgument(_))));
    }
    assert!(matches!(synic.signal_event_flag(0, 2, 2048), Err(VmmError::BadArgument(_))));
    assert!(matches!(synic.post_message(0, 2, 1, &[0; 241]), Err(VmmError::BadArgument(_))));
    assert_eq!(synic.signal_event_flag(0, 2, 2047), Err(VmmError::NoDevice), "the guest has set nothing up");
    guest.vm.mem.write_u32_le(INPUT, CONNECTION + 1).unwrap();
    synic.register_eventfd(CONNECTION + 2, other.as_raw_object()).unwrap();
    guest.cpus.start();
    guest.wait_until("the guest has its answers", || guest.wrote(RESULT).len() == 2);
    assert_eq!(guest.wrote(RESULT), [u64::from(HV_STATUS_INVALID_CONNECTION_ID), 0]);
    guest.wait_until("its signal sets the event", || take_event(event.as_raw_object()));
    assert!(!take_event(other.as_raw_object()));
    assert!(lock(&guest.bus.calls).is_empty(), "Windows sees to these by itself");
}

/// It has its numbers in halves, and in other registers.
#[test]
fn a_32_bit_guest_posts_as_well() {
    let input = 0x1234_5678 << 32 | u64::from(HVCALL_POST_MESSAGE);
    let params = [0x1111_2222_3333_4444, 0x5555_6666_7777_0000 | INPUT];
    let mut code = Code::default();
    code.set_hypercalls_up();
    // mov into edx, eax, ebx, ecx, edi and esi
    for (into, value) in [0xba, 0xb8, 0xbb, 0xb9, 0xbf, 0xbe].into_iter().zip([
        input >> 32,
        input,
        params[0] >> 32,
        params[0],
        params[1] >> 32,
        params[1],
    ]) {
        code.raw(&[into]).raw(&(value as u32).to_le_bytes());
    }
    let page = HYPERCALLS as i32 - (CODE as i32 + code.0.len() as i32 + 5);
    code.raw(&[0xe8]).raw(&page.to_le_bytes()); // call
    code.raw(&[0xe7, 0x10 + RESULT as u8]); // out RESULT, eax
    code.raw(&[0x89, 0xd0, 0xe7, 0x10 + RESULT as u8, 0xeb, 0xfe]); // mov eax, edx; out RESULT, eax; jmp to itself
    let Some(guest) = guest_in(false, 0, &code.0) else { return };
    guest.cpus.start();
    guest.wait_until("the guest has its answer", || guest.wrote(RESULT).len() == 2);
    assert_eq!(guest.wrote(RESULT), [ANSWER, 0]);
    let expected = HypercallInfo { vcpu_idx: 0, input, params, longmode: false, signal_event_inlined: false };
    assert_eq!(*lock(&guest.bus.calls), [expected]);
}

/// The instruction alone is no call. A guest has to turn them on, as it does to get the page.
#[test]
fn there_are_no_hypercalls_before_the_guest_turns_them_on() {
    // vmmcall or vmcall
    let instruction = [0x0f, 0x01, if host_is_amd() { 0xd9 } else { 0xc1 }];
    for on in [false, true] {
        let mut code = Code::default();
        if on {
            code.set_hypercalls_up();
        }
        code.load(HVCALL_POST_MESSAGE.into(), INPUT).raw(&instruction);
        code.raw(&[0xe7, 0x10 + RESULT as u8, 0xeb, 0xfe]); // out RESULT, eax; jmp to itself
        let Some(guest) = guest(&code.0) else { return };
        catch_invalid_opcodes(&guest.vm.mem);
        guest.cpus.start();
        guest.wait_until("a fault or an answer", || !guest.vm.ports.seen().is_empty());
        assert_eq!((guest.wrote(ROOM).len(), guest.wrote(RESULT).len()), if on { (0, 1) } else { (1, 0) });
        assert_eq!(lock(&guest.bus.calls).len(), usize::from(on));
    }
}

/// Only the system in the guest may speak for it, not every program that runs there.
#[test]
fn a_program_in_the_guest_makes_no_hypercalls() {
    let mut code = Code::default();
    code.set_hypercalls_up();
    // The same call from the system, to see that it is a good one.
    code.hypercall(u64::from(HVCALL_POST_MESSAGE), INPUT);
    code.raw(&[0x6a, 0x2b, 0x68]).raw(&(STACK_END as u32 - 0x400).to_le_bytes()); // push ss; push rsp
    code.raw(&[0x6a, 0x02, 0x6a, 0x23, 0x68]).raw(&(PROGRAM as u32).to_le_bytes()); // push flags, cs and rip
    code.raw(&[0x48, 0xcf]); // iretq
    let mut program = Code::default();
    program.hypercall(u64::from(HVCALL_POST_MESSAGE), INPUT).raw(&[0xeb, 0xfe]);
    let Some(guest) = guest(&code.0) else { return };
    guest.vm.mem.write_bytes(PROGRAM, &program.0).unwrap();
    catch_invalid_opcodes(&guest.vm.mem);
    guest.cpus.start();
    guest.wait_until("the program gets a fault", || !guest.wrote(ROOM).is_empty());
    assert_eq!(guest.wrote(RESULT), [ANSWER]);
    assert_eq!(lock(&guest.bus.calls).len(), 1);
}
