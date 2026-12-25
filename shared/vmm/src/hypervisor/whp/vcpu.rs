// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One virtual processor: running it, and what is done with each exit.
//!
//! Windows says that a port or an address was touched, but not what the instruction does with it.
//! Its own emulator library works that out, and asks us for registers, memory and devices.

use std::any::Any;
use std::cell::Cell;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{E_FAIL, E_INVALIDARG, S_OK};
use windows_sys::Win32::System::Hypervisor::*;
use windows_sys::core::HRESULT;

use super::api::{Aligned, check};
use super::cpuid::host_is_amd;
use super::foreign::read_as_guest;
use super::irq::WhpIrqChip;
use super::memory::Access;
use super::msr;
use super::partition::WhpPartition;
use super::synic;
use crate::devices::vmbus::VmbusExitHandler;
use crate::error::VmmError;
use crate::mem::GuestMemory;
use crate::mmio::MmioRouter;
use crate::pio::PioRouter;

/// How often a processor asks for a piece of RAM that Windows refuses, in case the PC is short of memory only for
/// now. That takes 10 seconds or a little more.
const TRIES: u32 = 1000;
const BETWEEN_TRIES: Duration = Duration::from_millis(10);

/// Why [`WhpVcpu::run`] came back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WhpExit {
    /// A device access was carried out. Run it again.
    Handled,
    /// [`WhpVcpuCanceller::cancel`] was called.
    Cancelled,
    /// The guest halted. With the local APIC in the hypervisor, that normally waits there.
    Halted,
    /// A triple fault, which a PC answers with a reset.
    TripleFault(String),
    /// Nothing this backend can go on from.
    Fatal(String),
}

/// Makes a processor leave the guest, from any thread. One that isn't running leaves as soon as it is.
#[derive(Clone)]
pub struct WhpVcpuCanceller {
    partition: Arc<WhpPartition>,
    index: u32,
}

impl WhpVcpuCanceller {
    pub fn cancel(&self) -> Result<(), VmmError> {
        // SAFETY: the partition is live. Windows allows this call from any thread.
        let result = unsafe {
            (self.partition.api.WHvCancelRunVirtualProcessor)(self.partition.handle, self.index, 0)
        };
        check("WHvCancelRunVirtualProcessor", result)
    }
}

/// Tries at one place with one instruction. After that it won't get any better.
const MOST_TIMES: u32 = 64;

/// Where a processor found nothing, by which instruction, and how often.
#[derive(Clone, Copy)]
struct FoundNothing {
    rip: u64,
    at: u64,
    times: u32,
    when: Instant,
}

/// Owned virtual processor. It starts out in the state a PC's has after a reset.
pub struct WhpVcpu {
    partition: Arc<WhpPartition>,
    index: u32,
    emulator: *mut c_void,
    irq: Arc<WhpIrqChip>,
    mem: Arc<GuestMemory>,
    pio: Arc<PioRouter>,
    mmio: Arc<MmioRouter>,
    vmbus: Option<Arc<dyn VmbusExitHandler>>,
    /// Whether a guest in the guest may reach a device, see [`Self::is_in_an_inner_guest`].
    pub(super) serves_inner_guests: bool,
    /// How often Windows refused it RAM since it last got some.
    refused: u32,
    /// The last such place that it was let try again at.
    found_nothing: Cell<Option<FoundNothing>>,
    /// A device's panic, which can't unwind through the emulator. [`Self::run`] goes on with it.
    panicked: Cell<Option<Box<dyn Any + Send>>>,
}

// SAFETY: neither the processor nor the emulator belongs to a thread. Both are used through
// `&mut self` only, so by one thread at a time.
unsafe impl Send for WhpVcpu {}

