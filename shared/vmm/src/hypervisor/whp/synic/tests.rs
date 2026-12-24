// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A small 64-bit guest that sets its SynIC up as the TLFS describes, and talks to a bus that only takes notes.

use std::collections::VecDeque;
use std::os::windows::io::OwnedHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::super::cpuid::host_is_amd;
use super::super::tests::{CODE, DEVICE, Vm, vm, vm_with};
use super::super::{WhpResetCause, WhpVcpuManager};
use super::*;
use crate::devices::vmbus::{
    HV_MESSAGE_TYPE_VMBUS, HV_STATUS_INVALID_ALIGNMENT, HV_STATUS_INVALID_CONNECTION_ID,
    HV_STATUS_INVALID_HYPERCALL_INPUT, HV_STATUS_INVALID_PARAMETER, HVCALL_POST_MESSAGE, HVCALL_SIGNAL_EVENT,
    VMBUS_MESSAGE_SINT, VmbusBridge,
};
use crate::mem::GuestMemory;
use crate::os::{AsRawObject, new_notify_event, signal_event, take_event};
use crate::pio::{PioDevice, PioRouterBuilder};

mod crowd;
mod first_use;
mod masked;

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

/// In its page tables, but there is no memory.
const NOWHERE: u64 = 0x18_0000;

const CONNECTION: u32 = 7;
const POST: u64 = HVCALL_POST_MESSAGE as u64;
/// With its parameter in a register, and with that in memory.
const FAST_SIGNAL: u64 = 1 << 16 | SLOW_SIGNAL;
const SLOW_SIGNAL: u64 = HVCALL_SIGNAL_EVENT as u64;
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

    /// The same in 32-bit mode, where it has its numbers in halves and in other registers. This has to be code
    /// that starts at [`CODE`].
    fn hypercall_32(&mut self, input: u64, params: [u64; 2]) -> &mut Self {
        // mov into edx, eax, ebx, ecx, edi and esi
        for (into, value) in [0xba, 0xb8, 0xbb, 0xb9, 0xbf, 0xbe].into_iter().zip([
            input >> 32,
            input,
            params[0] >> 32,
            params[0],
            params[1] >> 32,
            params[1],
        ]) {
            self.raw(&[into]).raw(&(value as u32).to_le_bytes());
        }
        let page = HYPERCALLS as i32 - (CODE as i32 + self.0.len() as i32 + 5);
        self.raw(&[0xe8]).raw(&page.to_le_bytes()).raw(&[0xe7, 0x10 + RESULT as u8]) // call; out RESULT, eax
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
    code.hypercall(POST, INPUT).hypercall(FAST_SIGNAL, CONNECTION.into());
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
    /// Set by the guest's signals. Nobody takes it unless a test does.
    event: OwnedHandle,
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
        if call.input as u16 == HVCALL_SIGNAL_EVENT {
            signal_event(self.event.as_raw_object()).unwrap();
        }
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
    guest_on(long, vp, code, |_, bus| Some(bus as Arc<dyn VmbusExitHandler>))
}

/// As [`guest_in`], with another VMBus or none.
fn guest_on(
    long: bool,
    vp: u32,
    code: &[u8],
    vmbus: impl FnOnce(&Vm, Arc<Bus>) -> Option<Arc<dyn VmbusExitHandler>>,
) -> Option<Guest> {
    Some(guest_from(vm(vp + 1, code)?, long, vp, vmbus))
}

