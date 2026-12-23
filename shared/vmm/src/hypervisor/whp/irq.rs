// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Interrupts into the hypervisor's local APICs, by message or by line.

use std::sync::Arc;

use windows_sys::Win32::System::Hypervisor::*;

use super::api::check;
use super::ioapic::{IoApic, PINS};
use super::partition::WhpPartition;
use crate::arch::x86_64::GSI_PIT;
use crate::error::VmmError;
use crate::hypervisor::{IrqChip, MsiMessage};
use crate::traits::MmioDevice;

/// Sends a guest's interrupts. The I/O APIC in it has to be on the memory router at its usual address.
pub struct WhpIrqChip {
    partition: Arc<WhpPartition>,
    io_apic: Arc<IoApic>,
}

impl WhpIrqChip {
    pub fn new(partition: Arc<WhpPartition>) -> Self {
        let to = Arc::clone(&partition);
        let io_apic = Arc::new(IoApic::new(Box::new(move |control| request(&to, control))));
        Self { partition, io_apic }
    }

    /// The I/O APIC's registers, for the guest to set its lines up with.
    pub fn io_apic(&self) -> Arc<dyn MmioDevice> {
        Arc::clone(&self.io_apic) as Arc<dyn MmioDevice>
    }

    /// See [`IoApic::tell_timer`].
    pub(super) fn tell_timer(&self, tell: Box<dyn Fn(bool) + Send + Sync>) {
        self.io_apic.tell_timer(tell);
    }

    /// A processor said that it is done with a level-triggered interrupt.
    pub(super) fn end_of_interrupt(&self, vector: u32) {
        self.io_apic.end_of_interrupt(vector);
    }
}

fn request(partition: &WhpPartition, control: &WHV_INTERRUPT_CONTROL) -> Result<(), VmmError> {
    // SAFETY: the partition is live, and `control` is a whole structure of the size said.
    let result = unsafe {
        (partition.api.WHvRequestInterrupt)(
            partition.handle,
            control,
            size_of::<WHV_INTERRUPT_CONTROL>() as u32,
        )
    };
    check("WHvRequestInterrupt", result)
}

/// Read an x86 MSI the way a local APIC does (Intel SDM volume 3, "Message Signalled Interrupts").
///
/// Address bits 11 to 5 hold bits 14 to 8 of the destination, for a VM with more than 255 processors.
pub(super) fn decode_msi(msg: MsiMessage) -> Result<WHV_INTERRUPT_CONTROL, VmmError> {
    if msg.address >> 20 != 0xfee {
        return Err(VmmError::bad_argument(format!("0x{:x} is no address for an MSI", msg.address)));
    }
    let logical = msg.address & (1 << 2) != 0;
    // The redirection hint: to one of those named, not to all.
    let to_one = logical && msg.address & (1 << 3) != 0;
    let kind = match (msg.data >> 8) & 0x7 {
        0 if to_one => WHvX64InterruptTypeLowestPriority,
        0 => WHvX64InterruptTypeFixed,
        1 => WHvX64InterruptTypeLowestPriority,
        4 => WHvX64InterruptTypeNmi,
        other => return Err(VmmError::unsupported(format!("MSI delivery mode {other}"))),
    };
    let level = msg.data & (1 << 15) != 0;
    let mode =
        if logical { WHvX64InterruptDestinationModeLogical } else { WHvX64InterruptDestinationModePhysical };
    let trigger = if level { WHvX64InterruptTriggerModeLevel } else { WHvX64InterruptTriggerModeEdge };
    let destination = ((msg.address >> 12) & 0xff) | (((msg.address >> 5) & 0x7f) << 8);
    Ok(WHV_INTERRUPT_CONTROL {
        // Type in bits 0 to 7, destination mode in 8 to 11, trigger mode in 12 to 15.
        _bitfield: kind as u64 | (mode as u64) << 8 | (trigger as u64) << 12,
        Destination: destination as u32,
        Vector: msg.data & 0xff,
    })
}

impl IrqChip for WhpIrqChip {
    /// Lines go to the pins the KVM backend routes them to: the timer's to pin 2, and nothing to it but that.
    fn set_irq_line(&self, irq: u32, level: bool) -> Result<(), VmmError> {
        match irq {
            0 => self.io_apic.set_line(GSI_PIT as usize, level),
            GSI_PIT => Ok(()),
            _ if (irq as usize) < PINS => self.io_apic.set_line(irq as usize, level),
            _ => Err(VmmError::bad_argument(format!("the I/O APIC has no pin {irq}"))),
        }
    }

    /// The line is down afterwards, also when the guest has set its pin to something that can't be sent.
    fn pulse_irq_line(&self, irq: u32) -> Result<(), VmmError> {
        let sent = self.set_irq_line(irq, true);
        self.set_irq_line(irq, false)?;
        sent
    }

    fn send_msi_message(&self, msg: MsiMessage) -> Result<(), VmmError> {
        request(&self.partition, &decode_msi(msg)?)
    }
}