impl WhpVcpu {
    pub fn new(
        partition: Arc<WhpPartition>,
        index: u32,
        irq: Arc<WhpIrqChip>,
        mem: Arc<GuestMemory>,
        pio: Arc<PioRouter>,
        mmio: Arc<MmioRouter>,
    ) -> Result<Self, VmmError> {
        if index >= partition.num_vcpus() {
            return Err(VmmError::bad_argument(format!("the VM has no processor {index}")));
        }
        let callbacks = WHV_EMULATOR_CALLBACKS {
            Size: size_of::<WHV_EMULATOR_CALLBACKS>() as u32,
            Reserved: 0,
            WHvEmulatorIoPortCallback: Some(on_port),
            WHvEmulatorMemoryCallback: Some(on_memory),
            WHvEmulatorGetVirtualProcessorRegisters: Some(on_get_registers),
            WHvEmulatorSetVirtualProcessorRegisters: Some(on_set_registers),
            WHvEmulatorTranslateGvaPage: Some(on_translate),
        };
        let mut emulator = std::ptr::null_mut();
        // SAFETY: `callbacks` is complete, and Windows copies it.
        let result = unsafe { (partition.api.WHvEmulatorCreateEmulator)(&callbacks, &mut emulator) };
        check("WHvEmulatorCreateEmulator", result)?;
        // SAFETY: the partition is set up, and `index` is within its processor count.
        let result = unsafe { (partition.api.WHvCreateVirtualProcessor)(partition.handle, index, 0) };
        if let Err(err) = check("WHvCreateVirtualProcessor", result) {
            // SAFETY: the emulator was created above, and nothing uses it.
            unsafe { (partition.api.WHvEmulatorDestroyEmulator)(emulator) };
            return Err(err);
        }
        Ok(Self {
            partition,
            index,
            emulator,
            irq,
            mem,
            pio,
            mmio,
            vmbus: None,
            serves_inner_guests: host_is_amd(),
            refused: 0,
            found_nothing: Cell::default(),
            panicked: Cell::new(None),
        })
    }

    /// Hand the guest's messages for a VMBus to this one.
    pub fn set_vmbus(&mut self, vmbus: Arc<dyn VmbusExitHandler>) {
        self.vmbus = Some(vmbus);
    }

    pub fn canceller(&self) -> WhpVcpuCanceller {
        WhpVcpuCanceller { partition: Arc::clone(&self.partition), index: self.index }
    }

    /// Have the guest go on until it leaves, whatever for.
    fn enter(&mut self) -> Result<WHV_RUN_VP_EXIT_CONTEXT, VmmError> {
        let mut exit = Aligned(WHV_RUN_VP_EXIT_CONTEXT::default());
        // SAFETY: `exit` has the size said and the alignment Windows gives it, and `&mut self` makes this the only thread to run it.
        let result = unsafe {
            (self.partition.api.WHvRunVirtualProcessor)(
                self.partition.handle,
                self.index,
                (&raw mut exit.0).cast(),
                size_of::<WHV_RUN_VP_EXIT_CONTEXT>() as u32,
            )
        };
        check("WHvRunVirtualProcessor", result).map(|()| exit.0)
    }

