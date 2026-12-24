// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a guest finds out about its processors.
//!
//! Windows passes the PC's own features on, without those a guest can't have, but tells nothing of how the
//! processors belong together. Each would be a socket of its own, and a Windows guest uses one or two of
//! those. So they are the cores of one socket, with one thread each, as in `arch::x86_64::cpuid` for KVM.

use windows_sys::Win32::System::Hypervisor::*;

/// The Hyper-V features a guest gets, where the PC's Windows has them: the bits of
/// `WHV_SYNTHETIC_PROCESSOR_FEATURES`. Windows carries them out, and describes them in the leaves from
/// `0x4000_0000` on. Left out is what only a guest with VMs or virtual PCI devices of its own needs.
pub(super) const HYPERV_FEATURES: u64 = 1 // HypervisorPresent
    | 1 << 1 // Hv1
    | 1 << 2 // AccessVpRunTimeReg
    | 1 << 3 // AccessPartitionReferenceCounter
    | 1 << 4 // AccessSynicRegs
    | 1 << 5 // AccessSyntheticTimerRegs
    | 1 << 6 // AccessIntrCtrlRegs
    | 1 << 7 // AccessHypercallRegs
    | 1 << 8 // AccessVpIndex
    | 1 << 9 // AccessPartitionReferenceTsc
    | 1 << 10 // AccessGuestIdleReg, which Windows names to the guest in any case
    | 1 << 11 // AccessFrequencyRegs
    | 1 << 15 // EnableExtendedGvaRangesForFlushVirtualAddressList
    | 1 << 18 // FastHypercallOutput
    | 1 << 22 // DirectSyntheticTimers
    | 1 << 24 // ExtendedProcessorMasks
    | 1 << 25 // TbFlushHypercalls
    | 1 << 26 // SyntheticClusterIpi
    | 1 << 27 // NotifyLongSpinWait
    | 1 << 29; // SignalEvents

/// What Hyper-V has besides for a guest with VMs on Intel: EnlightenedVmcs and NestedDebugCtl. Windows
/// names both on AMD too, where there is nothing they could be of use for.
pub(super) const NESTED_ON_INTEL: u64 = 1 << 32 | 1 << 33;

/// Bits to replace in one leaf. The others stay as Windows has them.
#[derive(Copy, Clone, Default)]
struct Change {
    eax: (u32, u32),
    ebx: (u32, u32),
    ecx: (u32, u32),
    edx: (u32, u32),
}

const ALL: u32 = u32::MAX;

impl Change {
    fn of(self, function: u32, index: Option<u32>, vcpu: Option<u32>) -> WHV_X64_CPUID_RESULT2 {
        let flag = |set, flag| if set { flag } else { 0 };
        let pick = |half: fn((u32, u32)) -> u32| WHV_CPUID_OUTPUT {
            Eax: half(self.eax),
            Ebx: half(self.ebx),
            Ecx: half(self.ecx),
            Edx: half(self.edx),
        };
        WHV_X64_CPUID_RESULT2 {
            Function: function,
            Index: index.unwrap_or(0),
            VpIndex: vcpu.unwrap_or(0),
            Flags: flag(index.is_some(), WHvX64CpuidResult2FlagSubleafSpecific)
                | flag(vcpu.is_some(), WHvX64CpuidResult2FlagVpSpecific),
            Output: pick(|(value, _)| value),
            Mask: pick(|(_, mask)| mask),
        }
    }
}

/// How many bits of an APIC ID tell the cores of a socket apart.
fn id_bits(count: u32) -> u32 {
    u32::BITS - (count - 1).leading_zeros()
}

/// The leaves that make `count` processors the cores of one socket. AMD has some of its own for that, and
/// Windows stops at processors that contradict themselves.
pub(super) fn one_socket(count: u32, amd: bool) -> Vec<WHV_X64_CPUID_RESULT2> {
    let several = u32::from(count > 1);
    let mut leaves = vec![
        Change {
            ebx: (count.min(255) << 16, 0xff << 16),
            edx: (several << 28, 1 << 28), // HTT, more than one in this socket.
            ..Default::default()
        }
        .of(1, None, None),
    ];
    leaves.extend((0..count).flat_map(|vcpu| place_of(0xb, vcpu, count)));
    if !amd {
        // Intel's newer one, which a guest takes over the other.
        leaves.extend((0..count).flat_map(|vcpu| place_of(0x1f, vcpu, count)));
    }
    if amd {
        let nothing = Change { eax: (0, ALL), ebx: (0, ALL), ecx: (0, ALL), edx: (0, ALL) };
        // CmpLegacy, more than one core. And no TopologyExtensions, which would be the last two leaves.
        let extended = Change { ecx: (several << 1, 1 << 1 | 1 << 22), ..Default::default() };
        let cores =
            Change { ecx: (id_bits(count) << 12 | (count - 1).min(255), 0xf0ff), ..Default::default() };
        leaves.push(extended.of(0x8000_0001, None, None));
        leaves.push(cores.of(0x8000_0008, None, None));
        leaves.push(nothing.of(0x8000_001d, None, None));
        leaves.push(nothing.of(0x8000_001e, None, None));
    }
    leaves
}