/// The same with the code in a VM that is there already.
fn guest_from(
    vm: Vm,
    long: bool,
    vp: u32,
    vmbus: impl FnOnce(&Vm, Arc<Bus>) -> Option<Arc<dyn VmbusExitHandler>>,
) -> Guest {
    write_tables(&vm.mem);
    vm.mem.write_bytes(IDLE, &[0xf4, 0xeb, 0xfd]).unwrap(); // hlt; jmp back to it
    let synic = Arc::new(WhpSynic::new(Arc::clone(&vm.partition)));
    let bus = Arc::new(Bus {
        synic,
        vp,
        event: new_notify_event().unwrap(),
        calls: Mutex::default(),
        queue: Mutex::default(),
        full: AtomicU64::new(0),
    });
    let mut pio = PioRouterBuilder::new();
    pio.register(0x10, 16, Arc::clone(&vm.ports) as Arc<dyn PioDevice>);
    let cpus = WhpVcpuManager::new(
        Arc::clone(&vm.partition),
        Arc::clone(&vm.irq),
        Arc::clone(&vm.mem),
        Arc::new(pio.build().unwrap()),
        Arc::clone(&vm.mmio),
        vmbus(&vm, Arc::clone(&bus)),
        Box::new(move |index, partition| {
            start_in(long, partition, index, if index == vp { CODE } else { IDLE })
        }),
    );
    Guest { cpus: cpus.unwrap(), bus, vm }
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

/// How long `end` takes. It runs on another thread, as a call that Windows never comes back from has to fail the
/// test, and not hold up the whole run without a word.
fn time_the_end(end: impl FnOnce() + Send + 'static) -> Duration {
    const LIMIT: Duration = Duration::from_secs(30);
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        end();
        let _ = tell.send(started.elapsed());
    });
    told.recv_timeout(LIMIT).unwrap_or_else(|err| panic!("the VM didn't end within {LIMIT:?}: {err}"))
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
        assert_eq!(guest.wrote(RESULT)[..2], [ANSWER, ANSWER]);
        let first = lock(&bus.calls)[..2].to_vec();
        for (call, (input, param)) in first.iter().zip([(POST, INPUT), (FAST_SIGNAL, CONNECTION.into())]) {
            let params = [param, call.params[1]];
            let signal_event_inlined = false;
            assert_eq!(
                *call,
                HypercallInfo { vcpu_idx: vp, input, params, longmode: true, signal_event_inlined }
            );
        }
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
        let calls = lock(&bus.calls).len();
        cpus.cont().unwrap();
        guest.wait_until("they arrive after the pause", || {
            guest.wrote(MESSAGE).len() == sent as usize && flags() & 1 << (17 + start) != 0
        });
        guest.wait_until("and so do the guest's", || lock(&bus.calls).len() >= calls + 2);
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
fn we_send_only_to_where_a_guest_can_be() {
    let Some(guest) = guest(&[0xeb, 0xfe]) else { return };
    let synic = &guest.bus.synic;
    for (vp, sint) in [(1, VMBUS_MESSAGE_SINT), (0, 16)] {
        assert!(matches!(synic.signal_event_flag(vp, sint, 0), Err(VmmError::BadArgument(_))));
        assert!(matches!(synic.post_message(vp, sint, 1, &[]), Err(VmmError::BadArgument(_))));
    }
    assert!(matches!(synic.signal_event_flag(0, 2, 2048), Err(VmmError::BadArgument(_))));
    assert!(matches!(synic.post_message(0, 2, 1, &[0; 241]), Err(VmmError::BadArgument(_))));
    assert_eq!(synic.signal_event_flag(0, 2, 2047), Err(VmmError::NoDevice), "the guest has set nothing up");
}