    /// Run the guest until it needs something from us, and see to that. If that is a piece of its RAM, it goes on at
    /// once. A cancel meanwhile isn't lost, it ends the next run.
    pub fn run(&mut self) -> WhpExit {
        let exit = loop {
            let given = self.partition.mappings.given();
            let exit = match self.enter() {
                Ok(exit) => exit,
                Err(err) => return WhpExit::Fatal(format!("processor {}: {err}", self.index)),
            };
            if exit.ExitReason != WHvRunVpExitReasonMemoryAccess {
                break exit;
            }
            // SAFETY: this exit reason goes with the memory member.
            let gpa = unsafe { exit.Anonymous.MemoryAccess.Gpa };
            // Before all else, as a hypercall may have its parameters where the guest hasn't been yet.
            match self.partition.mappings.access(&self.partition, gpa, given) {
                Access::Again => self.refused = 0,
                Access::Failed(err) => {
                    self.refused += 1;
                    if self.refused >= TRIES {
                        let what = format!("processor {} can't have its RAM at 0x{gpa:x}: {err}", self.index);
                        return WhpExit::Fatal(what);
                    }
                    // The same instruction asks again, unless the VM is to pause or end by then.
                    std::thread::sleep(BETWEEN_TRIES);
                    return WhpExit::Handled;
                }
                Access::ToDo => break exit,
            }
        };
        let handled = |result: Result<(), VmmError>| match result {
            Ok(()) => WhpExit::Handled,
            Err(err) => WhpExit::Fatal(format!("processor {}: {err}", self.index)),
        };
        let for_a_device =
            [WHvRunVpExitReasonX64IoPortAccess, WHvRunVpExitReasonMemoryAccess].contains(&exit.ExitReason);
        if for_a_device && !self.serves_inner_guests && self.partition.is_nested() {
            match self.is_in_an_inner_guest() {
                Ok(false) => {}
                Ok(true) => {
                    return WhpExit::Fatal(format!(
                        "processor {}: a virtual machine in the guest uses a device of the guest's, which works on \
                         AMD processors only, RIP=0x{:x}",
                        self.index, exit.VpContext.Rip
                    ));
                }
                Err(err) => return handled(Err(err)),
            }
        }
        let context = std::ptr::from_ref::<Self>(self).cast::<c_void>();
        let api = self.partition.api;
        let mut status = WHV_EMULATOR_STATUS { AsUINT32: 0 };
        let mut touched = None;
        #[allow(non_upper_case_globals)]
        let (what, result) = match exit.ExitReason {
            WHvRunVpExitReasonX64IoPortAccess => {
                // SAFETY: this exit reason goes with the port member. The callbacks get `self`,
                // which outlives the call and isn't changed during it.
                let result = unsafe {
                    let access = &exit.Anonymous.IoPortAccess;
                    (api.WHvEmulatorTryIoEmulation)(
                        self.emulator,
                        context,
                        &exit.VpContext,
                        access,
                        &mut status,
                    )
                };
                ("a port access", result)
            }
            WHvRunVpExitReasonMemoryAccess => {
                // SAFETY: this exit reason goes with the memory member.
                let access = unsafe { exit.Anonymous.MemoryAccess };
                if synic::is_call(&access) {
                    return handled(synic::refuse_address(&self.partition, self.index, &exit.VpContext));
                }
                if self.is_filled_in(exit.VpContext.Rip, &access) {
                    return WhpExit::Handled;
                }
                // SAFETY: as with a port.
                let result = unsafe {
                    (api.WHvEmulatorTryMmioEmulation)(
                        self.emulator,
                        context,
                        &exit.VpContext,
                        &access,
                        &mut status,
                    )
                };
                touched = Some(access);
                ("a memory access", result)
            }
            WHvRunVpExitReasonX64ApicEoi => {
                // SAFETY: this exit reason goes with the EOI member.
                let vector = unsafe { exit.Anonymous.ApicEoi.InterruptVector };
                self.irq.end_of_interrupt(vector);
                return WhpExit::Handled;
            }
            WHvRunVpExitReasonX64MsrAccess => {
                // SAFETY: this exit reason goes with the MSR member.
                let access = unsafe { exit.Anonymous.MsrAccess };
                return handled(self.access_msr(&exit.VpContext, &access));
            }
            WHvRunVpExitReasonHypercall => {
                // SAFETY: this exit reason goes with the hypercall member.
                let call = unsafe { exit.Anonymous.Hypercall };
                let vmbus = self.vmbus.as_deref();
                return handled(synic::answer(&self.partition, self.index, vmbus, &exit.VpContext, &call));
            }
            WHvRunVpExitReasonSynicSintDeliverable => {
                // SAFETY: this exit reason goes with the SINT member.
                let sints = unsafe { exit.Anonymous.SynicSintDeliverable.DeliverableSints };
                if let Some(vmbus) = &self.vmbus {
                    synic::room_for_messages(vmbus.as_ref(), self.index, sints);
                }
                return WhpExit::Handled;
            }
            WHvRunVpExitReasonNone => return WhpExit::Handled,
            WHvRunVpExitReasonCanceled => return WhpExit::Cancelled,
            WHvRunVpExitReasonX64Halt => return WhpExit::Halted,
            WHvRunVpExitReasonUnrecoverableException => {
                return WhpExit::TripleFault(format!(
                    "processor {} triple fault RIP=0x{:x}",
                    self.index, exit.VpContext.Rip
                ));
            }
            other => {
                return WhpExit::Fatal(format!(
                    "processor {} exit {other} is not handled, RIP=0x{:x}",
                    self.index, exit.VpContext.Rip
                ));
            }
        };
        if let Some(panic) = self.panicked.take() {
            resume_unwind(panic);
        }
        // SAFETY: every bit pattern is a valid number.
        let status = unsafe { status.AsUINT32 };
        // Bit 0 says that it worked. The others say what didn't.
        if result < 0 || status & 1 == 0 {
            if touched.is_some_and(|access| self.may_try_again(exit.VpContext.Rip, &access)) {
                return WhpExit::Handled;
            }
            return WhpExit::Fatal(format!(
                "processor {} could not carry out {what} at RIP=0x{:x} (0x{result:08x}, status 0x{status:x}){}",
                self.index,
                exit.VpContext.Rip,
                touched.as_ref().map_or(String::new(), said_of)
            ));
        }
        WhpExit::Handled
    }

