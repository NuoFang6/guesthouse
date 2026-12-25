// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The live tests run small real-mode programs in a partition. A PC without the hypervisor skips them.

use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Hypervisor::*;

use super::irq::decode_msi;
use super::vcpu::after;
use super::*;
use crate::arch::x86_64::layout::X86_IOAPIC_BASE;
use crate::error::VmmError;
use crate::hypervisor::{IrqChip, MsiMessage, Stage2Mapper};
use crate::mem::GuestMemory;
use crate::mmio::{MmioRouter, MmioRouterBuilder};
use crate::pio::{PioDevice, PioRouterBuilder};
use crate::skipped::{not_for_this_pc, skipped};
use crate::traits::MmioDevice;

mod nested;

const RAM: usize = 256 * 1024;
pub(super) const CODE: u64 = 0x1000;
pub(super) const DEVICE: u64 = 0x8_0000;

/// Records what the guest writes, and reads as fixed values.
#[derive(Default)]
pub(super) struct Recorder(Mutex<Vec<(u64, usize, u64)>>);

impl Recorder {
    pub(super) fn seen(&self) -> Vec<(u64, usize, u64)> {
        self.0.lock().unwrap().clone()
    }
}

impl PioDevice for Recorder {
    fn pio_read(&self, offset: u16, _size: usize) -> u32 {
        0x50 + u32::from(offset)
    }

    fn pio_write(&self, offset: u16, size: usize, value: u32) {
        self.0.lock().unwrap().push((u64::from(offset), size, u64::from(value)));
    }

    fn name(&self) -> &'static str {
        "recorder"
    }
}

impl MmioDevice for Recorder {
    fn read(&self, offset: u64, _size: usize) -> u64 {
        0x1122_3344 + offset
    }

    fn write(&self, offset: u64, size: usize, value: u64) {
        self.0.lock().unwrap().push((offset, size, value));
    }

    fn name(&self) -> &'static str {
        "recorder"
    }
}

/// A process has one VM at a time, and the tests are one process.
pub(crate) fn one_at_a_time() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A VM without its processors, with a recorder at ports 0x10 to 0x13 and one in memory at [`DEVICE`].
pub(super) struct Vm {
    pub(super) mapper: WhpStage2Mapper,
    pub(super) irq: Arc<WhpIrqChip>,
    pub(super) mem: Arc<GuestMemory>,
    pub(super) ports: Arc<Recorder>,
    pub(super) device: Arc<Recorder>,
    pub(super) mmio: Arc<MmioRouter>,
    pub(super) partition: Arc<WhpPartition>,
    /// Last, so the VM is gone before the next test's turn.
    _turn: MutexGuard<'static, ()>,
}

impl Vm {
    /// What another thread may drop, and the turn, which it may not. Keep that until the rest is gone.
    pub(super) fn without_turn(self) -> (impl Send + 'static, MutexGuard<'static, ()>) {
        let Self { mapper, irq, mem, ports, device, mmio, partition, _turn: turn } = self;
        ((mapper, irq, mem, ports, device, mmio, partition), turn)
    }
}

pub(super) struct Guest {
    vcpu: WhpVcpu,
    vm: Vm,
}

impl std::ops::Deref for Guest {
    type Target = Vm;

    fn deref(&self) -> &Vm {
        &self.vm
    }
}

pub(super) fn segment(base: u64, limit: u32, attributes: u16) -> WHV_REGISTER_VALUE {
    WHV_REGISTER_VALUE {
        Segment: WHV_X64_SEGMENT_REGISTER {
            Base: base,
            Limit: limit,
            Selector: (base >> 4) as u16,
            Anonymous: WHV_X64_SEGMENT_REGISTER_0 { Attributes: attributes },
        },
    }
}

/// Start a processor at [`CODE`] in real mode, with its data segment at `data_base`.
pub(super) fn start_in_real_mode(
    partition: &WhpPartition,
    index: u32,
    data_base: u64,
) -> Result<(), VmmError> {
    let names = [
        WHvX64RegisterCs,
        WHvX64RegisterDs,
        WHvX64RegisterEs,
        WHvX64RegisterSs,
        WHvX64RegisterRip,
        WHvX64RegisterRsp,
        WHvX64RegisterRflags,
    ];
    let number = |n| WHV_REGISTER_VALUE { Reg64: n };
    let values = [
        segment(0, 0xffff, 0x9b),
        segment(data_base, 0xffff, 0x93),
        segment(X86_IOAPIC_BASE, 0xffff, 0x93),
        segment(0, 0xffff, 0x93),
        number(CODE),
        number(0x8000),
        number(2),
    ];
    partition.set_registers(index, &names, &values)
}