/// In a register and in memory, from a 64-bit guest and from one with its numbers in halves.
#[test]
fn a_guest_calls_in_every_form() {
    // Signals only as Windows lets them through: it looks at their reserved bits and at the address itself.
    let calls = [
        (0x1234_5678 << 32 | POST, 0x1111_2222_3333_4444),
        (FAST_SIGNAL, 17 << 32 | u64::from(CONNECTION)),
        (SLOW_SIGNAL, INPUT),
    ];
    let second = 0x5555_6666_7777_8888;
    for long in [true, false] {
        let mut code = Code::default();
        code.set_hypercalls_up();
        for (input, first) in calls {
            if long {
                code.hypercall(input, first)
            } else {
                code.hypercall_32(input, [first, second])
            };
        }
        // The upper half of the last answer, which a 32-bit guest has in edx.
        code.raw(&[0x89, 0xd0, 0xe7, 0x10 + ROOM as u8, 0xeb, 0xfe]); // mov eax, edx; out ROOM, eax; jmp to itself
        let Some(guest) = guest_in(long, 0, &code.0) else { return };
        guest.cpus.start();
        guest.wait_until("the guest is through", || !guest.wrote(ROOM).is_empty());
        assert_eq!(guest.wrote(RESULT), [ANSWER; 3]);
        assert!(long || guest.wrote(ROOM) == [0]);
        for (call, (input, first)) in lock(&guest.bus.calls).iter().zip(calls) {
            // The 64-bit guest has put nothing into the register for the second.
            let params = [first, if long { call.params[1] } else { second }];
            let signal_event_inlined = false;
            assert_eq!(
                *call,
                HypercallInfo { vcpu_idx: 0, input, params, longmode: long, signal_event_inlined }
            );
        }
        assert_eq!(lock(&guest.bus.calls).len(), calls.len());
    }
}

/// The statuses are those of the TLFS, with a VMBus that has no open channel, and the first two also without one.
#[test]
fn a_signal_to_nobody_or_in_a_wrong_form_is_refused() {
    let no_flag = 2048 << 32 | u64::from(CONNECTION);
    let calls = [
        (FAST_SIGNAL, CONNECTION.into(), HV_STATUS_INVALID_CONNECTION_ID),
        (SLOW_SIGNAL, INPUT, HV_STATUS_INVALID_CONNECTION_ID),
        (FAST_SIGNAL, no_flag, HV_STATUS_INVALID_PARAMETER),
        (SLOW_SIGNAL, INPUT + 8, HV_STATUS_INVALID_PARAMETER),
        (SLOW_SIGNAL, INPUT + 4, HV_STATUS_INVALID_ALIGNMENT),
        (1 << 32 | FAST_SIGNAL, CONNECTION.into(), HV_STATUS_INVALID_HYPERCALL_INPUT),
    ];
    for (long, vmbus) in [(true, true), (false, true), (true, false), (false, false)] {
        let calls = &calls[..if vmbus { calls.len() } else { 2 }];
        let mut code = Code::default();
        code.set_hypercalls_up();
        for &(input, param, _) in calls {
            if long {
                code.hypercall(input, param)
            } else {
                code.hypercall_32(input, [param, 0])
            };
        }
        code.raw(&[0xeb, 0xfe]);
        let bridge = |vm: &Vm, bus: Arc<Bus>| {
            let synic = Arc::clone(&bus.synic) as Arc<dyn SynicBackend>;
            let bridge = VmbusBridge::new(Arc::clone(&vm.mem), synic, 5, 0, 0).unwrap();
            vmbus.then_some(bridge as Arc<dyn VmbusExitHandler>)
        };
        let Some(guest) = guest_on(long, 0, &code.0, bridge) else { return };
        guest.vm.mem.write_bytes(INPUT, &u64::from(CONNECTION).to_le_bytes()).unwrap();
        guest.vm.mem.write_bytes(INPUT + 8, &no_flag.to_le_bytes()).unwrap();
        guest.cpus.start();
        guest.wait_until("the guest has its answers", || guest.wrote(RESULT).len() == calls.len());
        let expected: Vec<_> = calls.iter().map(|call| u64::from(call.2)).collect();
        assert_eq!(guest.wrote(RESULT), expected, "64-bit: {long}, VMBus: {vmbus}");
    }
}

