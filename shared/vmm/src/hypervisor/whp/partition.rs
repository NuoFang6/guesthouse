// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One VM as Windows sees it, a partition.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, Weak};

use windows_sys::Win32::System::Hypervisor::*;
use windows_sys::core::BOOL;

use super::api::{Aligned, Api, api, check};
use super::cpuid::{
    HYPERV_FEATURES, NESTED_ON_INTEL, host_is_amd, may_say_more, one_socket, without_flushes_for_guests,
};
use super::crash::CrashRegisters;
use super::foreign::LostMemory;
use super::memory::Mappings;
use crate::error::VmmError;

/// In `WHV_EXTENDED_VM_EXITS`.
const X64_MSR_EXIT: u64 = 1 << 1;
/// Those that Windows carries out itself never get here.
const HYPERCALL_EXIT: u64 = 1 << 5;
/// The guest's signals to a connection Windows doesn't know, which are all of them. They come as hypercalls.
const UNKNOWN_SYNIC_CONNECTION: u64 = 1 << 10;
/// What a VMBus can't do without, under the names in Windows' own header.
const VMBUS_EXITS: [(u64, &str); 2] =
    [(HYPERCALL_EXIT, "HypercallExit"), (UNKNOWN_SYNIC_CONNECTION, "UnknownSynicConnection")];
/// In `WHV_X64_MSR_EXIT_BITMAP`.
const UNHANDLED_MSRS: u64 = 1;

/// Windows gives memory to only one partition of a process at a time, and says so with a bare number
/// when the second one's is mapped. This is the process's one place, taken for as long as it lives.
struct OnlyOne;

static TAKEN: AtomicBool = AtomicBool::new(false);

impl OnlyOne {
    fn take() -> Result<Self, VmmError> {
        if TAKEN.swap(true, Ordering::AcqRel) {
            return Err(VmmError::unsupported("a second VM in one process on Windows"));
        }
        Ok(Self)
    }
}

impl Drop for OnlyOne {
    fn drop(&mut self) {
        TAKEN.store(false, Ordering::Release);
    }
}

/// What this PC's Windows says of itself under `code`. `T` has to be what its header has for that.
fn capability<T: Copy + Default>(api: &Api, code: WHV_CAPABILITY_CODE) -> Result<T, VmmError> {
    let mut value = T::default();
    // SAFETY: the buffer is as long as said, and each `T` here is made of numbers, for which all bits will do.
    let result = unsafe {
        (api.WHvGetCapability)(code, (&raw mut value).cast(), size_of::<T>() as u32, std::ptr::null_mut())
    };
    check("WHvGetCapability", result)?;
    Ok(value)
}

/// Owned partition. Its processors and mappings hold a reference to it, so it goes last.
pub struct WhpPartition {
    pub(super) api: &'static Api,
    pub(super) handle: WHV_PARTITION_HANDLE,
    num_vcpus: u32,
    /// Whether the guest may run VMs of its own.
    nested: bool,
    /// What Windows hands on to us, in `WHV_EXTENDED_VM_EXITS`.
    exits: u64,
    /// For each processor, whether hypercalls were seen turned on since the last reset, see [`Self::has_hypercalls`].
    hypercalls: Vec<AtomicBool>,
    /// Where the guest says that its system has crashed.
    pub(super) crash: CrashRegisters,
    /// What the guest reaches of this process's memory.
    pub(super) mappings: Mappings,
    /// Told when the guest's time stops and when it goes on. It must not hold a reference to the partition.
    pub(super) time_stopped: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
    /// Asked when a processor gets to where nothing is.
    pub(super) lost_memory: OnceLock<Weak<dyn LostMemory>>,
    /// Given back after the partition is deleted.
    _only_one: OnlyOne,
}

impl WhpPartition {
    /// Whether this PC can run a partition, and if not, why.
    pub fn available() -> Result<(), VmmError> {
        let api = api()?;
        if capability::<BOOL>(api, WHvCapabilityCodeHypervisorPresent)? == 0 {
            return Err(VmmError::unsupported(
                "the Windows hypervisor is not running, virtualization may be off in the firmware",
            ));
        }
        Ok(())
    }