/// `None` on a PC that can't run one.
pub(super) fn vm(num_vcpus: u32, code: &[u8]) -> Option<Vm> {
    vm_with(num_vcpus, code, RAM)
}

/// As [`vm`], with another size of RAM. More than [`DEVICE`] hides that.
pub(super) fn vm_with(num_vcpus: u32, code: &[u8], ram: usize) -> Option<Vm> {
    vm_made_by(WhpPartition::new, num_vcpus, code, ram)
}

fn vm_made_by(
    make: impl FnOnce(u32) -> Result<WhpPartition, VmmError>,
    num_vcpus: u32,
    code: &[u8],
    ram: usize,
) -> Option<Vm> {
    if let Err(err) = WhpPartition::available() {
        skipped(&err.to_string());
        return None;
    }
    let turn = one_at_a_time();
    let partition = Arc::new(make(num_vcpus).unwrap());
    let mem = Arc::new(GuestMemory::new_shm(0, ram).unwrap());
    mem.write_bytes(CODE, code).unwrap();
    let mapper = WhpStage2Mapper::new(Arc::clone(&partition));
    mapper.map_guest_memory(&mem).unwrap();

    let ports = Arc::new(Recorder::default());
    let device = Arc::new(Recorder::default());
    let mut mmio: MmioRouterBuilder = MmioRouter::builder();
    mmio.register(DEVICE, 0x1000, Arc::clone(&device) as Arc<dyn MmioDevice>);
    let irq = Arc::new(WhpIrqChip::new(Arc::clone(&partition)));
    mmio.register(X86_IOAPIC_BASE, 0x1000, irq.io_apic());
    let mmio = Arc::new(mmio.build().unwrap());
    Some(Vm { mapper, irq, mem, ports, device, mmio, partition, _turn: turn })
}

/// A one-processor VM that starts `code` in real mode, with its data segment at `data_base`.
pub(super) fn guest(code: &[u8], data_base: u64) -> Option<Guest> {
    let vm = vm(1, code)?;
    let mut pio = PioRouterBuilder::new();
    pio.register(0x10, 4, Arc::clone(&vm.ports) as Arc<dyn PioDevice>);
    let (irq, mem, mmio) = (Arc::clone(&vm.irq), Arc::clone(&vm.mem), Arc::clone(&vm.mmio));
    let vcpu =
        WhpVcpu::new(Arc::clone(&vm.partition), 0, irq, mem, Arc::new(pio.build().unwrap()), mmio).unwrap();
    start_in_real_mode(&vm.partition, 0, data_base).unwrap();
    Some(Guest { vcpu, vm })
}

impl Guest {
    /// Run until the guest has written to a port `writes` times.
    pub(super) fn run_until_port_writes(&mut self, writes: usize) {
        let canceller = self.vcpu.canceller();
        let (done, waiting) = mpsc::channel::<()>();
        // A guest that never gets there must fail the test, not hang it.
        let watchdog = std::thread::spawn(move || {
            if waiting.recv_timeout(Duration::from_secs(10)) == Err(mpsc::RecvTimeoutError::Timeout) {
                canceller.cancel().unwrap();
            }
        });
        while self.ports.seen().len() < writes {
            assert_eq!(self.vcpu.run(), WhpExit::Handled, "the guest wrote {:x?}", self.ports.seen());
        }
        drop(done);
        watchdog.join().unwrap();
    }

    /// Run for a moment, and return how often the guest has written to a port by then.
    fn port_writes_after_a_moment(&mut self) -> usize {
        let canceller = self.vcpu.canceller();
        let kick = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            canceller.cancel().unwrap();
        });
        loop {
            match self.vcpu.run() {
                WhpExit::Handled => {}
                WhpExit::Cancelled => break,
                other => panic!("{other:?}"),
            }
        }
        kick.join().unwrap();
        self.ports.seen().len()
    }
}