/// The hypervisor doesn't answer these itself, not even for a call of its own, and the guest is to go on. There is
/// a device at the second address, which has no numbers for a call either.
#[test]
fn a_call_with_its_numbers_where_no_memory_is_gets_an_answer() {
    const FLUSH: u64 = 2;
    let calls =
        [(SLOW_SIGNAL, NOWHERE), (SLOW_SIGNAL, DEVICE), (POST, NOWHERE), (POST, DEVICE), (FLUSH, NOWHERE)];
    for long in [true, false] {
        let mut code = Code::default();
        code.set_hypercalls_up();
        for (input, at) in calls {
            if long {
                code.hypercall(input, at)
            } else {
                code.hypercall_32(input, [at, 0])
            };
        }
        code.raw(&[0x89, 0xd0, 0xe7, 0x10 + ROOM as u8, 0xeb, 0xfe]); // mov eax, edx; out ROOM, eax; jmp to itself
        let bridge = |vm: &Vm, bus: Arc<Bus>| {
            let synic = Arc::clone(&bus.synic) as Arc<dyn SynicBackend>;
            Some(VmbusBridge::new(Arc::clone(&vm.mem), synic, 5, 0, 0).unwrap() as Arc<dyn VmbusExitHandler>)
        };
        let Some(guest) = guest_on(long, 0, &code.0, bridge) else { return };
        guest.cpus.start();
        guest.wait_until("the guest is through", || !guest.wrote(ROOM).is_empty());
        assert_eq!(guest.wrote(RESULT), [u64::from(HV_STATUS_INVALID_PARAMETER); 5], "64-bit: {long}");
        assert!(long || guest.wrote(ROOM) == [0]);
        assert!(guest.vm.device.seen().is_empty());
    }
}

/// Of the registers a program has, a call changes only the one for its result, or both of them in 32-bit mode.
#[test]
fn a_call_leaves_all_other_registers_as_they_were() {
    // At the place of their name in `names`.
    let [rax, rcx, rdx, rbx, rsi, rdi, rip, rflags] = [0, 1, 2, 3, 6, 7, 16, 17];
    let names: [_; 34] = std::array::from_fn(|n| match n as WHV_REGISTER_NAME {
        n @ 0..18 => WHvX64RegisterRax + n,
        n => WHvX64RegisterXmm0 + n - 18,
    });
    let wait = [0xe6, 0x10 + ROOM as u8, 0xeb, 0xfe]; // out ROOM, al; jmp to itself
    let mut code = Code::default();
    code.set_hypercalls_up().raw(&wait);
    let call = CODE + code.0.len() as u64;
    code.raw(&[0x0f, 0x01, if host_is_amd() { 0xd9 } else { 0xc1 }]).raw(&wait);
    for (input, param, result) in [
        (POST, INPUT, ANSWER),
        (FAST_SIGNAL, CONNECTION.into(), ANSWER),
        (SLOW_SIGNAL, INPUT, ANSWER),
        (SLOW_SIGNAL, NOWHERE, HV_STATUS_INVALID_PARAMETER.into()),
    ] {
        for long in [true, false] {
            let Some(guest) = guest_in(long, 0, &code.0) else { return };
            let stop_at_wait = |count| {
                guest.wait_until("the guest waits", || guest.wrote(ROOM).len() == count);
                guest.cpus.stop().unwrap();
            };
            guest.cpus.start();
            stop_at_wait(1);
            // Each has something of its own. A 32-bit guest knows only half of the first eight.
            let mut before: [[u64; 2]; 34] = std::array::from_fn(|n| {
                let number = 0x0101_0101_0101_0101 * (n as u64 + 1);
                match n {
                    18.. => [number, !number],
                    _ if long => [number, 0],
                    0..8 => [number & 0xffff_ffff, 0],
                    _ => [0, 0],
                }
            });
            before[rip][0] = call;
            before[rflags][0] = 0x8d7; // Everything that a calculation may leave there.
            if long {
                (before[rcx][0], before[rdx][0]) = (input, param);
            } else {
                (before[rdx][0], before[rax][0]) = (input >> 32, input & 0xffff_ffff);
                (before[rbx][0], before[rcx][0]) = (param >> 32, param & 0xffff_ffff);
                (before[rdi][0], before[rsi][0]) = (0, 0);
            }
            let values = before.map(|[low, high]| WHV_REGISTER_VALUE {
                Reg128: WHV_UINT128 { Anonymous: WHV_UINT128_0 { Low64: low, High64: high } },
            });
            guest.vm.partition.set_registers(0, &names, &values).unwrap();
            guest.cpus.cont().unwrap();
            stop_at_wait(2);
            // SAFETY: every bit pattern is a valid number.
            let number = |value: WHV_REGISTER_VALUE| unsafe { value.Reg128.Anonymous };
            let after = guest.vm.partition.registers(0, &names).unwrap().map(number);
            let mut expected = before;
            expected[rax][0] = result;
            expected[rip][0] = call + 3 + 2;
            if !long {
                expected[rdx][0] = 0;
            }
            assert_eq!(
                after.map(|n| [n.Low64, n.High64]),
                expected,
                "call {input:x} with {param:x}, 64-bit: {long}"
            );
        }
    }
}

