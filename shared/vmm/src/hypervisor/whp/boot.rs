// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The registers that firmware starts with, and a kernel when no firmware ran before it.

use windows_sys::Win32::System::Hypervisor::*;

use super::partition::WhpPartition;
use crate::arch::x86_64::DirectLinuxBootInfo;
use crate::error::VmmError;

/// Put processor 0 where a PC starts, 16 bytes below 4 GiB. Windows has it below 1 MiB, where only a BIOS has
/// a copy of itself.
pub fn enter_firmware(partition: &WhpPartition) -> Result<(), VmmError> {
    let [mut code] = partition.registers(0, &[WHvX64RegisterCs])?;
    code.Segment.Base = 0xffff_0000;
    partition.set_registers(0, &[WHvX64RegisterCs], &[code])
}

/// Put processor 0 at the 64-bit entry of a kernel that was loaded for a direct boot, with interrupts off.
/// The same state as `linux_long_mode_vcpu_state` gives it on KVM.
pub fn enter_linux(partition: &WhpPartition, info: &DirectLinuxBootInfo) -> Result<(), VmmError> {
    /// Null, one unused, code, data: up to the end of selector 0x18.
    const GDT_LIMIT: u16 = 0x1f;
    const CODE_64: u16 = 0xa09b;
    const DATA_32: u16 = 0xc093;
    let number = |value| WHV_REGISTER_VALUE { Reg64: value };
    let segment = |selector, attributes| WHV_REGISTER_VALUE {
        Segment: WHV_X64_SEGMENT_REGISTER {
            Base: 0,
            Limit: u32::MAX,
            Selector: selector,
            Anonymous: WHV_X64_SEGMENT_REGISTER_0 { Attributes: attributes },
        },
    };
    let data = segment(0x18, DATA_32);
    let gdt = WHV_REGISTER_VALUE {
        Table: WHV_X64_TABLE_REGISTER { Limit: GDT_LIMIT, Base: info.gdt_gpa, ..Default::default() },
    };
    partition.set_registers(
        0,
        &[
            WHvX64RegisterCr3,
            WHvX64RegisterCr4,
            WHvX64RegisterEfer,
            WHvX64RegisterCr0,
            WHvX64RegisterGdtr,
            WHvX64RegisterCs,
            WHvX64RegisterDs,
            WHvX64RegisterEs,
            WHvX64RegisterFs,
            WHvX64RegisterGs,
            WHvX64RegisterSs,
            WHvX64RegisterRip,
            WHvX64RegisterRsi,
            WHvX64RegisterRflags,
        ],
        &[
            number(info.page_table_gpa),
            number(1 << 5 | 1 << 9 | 1 << 10), // PAE, OSFXSR, OSXMMEXCPT
            number(1 << 8 | 1 << 10),          // LME, LMA
            number(1 << 31 | 1 << 4 | 1),      // PG, ET, PE
            gdt,
            segment(0x10, CODE_64),
            data,
            data,
            data,
            data,
            data,
            number(info.entry_rip),
            number(info.boot_params_gpa),
            number(2),
        ],
    )
}