#[test]
fn a_guest_reaches_ports_a_device_and_its_ram() {
    #[rustfmt::skip]
    let code = [
        0xb0, 0x2a,                   // mov al, 0x2a
        0xe6, 0x10,                   // out 0x10, al
        0xe4, 0x11,                   // in al, 0x11
        0xe6, 0x10,                   // out 0x10, al
        0x66, 0xa1, 0x08, 0x00,       // mov eax, [8]        the device, DS is its base
        0x66, 0xa3, 0x20, 0x00,       // mov [0x20], eax
        0x2e, 0x66, 0xa3, 0x00, 0x20, // mov cs:[0x2000], eax  RAM
        0xe7, 0x12,                   // out 0x12, ax
        0xf4,                         // hlt
    ];
    let Some(mut guest) = guest(&code, DEVICE) else { return };
    guest.run_until_port_writes(3);
    assert_eq!(guest.ports.seen(), [(0, 1, 0x2a), (0, 1, 0x51), (2, 2, 0x334c)]);
    assert_eq!(guest.device.seen(), [(0x20, 4, 0x1122_334c)]);
    assert_eq!(guest.mem.read_u32_le(0x2000), Some(0x1122_334c));
}

#[test]
fn a_string_instruction_copies_from_ram_to_a_port() {
    #[rustfmt::skip]
    let code = [
        0xbe, 0x00, 0x20, // mov si, 0x2000
        0xba, 0x10, 0x00, // mov dx, 0x10
        0xb9, 0x03, 0x00, // mov cx, 3
        0xfc,             // cld
        0xf3, 0x6e,       // rep outsb
        0xf4,             // hlt
    ];
    let Some(mut guest) = guest(&code, 0) else { return };
    guest.mem.write_bytes(0x2000, b"abc").unwrap();
    guest.run_until_port_writes(3);
    assert_eq!(guest.ports.seen(), [(0, 1, 0x61), (0, 1, 0x62), (0, 1, 0x63)]);
}

#[test]
fn a_fault_in_real_mode_has_no_error_code() {
    #[rustfmt::skip]
    let code = [
        0x66, 0xb9, 0x34, 0x12, 0x00, 0x00, // mov ecx, 0x1234
        0x0f, 0x30,                         // wrmsr
        0xf4,                               // hlt
    ];
    let Some(mut guest) = guest(&code, 0) else { return };
    // pop eax, the IP and CS; out 0x10, eax; hlt
    guest.mem.write_bytes(0x1100, &[0x66, 0x58, 0x66, 0xe7, 0x10, 0xf4]).unwrap();
    guest.mem.write_u32_le(13 * 4, 0x1100).unwrap();
    guest.run_until_port_writes(1);
    assert_eq!(guest.ports.seen(), [(0, 4, CODE + 6)]);
}

#[test]
fn a_register_nobody_has_is_a_fault_and_amds_are_there() {
    const GDT: u64 = 0x3000;
    const IDT: u64 = 0x4000;
    #[rustfmt::skip]
    let code = [
        0xb9, 0x15, 0x00, 0x01, 0xc0, // mov ecx, 0xc0010015
        0x0f, 0x32,                   // rdmsr
        0xe7, 0x10,                   // out 0x10, eax
        0xb9, 0x34, 0x12, 0x00, 0x00, // mov ecx, 0x1234
        0x0f, 0x30,                   // wrmsr
        0xf4,                         // hlt
    ];
    let handler = [0x59, 0x58, 0xe7, 0x10, 0xf4]; // pop ecx, the error code; pop eax; out 0x10, eax; hlt
    let Some(mut guest) = guest(&code, 0) else { return };
    guest.mem.write_bytes(0x1100, &handler).unwrap();
    // A 32-bit code segment at 8, and an interrupt gate for the general protection fault.
    guest.mem.write_u64_le(GDT + 8, 0x00cf_9b00_0000_ffff).unwrap();
    guest.mem.write_u64_le(IDT + 13 * 8, 0x0000_8e00_0008_1100).unwrap();
    let flat = |selector, attributes| {
        let mut value = segment(0, u32::MAX, attributes);
        value.Segment.Selector = selector;
        value
    };
    let table = |base| WHV_REGISTER_VALUE {
        Table: WHV_X64_TABLE_REGISTER { Limit: 0xff, Base: base, ..Default::default() },
    };
    let names =
        [WHvX64RegisterCr0, WHvX64RegisterCs, WHvX64RegisterSs, WHvX64RegisterGdtr, WHvX64RegisterIdtr];
    let values = [
        WHV_REGISTER_VALUE { Reg64: 1 << 4 | 1 },
        flat(8, 0xc09b),
        flat(0x10, 0xc093),
        table(GDT),
        table(IDT),
    ];
    guest.partition.set_registers(0, &names, &values).unwrap();
    if super::cpuid::host_is_amd() {
        guest.run_until_port_writes(2);
        // The fault says where it came from, the WRMSR itself.
        assert_eq!(guest.ports.seen(), [(0, 4, 1 << 24), (0, 4, CODE + 14)]);
    } else {
        guest.run_until_port_writes(1);
        assert_eq!(guest.ports.seen(), [(0, 4, CODE + 5)]);
    }
}