/// A guest that signals without end while nobody takes it ends like any other. See the head of [`super`] for what
/// happened with that.
#[test]
fn a_storm_of_signals_that_nobody_takes_ends_like_one() {
    let mut code = Code::default();
    code.set_hypercalls_up();
    let again = code.0.len() as i32;
    code.load(FAST_SIGNAL, CONNECTION.into());
    code.raw(&[0x48, 0xb8]).raw(&HYPERCALLS.to_le_bytes()).raw(&[0xff, 0xd0]); // mov rax; call rax
    let back = again - (code.0.len() as i32 + 5);
    code.raw(&[0xe9]).raw(&back.to_le_bytes()); // jmp
    let Some(guest) = guest(&code.0) else { return };
    guest.cpus.start();
    std::thread::sleep(Duration::from_secs(2));
    let Guest { cpus, bus, vm } = guest;
    assert_eq!(cpus.status().exit_reason, None);
    let count = lock(&bus.calls).len();
    // Tens of thousands on a PC with nothing else to do. How many is not the question here.
    assert!(count >= 100, "only {count} signals");
    assert!(take_event(bus.event.as_raw_object()));
    let (vm, _turn) = vm.without_turn();
    let took = time_the_end(move || drop((cpus, bus, vm)));
    println!("the end after {count} signals took {took:?}");
}

/// The instruction for a hypercall without the page, which is vmmcall or vmcall.
fn instruction() -> [u8; 3] {
    [0x0f, 0x01, if host_is_amd() { 0xd9 } else { 0xc1 }]
}

/// The instruction alone is no call. A guest has to turn them on, as it does to get the page.
#[test]
fn there_are_no_hypercalls_before_the_guest_turns_them_on() {
    for (on, call) in [(false, POST), (false, FAST_SIGNAL), (true, POST), (true, FAST_SIGNAL)] {
        let mut code = Code::default();
        if on {
            code.set_hypercalls_up();
        }
        code.load(call, INPUT).raw(&instruction());
        code.raw(&[0xe7, 0x10 + RESULT as u8, 0xeb, 0xfe]); // out RESULT, eax; jmp to itself
        let Some(guest) = guest(&code.0) else { return };
        catch_invalid_opcodes(&guest.vm.mem);
        guest.cpus.start();
        guest.wait_until("a fault or an answer", || !guest.vm.ports.seen().is_empty());
        assert_eq!((guest.wrote(ROOM).len(), guest.wrote(RESULT).len()), if on { (0, 1) } else { (1, 0) });
        assert_eq!(lock(&guest.bus.calls).len(), usize::from(on));
    }
}