/// The leaf with what a guest may do, and in it what Windows leaves to us: the registers for a crash, and with a VMBus
/// the one hypercall.
pub(super) fn may_say_more(vmbus: bool) -> WHV_X64_CPUID_RESULT2 {
    const POST_MESSAGES: u32 = 1 << 4;
    const CRASH_REGISTERS: u32 = 1 << 10;
    let messages = if vmbus { POST_MESSAGES } else { 0 };
    Change { ebx: (messages, messages), edx: (CRASH_REGISTERS, CRASH_REGISTERS), ..Default::default() }.of(
        0x4000_0003,
        None,
        None,
    )
}

/// The leaf with what Hyper-V does for a guest with VMs, without its hypercalls to flush what those have cached of
/// their memory. Windows names them there, but fails the calls of a partition like ours. OpenVMM found that. Without
/// them the guest has its processor do it.
pub(super) fn without_flushes_for_guests() -> WHV_X64_CPUID_RESULT2 {
    /// Has Windows answer such calls of the inner guests itself, which nobody has tried here.
    const FLUSH_FOR_INNER_GUESTS: u32 = 1 << 17;
    const FLUSH_ON_INTEL: u32 = 1 << 18;
    const FLUSH_ON_AMD: u32 = 1 << 22;
    let flushes = FLUSH_FOR_INNER_GUESTS | FLUSH_ON_INTEL | FLUSH_ON_AMD;
    Change { eax: (0, flushes), ..Default::default() }.of(0x4000_000a, None, None)
}

/// `leaf` in which processor `vcpu` finds its place among `count`.
fn place_of(leaf: u32, vcpu: u32, count: u32) -> [WHV_X64_CPUID_RESULT2; 3] {
    // For each level: how far to shift an APIC ID for the next one, how many processors, and its kind.
    [(0, 0, 1, 1), (1, id_bits(count), count, 2), (2, 0, 0, 0)].map(|(index, shift, inside, kind)| {
        let level =
            Change { eax: (shift, ALL), ebx: (inside, ALL), ecx: (kind << 8 | index, ALL), edx: (vcpu, ALL) };
        level.of(leaf, Some(index), Some(vcpu))
    })
}