/// Those that Windows as a guest, or OpenVMM on its behalf, takes for granted on an AMD processor. Which of
/// them the PC's Windows carries out itself is its own business.
#[test]
fn amds_registers_are_read_and_written_without_a_fault() {
    if !super::cpuid::host_is_amd() {
        return not_for_this_pc("the processor isn't AMD's");
    }
    #[rustfmt::skip]
    let code = [
        0x0f, 0x32,       // rdmsr
        0x66, 0xe7, 0x10, // out 0x10, eax
        0x0f, 0x30,       // wrmsr
        0xe6, 0x11,       // out 0x11, al
        0xf4,             // hlt
    ];
    let Some(mut guest) = guest(&code, 0) else { return };
    // out 0x12, al; hlt
    guest.mem.write_bytes(0x1100, &[0xe6, 0x12, 0xf4]).unwrap();
    guest.mem.write_u32_le(13 * 4, 0x1100).unwrap();
    let registers = [0xc001_0010, 0xc001_0015, 0xc001_001f, 0xc001_0055, 0xc001_0115]
        .into_iter()
        .chain(0xc001_0000..=0xc001_0007)
        .chain(0xc001_0140..=0xc001_0141)
        .chain(0xc001_1020..=0xc001_102c);
    let mut faults = Vec::new();
    for msr in registers {
        for (writes, what) in [(1, "read"), (2, "write")] {
            if writes == 1 {
                start_in_real_mode(&guest.partition, 0, 0).unwrap();
                let value = WHV_REGISTER_VALUE { Reg64: msr };
                guest.partition.set_registers(0, &[WHvX64RegisterRcx], &[value]).unwrap();
            }
            let before = guest.ports.seen().len();
            guest.run_until_port_writes(before + 1);
            if guest.ports.seen()[before].0 == 2 {
                faults.push(format!("{what} of 0x{msr:x}"));
                break;
            }
        }
    }
    assert!(faults.is_empty(), "{faults:?}");
}

#[test]
fn registers_are_set_from_any_address() {
    #[repr(C, align(16))]
    struct Shifted {
        by: u64,
        value: [WHV_REGISTER_VALUE; 1],
    }
    let Some(guest) = guest(&[0xf4], 0) else { return };
    // Windows takes these with instructions that need an aligned address, and the bindings don't say so.
    for name in [WHvX64RegisterCr0, WHvX64RegisterCr3, WHvX64RegisterEfer, WHvRegisterPendingEvent] {
        let shifted = Shifted { by: 0, value: guest.partition.registers(0, &[name]).unwrap() };
        assert_eq!((&raw const shifted.value).addr() % 16, 8 + shifted.by as usize);
        guest.partition.set_registers(0, &[name], &shifted.value).unwrap();
    }
}