    /// Whether this PC's Windows lets a guest run VMs of its own, and if not, by which answer.
    ///
    /// Only the capability says so. On a processor or a Windows without it the property is an error that tells
    /// nobody why.
    pub fn can_nest() -> Result<(), VmmError> {
        /// NestedVirtSupport, in the second bank of `WHV_PROCESSOR_FEATURES_BANKS`.
        const NESTED_VIRT_SUPPORT: u64 = 1 << 6;
        let banks: Result<WHV_PROCESSOR_FEATURES_BANKS, _> =
            capability(api()?, WHvCapabilityCodeProcessorFeaturesBanks);
        let refused = |answer: String| {
            Err(VmmError::unsupported(format!(
                "a guest with virtual machines of its own on this PC, whose Windows Hypervisor Platform {answer}"
            )))
        };
        match banks {
            // SAFETY: every bit pattern is a valid number.
            Ok(banks) => match unsafe { banks.Anonymous.AsUINT64 } {
                [_, second] if second & NESTED_VIRT_SUPPORT != 0 => Ok(()),
                [_, second] => refused(format!("has no NestedVirtSupport (0x{second:x})")),
            },
            Err(err) => refused(format!("doesn't say whether it has NestedVirtSupport ({err})")),
        }
    }

    /// Those of [`HYPERV_FEATURES`] that this PC's Windows has, and for a guest with VMs what they use.
    fn hyperv_features(api: &Api, nested: bool) -> Result<WHV_SYNTHETIC_PROCESSOR_FEATURES_BANKS, VmmError> {
        let mut banks: WHV_SYNTHETIC_PROCESSOR_FEATURES_BANKS =
            capability(api, WHvCapabilityCodeSyntheticProcessorFeaturesBanks)?;
        // SAFETY: every bit pattern is a valid number.
        let [there] = unsafe { banks.Anonymous.AsUINT64 };
        let for_vms = if nested && !host_is_amd() { NESTED_ON_INTEL } else { 0 };
        banks.Anonymous.AsUINT64 = [there & (HYPERV_FEATURES | for_vms)];
        Ok(banks)
    }

    /// Create a partition for `num_vcpus` processors, each with a local APIC in the hypervisor.
    pub fn new(num_vcpus: u32) -> Result<Self, VmmError> {
        Self::available()?;
        Self::with_exits(num_vcpus, capability(api()?, WHvCapabilityCodeExtendedVmExits)?)
    }

    /// As [`Self::new`], for a guest that may run VMs of its own. It can't have a VMBus.
    pub fn new_nested(num_vcpus: u32) -> Result<Self, VmmError> {
        Self::available()?;
        Self::can_nest()?;
        // WHvSetupPartition fails with 0xc0350005 for this and an exit at every hypercall together.
        let offered: u64 = capability(api()?, WHvCapabilityCodeExtendedVmExits)?;
        Self::make(num_vcpus, offered & !HYPERCALL_EXIT, true)
    }

    /// `offered` is what this PC's Windows can hand on. A test may take away from that.
    pub(crate) fn with_exits(num_vcpus: u32, offered: u64) -> Result<Self, VmmError> {
        Self::make(num_vcpus, offered, false)
    }