/// Whether this PC's processor is one of those with AMD's leaves.
pub(crate) fn host_is_amd() -> bool {
    let leaf = std::arch::x86_64::__cpuid(0);
    let vendor = [leaf.ebx, leaf.edx, leaf.ecx].map(u32::to_le_bytes);
    matches!(vendor.as_flattened(), b"AuthenticAMD" | b"HygonGenuine")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::tests::{Vm, start_in_real_mode, vm};
    use super::super::{WhpExit, WhpVcpu};
    use super::*;
    use crate::pio::PioRouterBuilder;

    fn processor(vm: &Vm, index: u32) -> WhpVcpu {
        WhpVcpu::new(
            Arc::clone(&vm.partition),
            index,
            Arc::clone(&vm.irq),
            Arc::clone(&vm.mem),
            Arc::new(PioRouterBuilder::new().build().unwrap()),
            Arc::clone(&vm.mmio),
        )
        .unwrap()
    }

    /// Run `instruction` with these two registers, and return `eax`, `ebx`, `ecx` and `edx` after it.
    fn ask(vm: &Vm, vcpu: &mut WhpVcpu, index: u32, instruction: [u8; 2], eax: u32, ecx: u32) -> [u32; 4] {
        let mut code = instruction.to_vec();
        code.extend_from_slice(&[0xe6, 0x10]); // out 0x10, al
        vm.mem.write_bytes(super::super::tests::CODE, &code).unwrap();
        start_in_real_mode(&vm.partition, index, 0).unwrap();
        // All but the first wait for a start that nobody sends here, unless the third says otherwise.
        let names = [WHvX64RegisterRax, WHvX64RegisterRcx, WHvRegisterInternalActivityState];
        let values = [eax, ecx, 0].map(|value| WHV_REGISTER_VALUE { Reg64: u64::from(value) });
        vm.partition.set_registers(index, &names, &values).unwrap();
        assert_eq!(vcpu.run(), WhpExit::Handled);
        let names = [WHvX64RegisterRax, WHvX64RegisterRbx, WHvX64RegisterRcx, WHvX64RegisterRdx];
        // SAFETY: all four are plain numbers.
        vm.partition.registers(index, &names).unwrap().map(|value| unsafe { value.Reg64 } as u32)
    }

    const CPUID: [u8; 2] = [0x0f, 0xa2];
    const RDMSR: [u8; 2] = [0x0f, 0x32];

    #[test]
    fn a_guest_sees_the_cores_of_one_socket() {
        let Some(vm) = vm(6, &[]) else { return };
        let mut vcpus: Vec<_> = (0..6).map(|index| processor(&vm, index)).collect();
        vm.partition.describe_processors(false).unwrap();
        for index in [0, 1, 5, 0, 5] {
            if index == 0 {
                vm.partition.reset().unwrap(); // It changes nothing about this.
            }
            let vcpu = &mut vcpus[index as usize];
            let mut cpuid = |leaf, sub| ask(&vm, vcpu, index, CPUID, leaf, sub);
            let [_, ebx, _, edx] = cpuid(1, 0);
            assert_eq!((ebx >> 24, ebx >> 16 & 0xff, edx >> 28 & 1), (index, 6, 1));
            assert_eq!(cpuid(0xb, 0), [0, 1, 0x100, index]);
            assert_eq!(cpuid(0xb, 1), [3, 6, 0x201, index]);
            assert_eq!(cpuid(0xb, 2), [0, 0, 2, index]);
            if host_is_amd() {
                assert_eq!(cpuid(0x8000_0001, 0)[2] & (1 << 22 | 1 << 1), 1 << 1);
                assert_eq!(cpuid(0x8000_0008, 0)[2] & 0xf0ff, 0x3005);
                assert_eq!(cpuid(0x8000_001e, 0), [0; 4]);
            }
        }
    }

    #[test]
    fn a_guest_finds_hyper_v_and_the_speed_of_its_clocks() {
        let Some(vm) = vm(1, &[]) else { return };
        let vcpu = &mut processor(&vm, 0);
        let [_, ebx, ecx, edx] = ask(&vm, vcpu, 0, CPUID, 0x4000_0000, 0);
        assert_eq!([ebx, ecx, edx].map(u32::to_le_bytes).as_flattened(), b"Microsoft Hv");
        assert_eq!(ask(&vm, vcpu, 0, CPUID, 1, 0)[2] >> 31, 1, "a hypervisor is there");
        let features = ask(&vm, vcpu, 0, CPUID, 0x4000_0003, 0)[0];
        for (bit, what) in
            [(3, "synthetic timers"), (5, "hypercalls"), (9, "the reference TSC"), (11, "frequencies")]
        {
            assert_ne!(features & 1 << bit, 0, "{what} in 0x{features:x}");
        }
        // Windows leaves the guest's messages to us, so it hears of them only where we take them.
        const POST_MESSAGES: u32 = 1 << 4;
        const SIGNAL_EVENTS: u32 = 1 << 5;
        for (vmbus, expected) in [(false, SIGNAL_EVENTS), (true, POST_MESSAGES | SIGNAL_EVENTS)] {
            vm.partition.describe_processors(vmbus).unwrap();
            let [_, rights, _, features] = ask(&vm, vcpu, 0, CPUID, 0x4000_0003, 0);
            assert_eq!(rights & (POST_MESSAGES | SIGNAL_EVENTS), expected, "0x{rights:x}");
            assert_ne!(features & 1 << 10, 0, "the registers for a crash in 0x{features:x}");
        }
        for (msr, what) in [(0x4000_0022, "TSC"), (0x4000_0023, "local APIC")] {
            let [low, _, _, high] = ask(&vm, vcpu, 0, RDMSR, 0, msr);
            let hz = u64::from(high) << 32 | u64::from(low);
            assert!((1_000_000..20_000_000_000).contains(&hz), "{what} at {hz} Hz");
        }
    }

    /// More than a VMM's test can start on most PCs. An ID has eight bits in some leaves, and 255 is no processor's.
    #[test]
    fn the_leaves_of_many_processors_agree_with_each_other() {
        for count in [2, 64, 65, 128, 129, 255] {
            let leaves = one_socket(count, true);
            let of = |function, index, vcpu: Option<u32>| {
                let leaf = leaves.iter().find(|leaf| {
                    (leaf.Function, leaf.Index) == (function, index)
                        && vcpu.is_none_or(|vcpu| leaf.VpIndex == vcpu)
                });
                leaf.unwrap().Output
            };
            assert_eq!(of(1, 0, None).Ebx >> 16, count);
            let cores = of(0x8000_0008, 0, None).Ecx;
            let bits = cores >> 12;
            assert_eq!(cores & 0xff, count - 1);
            assert!(count <= 1 << bits && count > 1 << (bits - 1), "{count} in {bits} bits");
            for vcpu in 0..count {
                let [threads, socket] = [0, 1].map(|index| of(0xb, index, Some(vcpu)));
                assert_eq!((threads.Eax, threads.Ebx, threads.Edx), (0, 1, vcpu));
                assert_eq!((socket.Eax, socket.Ebx, socket.Edx), (bits, count, vcpu));
            }
        }
    }
}
