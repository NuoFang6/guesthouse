// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a guest finds of the processor's own virtualization, with the switch for it and without.

use super::super::cpuid::host_is_amd;
use super::*;

mod inner;

const EFER: u32 = 0xc000_0080;
const SVME: u32 = 1 << 12;
/// Only a processor with AMD's virtualization, or with Intel's, has these.
const AMDS: [u32; 2] = [0xc001_0114, 0xc001_0117]; // VM_CR, VM_HSAVE_PA
const INTELS: [u32; 2] = [0x480, 0x48b]; // IA32_VMX_BASIC, IA32_VMX_PROCBASED_CTLS2

struct Asked {
    vcpu: WhpVcpu,
    vm: Vm,
}

fn asked(nested: bool) -> Option<Asked> {
    let make = if nested { WhpPartition::new_nested } else { WhpPartition::new };
    let vm = vm_made_by(make, 1, &[])?;
    let mut pio = PioRouterBuilder::new();
    pio.register(0x10, 4, Arc::clone(&vm.ports) as Arc<dyn PioDevice>);
    let (irq, mem, mmio) = (Arc::clone(&vm.irq), Arc::clone(&vm.mem), Arc::clone(&vm.mmio));
    let pio = Arc::new(pio.build().unwrap());
    let vcpu = WhpVcpu::new(Arc::clone(&vm.partition), 0, irq, mem, pio, mmio).unwrap();
    vm.partition.describe_processors(false).unwrap();
    // Where a fault goes to in real mode: out 0x11, al.
    const HANDLER: u16 = 0x2000;
    vm.mem.write_bytes(HANDLER.into(), &[0xe6, 0x11]).unwrap();
    for vector in [6, 13] {
        vm.mem.write_bytes(vector * 4, &u32::from(HANDLER).to_le_bytes()).unwrap();
    }
    Some(Asked { vcpu, vm })
}

impl Asked {
    /// Run `instruction` with these registers. `eax` to `edx` after it, or `None` for a fault.
    fn run(&mut self, instruction: &[u8], [eax, ecx, edx]: [u32; 3]) -> Option<[u32; 4]> {
        let mut code = instruction.to_vec();
        code.extend_from_slice(&[0xe6, 0x10]); // out 0x10, al
        self.vm.mem.write_bytes(CODE, &code).unwrap();
        start_in_real_mode(&self.vm.partition, 0, 0).unwrap();
        let names = [WHvX64RegisterRax, WHvX64RegisterRcx, WHvX64RegisterRdx];
        let values = [eax, ecx, edx].map(|value| WHV_REGISTER_VALUE { Reg64: value.into() });
        self.vm.partition.set_registers(0, &names, &values).unwrap();
        let before = self.vm.ports.seen().len();
        while self.vm.ports.seen().len() == before {
            assert_eq!(self.vcpu.run(), WhpExit::Handled);
        }
        let names = [WHvX64RegisterRax, WHvX64RegisterRbx, WHvX64RegisterRcx, WHvX64RegisterRdx];
        // SAFETY: all four are plain numbers.
        let after =
            self.vm.partition.registers(0, &names).unwrap().map(|value| unsafe { value.Reg64 } as u32);
        (self.vm.ports.seen()[before].0 == 0).then_some(after)
    }

    fn cpuid(&mut self, leaf: u32) -> [u32; 4] {
        self.run(&[0x0f, 0xa2], [leaf, 0, 0]).unwrap()
    }

    fn read_msr(&mut self, msr: u32) -> Option<u64> {
        self.run(&[0x0f, 0x32], [0, msr, 0]).map(|after| u64::from(after[3]) << 32 | u64::from(after[0]))
    }

    fn write_msr(&mut self, msr: u32, value: u32) -> bool {
        self.run(&[0x0f, 0x30], [value, msr, 0]).is_some()
    }

    /// Whether it can turn Intel's virtualization on, by CR4.VMXE.
    fn can_turn_intels_on(&mut self) -> bool {
        self.run(&[0x0f, 0x22, 0xe0], [1 << 13, 0, 0]).is_some() // mov cr4, eax
    }

    /// Whether CPUID says that the processor has AMD's virtualization, and Intel's.
    fn has(&mut self) -> [bool; 2] {
        [self.cpuid(0x8000_0001)[2] & 1 << 2 != 0, self.cpuid(1)[2] & 1 << 5 != 0]
    }
}

#[test]
fn a_guest_without_the_switch_finds_no_virtualization() {
    let Some(mut guest) = asked(false) else { return };
    assert_eq!(guest.has(), [false, false]);
    assert_eq!(guest.cpuid(0x8000_000a), [0; 4]);
    let hyper_v = guest.cpuid(0x4000_0000)[0];
    assert!(hyper_v < 0x4000_000a || guest.cpuid(0x4000_000a)[0] == 0, "up to 0x{hyper_v:x}");
    // On AMD Windows has the two registers for every guest, but there is nothing in them.
    for msr in AMDS.into_iter().chain(INTELS) {
        let read = guest.read_msr(msr);
        println!("0x{msr:x}: {read:x?}");
        assert_eq!(read.unwrap_or(0), 0, "0x{msr:x}");
    }
    assert!(!guest.write_msr(EFER, SVME), "it could turn AMD's on");
    assert!(!guest.can_turn_intels_on());
}

#[test]
fn a_guest_with_the_switch_finds_that_of_its_processor() {
    if let Err(err) = WhpPartition::can_nest() {
        eprintln!("skipped: {err}");
        return;
    }
    let Some(mut guest) = asked(true) else { return };
    let amd = host_is_amd();
    assert_eq!(guest.has(), [amd, !amd]);
    assert_eq!(guest.can_turn_intels_on(), !amd);
    if amd {
        let [_, asids, _, features] = guest.cpuid(0x8000_000a);
        println!("{asids} address spaces, features 0x{features:x}");
        assert!(asids > 1 && features & 1 != 0, "nested paging");
        assert!(guest.write_msr(EFER, SVME));
        assert_eq!(guest.read_msr(EFER), Some(SVME.into()));
    }
    for (msrs, there) in [(AMDS, amd), (INTELS, !amd)] {
        for msr in msrs {
            assert_eq!(guest.read_msr(msr).is_some(), there, "0x{msr:x}");
        }
    }
    // Hyper-V may offer it help for its VMs, but not the calls that Windows would refuse.
    let help = guest.cpuid(0x4000_000a)[0];
    println!("Hyper-V's help: 0x{help:x}");
    assert_eq!(help & (1 << 17 | 1 << 18 | 1 << 22), 0);
    assert!(matches!(guest.vm.partition.can_have_vmbus(), Err(VmmError::Unsupported(_))));

    // It's off again after a reset, and still there to be turned on.
    guest.vm.partition.reset().unwrap();
    assert_eq!(guest.read_msr(EFER), Some(0));
    assert_eq!(guest.has(), [amd, !amd]);
}