#[test]
fn a_string_instruction_copies_between_a_device_and_what_one_has_mapped() {
    const BAR: u64 = 0x100_0000;
    const CONTENT: [u8; 4] = [0xa1, 0xb2, 0xc3, 0xd4];
    // cld; mov cx, 4; rep movsb; out 0x10, al; hlt
    let code = [0xfc, 0xb9, 0x04, 0x00, 0xf3, 0xa4, 0xe6, 0x10, 0xf4];
    let page = crate::os::host_page_size();
    let run = |from: u64, to: u64| {
        let mut guest = guest(&code, from)?;
        let bar = Arc::new(GuestMemory::new_shm(0, page).unwrap());
        bar.write_bytes(0, &CONTENT).unwrap();
        guest.mapper.map(bar.host_ptr(), BAR, page, true).unwrap();
        let es = segment(to, 0xffff, 0x93);
        guest.partition.set_registers(0, &[WHvX64RegisterEs], &[es]).unwrap();
        guest.run_until_port_writes(1);
        let mut content = [0; 4];
        bar.read_bytes(0, &mut content).unwrap();
        guest.mapper.unmap(BAR, page).unwrap();
        Some((guest.device.seen(), content))
    };
    let Some((written, _)) = run(BAR, DEVICE) else { return };
    assert_eq!(written, [(0, 1, 0xa1), (1, 1, 0xb2), (2, 1, 0xc3), (3, 1, 0xd4)]);
    let (_, read) = run(DEVICE, BAR).unwrap();
    assert_eq!(read, [0x44, 0x45, 0x46, 0x47]);
}

#[test]
fn a_message_interrupt_wakes_a_halted_guest() {
    #[rustfmt::skip]
    let code = [
        0x66, 0xc7, 0x06, 0xf0, 0x00, 0xff, 0x01, 0x00, 0x00, // mov dword [0xf0], 0x1ff  local APIC on
        0xfb,                                                 // sti
        0xe6, 0x10,                                           // out 0x10, al
        0xf4,                                                 // hlt
        0xeb, 0xfd,                                           // jmp back to hlt
    ];
    let handler = [0xb0, 0x99, 0xe6, 0x11, 0xcf]; // mov al, 0x99; out 0x11, al; iret
    let Some(mut guest) = guest(&code, 0xfee0_0000) else { return };
    guest.mem.write_bytes(0x1100, &handler).unwrap();
    guest.mem.write_u32_le(0x40 * 4, 0x1100).unwrap();
    guest.run_until_port_writes(1);

    assert_eq!(guest.port_writes_after_a_moment(), 1, "it halts");
    let nobody = MsiMessage::new(0, 0xfee0_7000, 0x40);
    guest.irq.send_msi_message(nobody).unwrap();
    assert_eq!(guest.port_writes_after_a_moment(), 1, "there is no processor 7");

    guest.irq.send_msi_message(MsiMessage::new(0, 0xfee0_0000, 0x40)).unwrap();
    guest.run_until_port_writes(2);
    assert_eq!(guest.ports.seen()[1], (1, 1, 0x99));
}

/// Windows as a guest reads this register to wait, as soon as Hyper-V's leaves have it.
#[test]
fn a_guest_idles_by_hyper_vs_register_until_an_interrupt() {
    #[rustfmt::skip]
    let code = [
        0x66, 0xc7, 0x06, 0xf0, 0x00, 0xff, 0x01, 0x00, 0x00, // mov dword [0xf0], 0x1ff  local APIC on
        0xfa,                                                 // cli
        0xe6, 0x10,                                           // out 0x10, al
        0x66, 0xb9, 0xf0, 0x00, 0x00, 0x40,                   // mov ecx, 0x400000f0
        0x0f, 0x32,                                           // rdmsr
        0xe6, 0x12,                                           // out 0x12, al
        0xfb,                                                 // sti
        0xf4,                                                 // hlt
        0xeb, 0xfd,                                           // jmp back to hlt
    ];
    let ports = |guest: &Guest| guest.ports.seen().iter().map(|write| write.0).collect::<Vec<_>>();
    let Some(mut guest) = guest(&code, 0xfee0_0000) else { return };
    guest.mem.write_bytes(0x1100, &[0xe6, 0x11, 0xcf]).unwrap(); // out 0x11, al; iret
    guest.mem.write_u32_le(0x40 * 4, 0x1100).unwrap();
    guest.mem.write_bytes(0x1200, &[0xe6, 0x13, 0xf4]).unwrap(); // out 0x13, al; hlt
    guest.mem.write_u32_le(13 * 4, 0x1200).unwrap();
    guest.run_until_port_writes(1);
    guest.port_writes_after_a_moment();
    assert_eq!(ports(&guest), [0], "it waits, and has no fault");

    // Interrupts are off, and one ends the wait all the same. It is taken once they are on.
    guest.irq.send_msi_message(MsiMessage::new(0, 0xfee0_0000, 0x40)).unwrap();
    guest.run_until_port_writes(3);
    assert_eq!(ports(&guest), [0, 2, 1]);
}