    /// Whether the processor is in a guest that this guest runs.
    ///
    /// Ports and a device's memory are there for one on AMD, where the tests see that it works. Intel's wasn't tried.
    fn is_in_an_inner_guest(&self) -> Result<bool, VmmError> {
        /// `WHvX64RegisterNestedGuestState`, which the bindings don't have, and NestedGuestMode in it.
        const NESTED_GUEST_STATE: WHV_REGISTER_NAME = 0x5050;
        const NESTED_GUEST_MODE: u64 = 1 << 1;
        let [state] = self.partition.registers(self.index, &[NESTED_GUEST_STATE])?;
        // SAFETY: every bit pattern is a valid number.
        Ok(unsafe { state.Reg64 } & NESTED_GUEST_MODE != 0)
    }

    /// Whether the guest finds memory now where there was none, and can carry out the instruction itself. One may touch
    /// several such places, and stops at each of them.
    fn is_filled_in(&self, rip: u64, access: &WHV_MEMORY_ACCESS_CONTEXT) -> bool {
        let Some(lost) = self.partition.lost_memory.get().and_then(Weak::upgrade) else { return false };
        // Only so many tries at one place, see [`MOST_TIMES`].
        !is_execute(access) && lost.fill_in(access.Gpa) && self.times_at(rip, access.Gpa) <= MOST_TIMES
    }

    /// The same where the memory should still be, once it's clear that the instruction can't be carried out here.
    fn may_try_again(&self, rip: u64, access: &WHV_MEMORY_ACCESS_CONTEXT) -> bool {
        let Some(lost) = self.partition.lost_memory.get().and_then(Weak::upgrade) else { return false };
        if is_execute(access) {
            return false;
        }
        let Some(wait) = lost.replace(access.Gpa) else { return false };
        if wait.is_zero() {
            // Something is there now, as in `is_filled_in`.
            return self.times_at(rip, access.Gpa) <= MOST_TIMES;
        }
        std::thread::sleep(wait);
        true
    }

    /// How often it was at that place with that instruction and found nothing, if there was never long between two times.
    fn times_at(&self, rip: u64, at: u64) -> u32 {
        const LONG: Duration = Duration::from_secs(1);
        let now = Instant::now();
        let last = self
            .found_nothing
            .get()
            .filter(|last| (last.rip, last.at) == (rip, at) && now - last.when < LONG);
        let times = last.map_or(1, |last| last.times + 1);
        self.found_nothing.set(Some(FoundNothing { rip, at, times, when: now }));
        times
    }

    /// Finish a RDMSR or WRMSR that Windows passed on, or answer it with a general protection fault.
    fn access_msr(
        &self,
        context: &WHV_VP_EXIT_CONTEXT,
        access: &WHV_X64_MSR_ACCESS_CONTEXT,
    ) -> Result<(), VmmError> {
        const GENERAL_PROTECTION: u32 = 13;
        // SAFETY: every bit pattern is a valid number.
        let is_write = unsafe { access.AccessInfo.AsUINT32 } & 1 != 0;
        let number = |value| WHV_REGISTER_VALUE { Reg64: value };
        let next = number(after(context));
        let (msr, amd) = (access.MsrNumber, host_is_amd());
        let written = access.Rdx << 32 | access.Rax & 0xffff_ffff;
        let is_crash = is_write.then(|| self.partition.crash.write(msr, written)).flatten();
        if let Some(Some(crash)) = &is_crash {
            let system = self.partition.registers(self.index, &[WHvRegisterGuestOsId]);
            // SAFETY: every bit pattern is a valid number.
            let system = system.map_or(0, |[value]| unsafe { value.Reg64 });
            eprintln!("guesthouse-vmm: {}", crash.of(system));
        }
        if is_crash.is_some() || is_write && msr::ignores_write(msr, amd) {
            return self.partition.set_registers(self.index, &[WHvX64RegisterRip], &[next]);
        }
        let value = self.partition.crash.read(msr).or_else(|| msr::read(msr, amd));
        if let (false, Some(value)) = (is_write, value) {
            let names = [WHvX64RegisterRax, WHvX64RegisterRdx, WHvX64RegisterRip];
            let values = [number(value & 0xffff_ffff), number(value >> 32), next];
            return self.partition.set_registers(self.index, &names, &values);
        }
        msr::report_missing(msr);
        // Windows refuses this fault without an error code, and leaves it out itself in real mode.
        raise(&self.partition, self.index, GENERAL_PROTECTION, true)
    }
}