    fn make(num_vcpus: u32, offered: u64, nested: bool) -> Result<Self, VmmError> {
        if num_vcpus == 0 {
            return Err(VmmError::bad_argument("a VM needs at least one processor"));
        }
        let api = api()?;
        // Registers and hypercalls that Windows doesn't know come to us, see `msr` and `synic`. Without a VMBus
        // a guest gets by with what Windows says to its calls.
        let wanted = VMBUS_EXITS.iter().fold(0, |all, (exit, _)| all | exit);
        let exits = X64_MSR_EXIT | wanted & offered;
        let only_one = OnlyOne::take()?;
        let mut handle: WHV_PARTITION_HANDLE = 0;
        // SAFETY: `handle` is a valid place for the new handle.
        check("WHvCreatePartition", unsafe { (api.WHvCreatePartition)(&mut handle) })?;
        // From here on dropping it deletes the partition.
        let partition = Self {
            api,
            handle,
            num_vcpus,
            nested,
            exits,
            hypercalls: (0..num_vcpus).map(|_| AtomicBool::new(false)).collect(),
            crash: CrashRegisters::default(),
            mappings: Mappings::default(),
            time_stopped: OnceLock::new(),
            lost_memory: OnceLock::new(),
            _only_one: only_one,
        };
        partition.set_property(WHvPartitionPropertyCodeProcessorCount, &num_vcpus)?;
        if nested {
            partition.set_property(WHvPartitionPropertyCodeNestedVirtualization, &BOOL::from(true))?;
        }
        partition.set_property(
            WHvPartitionPropertyCodeLocalApicEmulationMode,
            &WHvX64LocalApicEmulationModeX2Apic,
        )?;
        partition.set_property(WHvPartitionPropertyCodeExtendedVmExits, &exits)?;
        partition.set_property(WHvPartitionPropertyCodeX64MsrExitBitmap, &UNHANDLED_MSRS)?;
        partition.set_property(
            WHvPartitionPropertyCodeSyntheticProcessorFeaturesBanks,
            &Self::hyperv_features(api, nested)?,
        )?;
        // SAFETY: the handle is live, and its properties are set before this as Windows asks.
        check("WHvSetupPartition", unsafe { (api.WHvSetupPartition)(handle) })?;
        Ok(partition)
    }

    pub(super) fn is_nested(&self) -> bool {
        self.nested
    }

    /// Whether Windows hands on what the guest says to a VMBus, and if not, what it lacks.
    pub fn can_have_vmbus(&self) -> Result<(), VmmError> {
        if self.nested {
            return Err(VmmError::unsupported(
                "a VMBus in a guest with virtual machines of its own, as Windows Hypervisor Platform then keeps \
                 the guest's messages to itself",
            ));
        }
        let missing = VMBUS_EXITS.iter().filter(|(exit, _)| self.exits & exit == 0);
        let missing: Vec<_> = missing.map(|(_, name)| *name).collect();
        if missing.is_empty() {
            return Ok(());
        }
        Err(VmmError::unsupported(format!(
            "a VMBus on this version of Windows, whose Windows Hypervisor Platform has no {}",
            missing.join(" and no ")
        )))
    }

    /// Who puts something where a processor finds nothing. There is one at most.
    pub fn set_lost_memory(&self, who: Weak<dyn LostMemory>) {
        let _ = self.lost_memory.set(who);
    }

    #[inline]
    pub const fn num_vcpus(&self) -> u32 {
        self.num_vcpus
    }

    pub fn registers<const N: usize>(
        &self,
        index: u32,
        names: &[WHV_REGISTER_NAME; N],
    ) -> Result<[WHV_REGISTER_VALUE; N], VmmError> {
        let mut values = Aligned([WHV_REGISTER_VALUE::default(); N]);
        // SAFETY: both arrays hold the `N` entries said, and the values are aligned as Windows has them.
        let result = unsafe {
            (self.api.WHvGetVirtualProcessorRegisters)(
                self.handle,
                index,
                names.as_ptr(),
                N as u32,
                values.0.as_mut_ptr(),
            )
        };
        check("WHvGetVirtualProcessorRegisters", result)?;
        Ok(values.0)
    }

    pub fn set_registers<const N: usize>(
        &self,
        index: u32,
        names: &[WHV_REGISTER_NAME; N],
        values: &[WHV_REGISTER_VALUE; N],
    ) -> Result<(), VmmError> {
        let values = Aligned(*values);
        // SAFETY: both arrays hold the `N` entries said, and the values are aligned as Windows has them.
        let result = unsafe {
            (self.api.WHvSetVirtualProcessorRegisters)(
                self.handle,
                index,
                names.as_ptr(),
                N as u32,
                values.0.as_ptr(),
            )
        };
        check("WHvSetVirtualProcessorRegisters", result)
    }

    /// Whether the guest has turned hypercalls on. Processor `vp` has to have left the guest.
    ///
    /// Reading that from Windows makes each signal dearer, so it's read only until they are seen on, and then again
    /// after a reset. All processors share the register, so one that another starts anew finds them as they were.
    /// Whoever loads a saved state one day has to forget it too.
    ///
    /// Windows doesn't tell us when a guest turns them off: it takes the wish for an exit at that register, but
    /// carries the write out itself all the same. So a system that has made a call and then turns them off still gets
    /// answers, where a fault would be right. Its programs still can't make any.
    pub(super) fn has_hypercalls(&self, vp: u32) -> Result<bool, VmmError> {
        const ENABLED: u64 = 1;
        let seen = &self.hypercalls[vp as usize];
        if seen.load(Ordering::Relaxed) {
            return Ok(true);
        }
        // SAFETY: every bit pattern is a valid number.
        let on = unsafe { self.registers(vp, &[WHvX64RegisterHypercall])?[0].Reg64 } & ENABLED != 0;
        seen.store(on, Ordering::Relaxed);
        Ok(on)
    }