#[test]
fn a_line_interrupts_until_it_is_down() {
    #[rustfmt::skip]
    let code = [
        0x66, 0xc7, 0x06, 0xf0, 0x00, 0xff, 0x01, 0x00, 0x00,       // mov dword [0xf0], 0x1ff  local APIC on
        0x26, 0x66, 0xc7, 0x06, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, // mov dword es:[0], 0x18  I/O APIC pin 4
        0x26, 0x66, 0xc7, 0x06, 0x10, 0x00, 0x40, 0x80, 0x00, 0x00, // mov dword es:[0x10], 0x8040  level, 0x40
        0xfb,                                                       // sti
        0xe6, 0x10,                                                 // out 0x10, al
        0xf4,                                                       // hlt
        0xeb, 0xfd,                                                 // jmp back to hlt
    ];
    #[rustfmt::skip]
    let handler = [
        0xb0, 0x99, 0xe6, 0x11,                               // mov al, 0x99; out 0x11, al
        0x66, 0xc7, 0x06, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x00, // mov dword [0xb0], 0  done with it
        0xcf,                                                 // iret
    ];
    let Some(mut guest) = guest(&code, 0xfee0_0000) else { return };
    guest.mem.write_bytes(0x1100, &handler).unwrap();
    guest.mem.write_u32_le(0x40 * 4, 0x1100).unwrap();
    guest.run_until_port_writes(1);
    assert_eq!(guest.port_writes_after_a_moment(), 1, "nothing is up yet");

    guest.irq.set_irq_line(4, true).unwrap();
    guest.run_until_port_writes(4);
    guest.irq.set_irq_line(4, false).unwrap();
    // One more may have been on its way.
    let settled = (0..5).map(|_| guest.port_writes_after_a_moment()).last().unwrap();
    assert!(settled <= 5, "{settled}");

    guest.irq.set_irq_line(4, true).unwrap();
    guest.run_until_port_writes(settled + 1);
    assert!(guest.ports.seen()[1..].iter().all(|&write| write == (1, 1, 0x99)));
    assert!(guest.irq.set_irq_line(24, true).is_err());
}

#[test]
fn a_halted_guest_leaves_when_it_is_cancelled() {
    let Some(mut guest) = guest(&[0xfa, 0xf4, 0xeb, 0xfd], 0) else { return }; // cli; hlt; jmp back
    let canceller = guest.vcpu.canceller();
    let started = Instant::now();
    let kick = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        canceller.cancel().unwrap();
    });
    assert_eq!(guest.vcpu.run(), WhpExit::Cancelled);
    assert!(started.elapsed() >= Duration::from_millis(100), "it left before it was asked to");
    kick.join().unwrap();
}

#[test]
fn mappings_do_not_overlap_and_keep_their_memory() {
    let Some(guest) = guest(&[0xf4], 0) else { return };
    let page = crate::os::host_page_size();
    let bar = Arc::new(GuestMemory::new_shm(0, 4 * page).unwrap());
    let at = 0x10_0000;
    // SAFETY: `bar` owns the pages it is passed along with.
    unsafe {
        guest.mapper.map_shared_slice(bar.host_ptr(), at, 4 * page, true, Arc::clone(&bar) as _).unwrap();
    }
    assert_eq!(Arc::strong_count(&bar), 2);
    assert_eq!(guest.mapper.map(bar.host_ptr(), at + page as u64, page, false), Err(VmmError::Exists));
    assert!(guest.mapper.map(bar.host_ptr(), at + 1, page, false).is_err(), "unaligned");
    assert!(guest.mapper.unmap(at, page).is_err(), "a part of a mapping");
    guest.mapper.unmap(at, 4 * page).unwrap();
    assert_eq!(Arc::strong_count(&bar), 1);
    guest.mapper.map(bar.host_ptr(), at, page, false).unwrap();
}