/// That they were on is remembered, but not past a reset.
#[test]
fn a_reset_turns_hypercalls_off_also_for_who_has_made_some() {
    for vp in [0, 1] {
        let call = |on: bool| {
            let mut code = Code::default();
            if on {
                code.set_hypercalls_up();
            }
            code.load(FAST_SIGNAL, INPUT).raw(&instruction());
            code.raw(&[0xe7, 0x10 + RESULT as u8, 0xeb, 0xfe]); // out RESULT, eax; jmp to itself
            code.0
        };
        let Some(guest) = guest_in(true, vp, &call(true)) else { return };
        catch_invalid_opcodes(&guest.vm.mem);
        guest.cpus.start();
        guest.wait_until("an answer", || !guest.wrote(RESULT).is_empty());
        for (on, all) in [(false, (1, 1)), (true, (2, 1))] {
            guest.cpus.stop().unwrap();
            for processor in 0..=vp {
                let register = guest.vm.partition.registers(processor, &[WHvX64RegisterHypercall]);
                // SAFETY: every bit pattern is a valid number.
                let is_on = unsafe { register.unwrap()[0].Reg64 } & 1 != 0;
                assert_eq!(is_on, !on, "all processors share it");
            }
            guest.vm.mem.write_bytes(CODE, &call(on)).unwrap();
            guest.cpus.request_reset(WhpResetCause::Host);
            assert_eq!(guest.cpus.wait_for_reset(), Some(WhpResetCause::Host));
            guest.cpus.perform_reset(Duration::from_secs(5), || Ok(())).unwrap();
            let before = guest.vm.ports.seen().len();
            guest.cpus.cont().unwrap();
            guest.wait_until("a fault or an answer", || guest.vm.ports.seen().len() > before);
            assert_eq!((guest.wrote(RESULT).len(), guest.wrote(ROOM).len()), all);
            assert_eq!(lock(&guest.bus.calls).len(), all.0);
        }
    }
}

/// Windows doesn't say when a guest turns them off, so that only counts as long as it hasn't made a call.
#[test]
fn hypercalls_that_are_turned_off_again_are_gone_unless_there_was_one() {
    for called in [false, true] {
        let mut code = Code::default();
        code.set_hypercalls_up();
        if called {
            code.load(FAST_SIGNAL, INPUT).raw(&instruction());
        }
        code.write_msr(0x4000_0001, 0).load(FAST_SIGNAL, INPUT).raw(&instruction());
        code.raw(&[0xe7, 0x10 + RESULT as u8, 0xeb, 0xfe]); // out RESULT, eax; jmp to itself
        let Some(guest) = guest(&code.0) else { return };
        catch_invalid_opcodes(&guest.vm.mem);
        guest.cpus.start();
        guest.wait_until("a fault or an answer", || !guest.vm.ports.seen().is_empty());
        let register = guest.vm.partition.registers(0, &[WHvX64RegisterHypercall]);
        // SAFETY: every bit pattern is a valid number.
        assert_eq!(unsafe { register.unwrap()[0].Reg64 } & 1, 0, "they are off");
        assert_eq!(
            (guest.wrote(ROOM).len(), guest.wrote(RESULT).len()),
            if called { (0, 1) } else { (1, 0) }
        );
        assert_eq!(lock(&guest.bus.calls).len(), if called { 2 } else { 0 });
    }
}

/// Only the system in the guest may speak for it, not every program that runs there.
#[test]
fn a_program_in_the_guest_makes_no_hypercalls() {
    for call in [POST, FAST_SIGNAL] {
        only_the_system_makes(call);
    }
}

fn only_the_system_makes(call: u64) {
    let mut code = Code::default();
    code.set_hypercalls_up();
    // The same call from the system, to see that it is a good one.
    code.hypercall(call, INPUT);
    code.raw(&[0x6a, 0x2b, 0x68]).raw(&(STACK_END as u32 - 0x400).to_le_bytes()); // push ss; push rsp
    code.raw(&[0x6a, 0x02, 0x6a, 0x23, 0x68]).raw(&(PROGRAM as u32).to_le_bytes()); // push flags, cs and rip
    code.raw(&[0x48, 0xcf]); // iretq
    let mut program = Code::default();
    program.hypercall(call, INPUT).raw(&[0xeb, 0xfe]);
    let Some(guest) = guest(&code.0) else { return };
    guest.vm.mem.write_bytes(PROGRAM, &program.0).unwrap();
    catch_invalid_opcodes(&guest.vm.mem);
    guest.cpus.start();
    guest.wait_until("the program gets a fault", || !guest.wrote(ROOM).is_empty());
    assert_eq!(guest.wrote(RESULT), [ANSWER]);
    assert_eq!(lock(&guest.bus.calls).len(), 1);
}