fn is_execute(access: &WHV_MEMORY_ACCESS_CONTEXT) -> bool {
    const TYPE: u32 = 3;
    // SAFETY: every bit pattern is a valid number.
    let info = unsafe { access.AccessInfo.AsUINT32 };
    info & TYPE == WHvMemoryAccessExecute as u32
}

/// What the log says of a memory access that nobody could carry out.
fn said_of(access: &WHV_MEMORY_ACCESS_CONTEXT) -> String {
    let instruction = &access.InstructionBytes[..usize::from(access.InstructionByteCount).min(16)];
    let bytes: Vec<String> = instruction.iter().map(|byte| format!("{byte:02x}")).collect();
    // SAFETY: every bit pattern is a valid number.
    let info = unsafe { access.AccessInfo.AsUINT32 };
    format!(" to 0x{:x}, access 0x{info:x}, instruction {}", access.Gpa, bytes.join(" "))
}

/// Where the guest goes on after the instruction it left at. Behind the last address comes the first.
pub(super) fn after(context: &WHV_VP_EXIT_CONTEXT) -> u64 {
    // The low four bits are the length of the instruction.
    let next = context.Rip.wrapping_add(u64::from(context._bitfield & 0xf));
    if in_64_bit_mode(context) { next } else { next & 0xffff_ffff }
}

pub(super) fn in_64_bit_mode(context: &WHV_VP_EXIT_CONTEXT) -> bool {
    const LONG_MODE_ACTIVE: u16 = 1 << 4;
    const LONG: u16 = 1 << 13;
    // SAFETY: every bit pattern of both is a valid number.
    let (state, code) = unsafe { (context.ExecutionState.AsUINT16, context.Cs.Anonymous.Attributes) };
    state & LONG_MODE_ACTIVE != 0 && code & LONG != 0
}

/// Give a processor that has left the guest a fault at the instruction it left at.
pub(super) fn raise(
    partition: &WhpPartition,
    index: u32,
    fault: u32,
    with_error_code: bool,
) -> Result<(), VmmError> {
    const PENDING: u32 = 1;
    let event = WHV_REGISTER_VALUE {
        ExceptionEvent: WHV_X64_PENDING_EXCEPTION_EVENT {
            Anonymous: WHV_X64_PENDING_EXCEPTION_EVENT_0 {
                _bitfield: PENDING | u32::from(with_error_code) << 8 | fault << 16,
                ..Default::default()
            },
        },
    };
    partition.set_registers(index, &[WHvRegisterPendingEvent], &[event])
}

impl Drop for WhpVcpu {
    fn drop(&mut self) {
        // SAFETY: both are ours, and nothing runs the processor any more.
        unsafe {
            (self.partition.api.WHvDeleteVirtualProcessor)(self.partition.handle, self.index);
            (self.partition.api.WHvEmulatorDestroyEmulator)(self.emulator);
        }
    }
}

/// # Safety
/// `context` must be the pointer [`WhpVcpu::run`] passed to the emulator, during that call.
unsafe fn vcpu<'a>(context: *const c_void) -> &'a WhpVcpu {
    // SAFETY: by this function's contract.
    unsafe { &*context.cast::<WhpVcpu>() }
}

/// Call a device, and keep its panic from reaching the emulator, where it would end the whole program.
fn with_device(vcpu: &WhpVcpu, access: impl FnOnce()) -> HRESULT {
    match catch_unwind(AssertUnwindSafe(access)) {
        Ok(()) => S_OK,
        Err(panic) => {
            vcpu.panicked.set(Some(panic));
            E_FAIL
        }
    }
}

unsafe extern "system" fn on_port(
    context: *const c_void,
    access: *mut WHV_EMULATOR_IO_ACCESS_INFO,
) -> HRESULT {
    // SAFETY: the emulator passes our context back, and an access that is its own.
    let (vcpu, access) = unsafe { (vcpu(context), &mut *access) };
    let size = usize::from(access.AccessSize);
    if !matches!(size, 1 | 2 | 4) {
        return E_INVALIDARG;
    }
    with_device(vcpu, || {
        let mut data = access.Data.to_le_bytes();
        if access.Direction == 0 {
            data = [0; 4];
            vcpu.pio.dispatch_in(access.Port, &mut data[..size]);
            access.Data = u32::from_le_bytes(data);
        } else {
            vcpu.pio.dispatch_out(access.Port, &data[..size]);
        }
    })
}