#[test]
fn a_place_is_given_out_once() {
    let Some(guest) = guest(&[0xf4], 0) else { return };
    let page = crate::os::host_page_size();
    let bar = GuestMemory::new_shm(0, 4 * page).unwrap();
    let (at, size) = (0x10_0000, page as u64);
    let reserve = |at, size| WhpReservation::new(Arc::clone(&guest.partition), at, size);
    let map = |at| guest.mapper.map(bar.host_ptr(), at, page, true);
    let kept = reserve(at, 4 * size).unwrap();
    for taken in [at, at + size, at + 3 * size] {
        assert_eq!(map(taken), Err(VmmError::Exists));
        assert_eq!(reserve(taken, size).err(), Some(VmmError::Exists));
    }
    assert_eq!(reserve(at - size, 6 * size).err(), Some(VmmError::Exists), "around it");
    assert!(guest.mapper.unmap(at, 4 * page).is_err(), "nothing is mapped there");
    // Beside it there is room for both.
    map(at + 4 * size).unwrap();
    let before = reserve(at - size, size).unwrap();
    drop(kept);
    assert_eq!(reserve(at, 5 * size).err(), Some(VmmError::Exists), "over what is mapped");
    map(at).unwrap();
    drop(before);
    map(at - size).unwrap();
    for (at, size) in [(at + 1, size), (at, 0), (at, 1), (u64::MAX - size + 1, size)] {
        assert!(matches!(reserve(at, size), Err(VmmError::BadArgument(_))), "{size:#x} at {at:#x}");
    }
}

#[test]
fn a_process_has_one_vm_at_a_time() {
    if WhpPartition::available().is_err() {
        skipped("no hypervisor");
        return;
    }
    let _turn = one_at_a_time();
    let first = WhpPartition::new(1).unwrap();
    assert!(matches!(WhpPartition::new(1), Err(VmmError::Unsupported(_))));
    drop(first);
    WhpPartition::new(1).unwrap();
}

#[test]
fn the_first_address_comes_after_the_last() {
    let mut context = WHV_VP_EXIT_CONTEXT { _bitfield: 0xf3, ..Default::default() };
    let next = |context, rip| after(&WHV_VP_EXIT_CONTEXT { Rip: rip, ..context });
    // Also of 32-bit code that a system in long mode runs.
    for (state, code) in [(0, 0), (0, 1 << 13), (1 << 4, 0)] {
        context.ExecutionState.AsUINT16 = state;
        context.Cs.Anonymous.Attributes = code;
        assert_eq!([0x1000, 0xffff_fffd, 0xffff_ffff].map(|rip| next(context, rip)), [0x1003, 0, 2]);
    }
    context.Cs.Anonymous.Attributes = 1 << 13;
    let rips = [0x1000, 0xffff_ffff, u64::MAX - 2, u64::MAX];
    assert_eq!(rips.map(|rip| next(context, rip)), [0x1003, 0x1_0000_0002, 0, 2]);
}

#[test]
fn an_msi_is_read_as_a_local_apic_reads_it() {
    let fields = |address, data| {
        let c = decode_msi(MsiMessage::new(0, address, data)).unwrap();
        (c._bitfield, c.Destination, c.Vector)
    };
    assert_eq!(fields(0xfee0_3000, 0x0041), (0, 3, 0x41));
    // Lowest priority, logical destination, level triggered.
    assert_eq!(fields(0xfee0_1004, 0x8161), (0x1101, 1, 0x61));
    // To one of those named by a logical destination.
    assert_eq!(fields(0xfee0_300c, 0x0041), (0x101, 3, 0x41));
    // Processor 0x102, above what the eight ordinary bits hold.
    assert_eq!(fields(0xfee0_2020, 0x0041), (0, 0x102, 0x41));
    assert!(decode_msi(MsiMessage::new(0, 0x1000, 0x41)).is_err());
    assert!(matches!(decode_msi(MsiMessage::new(0, 0xfee0_0000, 0x700)), Err(VmmError::Unsupported(_))));
}

/// Windows doesn't let a process give up win32k calls once it has this library.
pub(crate) fn load_the_window_system() {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

    let name = windows_sys::core::w!("user32.dll");
    // SAFETY: a nul-terminated literal, and one of Windows' own libraries.
    let library = unsafe { LoadLibraryExW(name, std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    assert!(!library.is_null());
}