    /// Put every processor and the time back to their start. Memory, mappings and processors stay.
    pub(super) fn reset(&self) -> Result<(), VmmError> {
        // SAFETY: the partition is live.
        check("WHvResetPartition", unsafe { (self.api.WHvResetPartition)(self.handle) })?;
        self.hypercalls.iter().for_each(|seen| seen.store(false, Ordering::Relaxed));
        self.crash.reset();
        self.tell_time_stopped(false);
        Ok(())
    }

    pub(super) fn suspend_time(&self) -> Result<(), VmmError> {
        // SAFETY: the partition is live.
        check("WHvSuspendPartitionTime", unsafe { (self.api.WHvSuspendPartitionTime)(self.handle) })?;
        self.tell_time_stopped(true);
        Ok(())
    }

    pub(super) fn resume_time(&self) -> Result<(), VmmError> {
        // SAFETY: the partition is live.
        check("WHvResumePartitionTime", unsafe { (self.api.WHvResumePartitionTime)(self.handle) })?;
        self.tell_time_stopped(false);
        Ok(())
    }

    fn tell_time_stopped(&self, stopped: bool) {
        if let Some(tell) = self.time_stopped.get() {
            tell(stopped);
        }
    }

    /// The reference time, which Windows counts in units of 100 ns.
    pub(super) fn time_ns(&self) -> Result<u64, VmmError> {
        Ok(self.number(WHvPartitionPropertyCodeReferenceTime)?.saturating_mul(100))
    }

    /// A property that is a 64-bit number.
    pub(super) fn number(&self, code: WHV_PARTITION_PROPERTY_CODE) -> Result<u64, VmmError> {
        let mut number = 0u64;
        // SAFETY: the buffer is as long as said, and Windows writes no more than that.
        let result = unsafe {
            (self.api.WHvGetPartitionProperty)(
                self.handle,
                code,
                (&raw mut number).cast(),
                size_of::<u64>() as u32,
                std::ptr::null_mut(),
            )
        };
        check("WHvGetPartitionProperty", result)?;
        Ok(number)
    }

    /// Make the processors the cores of one socket. All of them have to be there: Windows refuses a list
    /// that names one it doesn't know, and a later list takes the place of the whole one before.
    ///
    /// With `vmbus` the guest also hears that it may post messages, which we take for it.
    pub(super) fn describe_processors(&self, vmbus: bool) -> Result<(), VmmError> {
        let mut leaves = one_socket(self.num_vcpus, host_is_amd());
        leaves.push(may_say_more(vmbus));
        leaves.extend(self.nested.then(without_flushes_for_guests));
        self.set_property_list(WHvPartitionPropertyCodeCpuidResultList2, &leaves)
    }

    fn set_property<T: Copy>(&self, code: WHV_PARTITION_PROPERTY_CODE, value: &T) -> Result<(), VmmError> {
        self.set_property_list(code, std::slice::from_ref(value))
    }

    fn set_property_list<T: Copy>(
        &self,
        code: WHV_PARTITION_PROPERTY_CODE,
        values: &[T],
    ) -> Result<(), VmmError> {
        // SAFETY: `values` are live plain values of the size said, and Windows only reads them.
        let result = unsafe {
            (self.api.WHvSetPartitionProperty)(
                self.handle,
                code,
                values.as_ptr().cast::<c_void>(),
                size_of_val(values) as u32,
            )
        };
        check("WHvSetPartitionProperty", result)
    }
}

impl Drop for WhpPartition {
    fn drop(&mut self) {
        // SAFETY: the handle is ours, and everything that uses it holds a reference to `self`.
        let _ = unsafe { (self.api.WHvDeletePartition)(self.handle) };
    }
}