unsafe extern "system" fn on_memory(
    context: *const c_void,
    access: *mut WHV_EMULATOR_MEMORY_ACCESS_INFO,
) -> HRESULT {
    // SAFETY: the emulator passes our context back, and an access that is its own.
    let (vcpu, access) = unsafe { (vcpu(context), &mut *access) };
    let size = usize::from(access.AccessSize);
    if !(1..=8).contains(&size) {
        return E_INVALIDARG;
    }
    // A string instruction has one end in memory, which the emulator reaches through here as well: RAM, or what
    // a device has mapped.
    let mapped = &vcpu.partition.mappings;
    with_device(vcpu, || {
        if access.Direction == 0 {
            let mut data = [0; 8];
            match vcpu.mmio.read(access.GpaAddress, size) {
                Some(value) => data = value.to_le_bytes(),
                None if vcpu.mem.read_bytes(access.GpaAddress, &mut data[..size]).is_some() => {}
                None if mapped.read(access.GpaAddress, &mut data[..size]) => {}
                // The memory of a program on the graphics card. A guest gets here with an instruction that would also
                // write, where it may only read. If it read anything else, it would try again without end.
                None if read_as_guest(&vcpu.partition, vcpu.index, access.GpaAddress, &mut data[..size]) => {}
                None => data = [0xff; 8],
            }
            access.Data[..size].copy_from_slice(&data[..size]);
        } else {
            let mut data = [0; 8];
            data[..size].copy_from_slice(&access.Data[..size]);
            // Where nobody is, not even RAM, a PC drops the write.
            let _ = vcpu.mmio.write(access.GpaAddress, size, u64::from_le_bytes(data))
                || vcpu.mem.write_bytes(access.GpaAddress, &data[..size]).is_some()
                || mapped.write(access.GpaAddress, &data[..size]);
        }
    })
}

unsafe extern "system" fn on_get_registers(
    context: *const c_void,
    names: *const WHV_REGISTER_NAME,
    count: u32,
    values: *mut WHV_REGISTER_VALUE,
) -> HRESULT {
    // SAFETY: the emulator passes our context back, and arrays of `count` entries.
    unsafe {
        let vcpu = vcpu(context);
        let p = &vcpu.partition;
        (p.api.WHvGetVirtualProcessorRegisters)(p.handle, vcpu.index, names, count, values)
    }
}

unsafe extern "system" fn on_set_registers(
    context: *const c_void,
    names: *const WHV_REGISTER_NAME,
    count: u32,
    values: *const WHV_REGISTER_VALUE,
) -> HRESULT {
    // SAFETY: the emulator passes our context back, and arrays of `count` entries.
    unsafe {
        let vcpu = vcpu(context);
        let p = &vcpu.partition;
        (p.api.WHvSetVirtualProcessorRegisters)(p.handle, vcpu.index, names, count, values)
    }
}

unsafe extern "system" fn on_translate(
    context: *const c_void,
    gva: u64,
    flags: WHV_TRANSLATE_GVA_FLAGS,
    code: *mut WHV_TRANSLATE_GVA_RESULT_CODE,
    gpa: *mut u64,
) -> HRESULT {
    if code.is_null() || gpa.is_null() {
        return E_FAIL;
    }
    let mut translated = WHV_TRANSLATE_GVA_RESULT::default();
    // SAFETY: the emulator passes our context back, and places of its own for both answers.
    unsafe {
        let vcpu = vcpu(context);
        let p = &vcpu.partition;
        let mut translate =
            || (p.api.WHvTranslateGva)(p.handle, vcpu.index, gva, flags, &mut translated, gpa);
        let mut result = translate();
        // It fails where page tables are in RAM that the guest doesn't have yet, and doesn't say where that is.
        // Another processor may have been given that by now, so this tries again in any case.
        if result < 0 {
            if let Err(err) = p.mappings.give_all(p) {
                eprintln!("guesthouse-vmm: a guest can't have the rest of its RAM: {err}");
            }
            result = translate();
        }
        *code = translated.ResultCode;
        result
    }
}
