// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The I/O APIC, which turns a device's interrupt line into a message to a local APIC.
//!
//! KVM has one in the kernel. Windows has the local APICs only, and says when a guest is done with
//! a level-triggered interrupt. This is an 82093AA with 24 pins, as KVM's is.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::System::Hypervisor::*;

use crate::arch::x86_64::GSI_PIT;
use crate::error::VmmError;
use crate::traits::MmioDevice;

pub(super) const PINS: usize = 24;

const REG_ID: u8 = 0;
const REG_VERSION: u8 = 1;
const REG_ARBITRATION: u8 = 2;
const REG_TABLE: u8 = 0x10;
/// The last pin's number in bits 16 to 23, and the version.
const VERSION: u32 = ((PINS as u32 - 1) << 16) | 0x11;

const WAITING: u64 = 1 << 12;
/// A level-triggered interrupt was taken and the guest isn't done with it.
const IN_SERVICE: u64 = 1 << 14;
const LEVEL: u64 = 1 << 15;
const MASKED: u64 = 1 << 16;
const READ_ONLY: u64 = WAITING | IN_SERVICE;

#[derive(Copy, Clone)]
struct Pin {
    entry: u64,
    line: bool,
}

struct State {
    select: u8,
    id: u32,
    pins: [Pin; PINS],
}

impl State {
    const POWER_ON: Self = Self { select: 0, id: 0, pins: [Pin { entry: MASKED, line: false }; PINS] };

    fn reset(&mut self) {
        (self.select, self.id) = (0, 0);
        // The lines are the devices', and one that is still up doesn't rise again.
        self.pins.iter_mut().for_each(|pin| pin.entry = MASKED);
    }
}

/// Whether a pin follows its line's level. An NMI and an INIT go by its edge, whatever the entry says.
const fn is_level(entry: u64) -> bool {
    entry & LEVEL != 0 && !matches!((entry >> 8) & 0x7, 4 | 5)
}

type Deliver = Box<dyn Fn(&WHV_INTERRUPT_CONTROL) -> Result<(), VmmError> + Send + Sync>;
type TimerMasked = Box<dyn Fn(bool) + Send + Sync>;

pub(super) struct IoApic {
    state: Mutex<State>,
    deliver: Deliver,
    timer_masked: OnceLock<TimerMasked>,
    complaints: AtomicU32,
}

/// The message a redirection entry stands for.
fn message(entry: u64) -> Result<WHV_INTERRUPT_CONTROL, VmmError> {
    let kind = match (entry >> 8) & 0x7 {
        0 => WHvX64InterruptTypeFixed,
        1 => WHvX64InterruptTypeLowestPriority,
        4 => WHvX64InterruptTypeNmi,
        5 => WHvX64InterruptTypeInit,
        other => return Err(VmmError::unsupported(format!("I/O APIC delivery mode {other}"))),
    };
    let logical = (entry >> 11) & 1;
    let level = u64::from(is_level(entry));
    Ok(WHV_INTERRUPT_CONTROL {
        _bitfield: kind as u64 | logical << 8 | level << 12,
        Destination: (entry >> 56) as u32,
        Vector: (entry & 0xff) as u32,
    })
}

impl IoApic {
    pub(super) fn new(deliver: Deliver) -> Self {
        Self {
            state: Mutex::new(State::POWER_ON),
            deliver,
            timer_masked: OnceLock::new(),
            complaints: AtomicU32::new(0),
        }
    }

    /// Have the timer told when its pin is masked and when it no longer is. It is masked now. `tell` is called
    /// with the lock held, so it can't use a line.
    pub(super) fn tell_timer(&self, tell: TimerMasked) {
        let _ = self.timer_masked.set(tell);
    }

    /// Raise or lower what is wired to `pin`.
    pub(super) fn set_line(&self, pin: usize, level: bool) -> Result<(), VmmError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let pin = state
            .pins
            .get_mut(pin)
            .ok_or_else(|| VmmError::bad_argument(format!("the I/O APIC has no pin {pin}")))?;
        if is_level(pin.entry) {
            pin.line = level;
            return self.serve_level(pin);
        }
        // An edge on a masked pin is lost, on the real one too.
        if level && !pin.line && pin.entry & MASKED == 0 {
            // One that couldn't be sent has not come yet: its device may try again.
            (self.deliver)(&message(pin.entry)?)?;
        }
        pin.line = level;
        Ok(())
    }

    /// Send a level-triggered pin's interrupt if its line is up and the last one is over.
    fn serve_level(&self, pin: &mut Pin) -> Result<(), VmmError> {
        if pin.line && is_level(pin.entry) && pin.entry & (MASKED | IN_SERVICE) == 0 {
            (self.deliver)(&message(pin.entry)?)?;
            pin.entry |= IN_SERVICE;
        }
        Ok(())
    }

    /// A guest can set up a pin that nothing can be sent from. That is its own loss, and it can do so in a
    /// loop.
    fn complain(&self, pin: usize, err: &VmmError) {
        const ENOUGH: u32 = 16;
        if self.complaints.fetch_add(1, Ordering::Relaxed) < ENOUGH {
            eprintln!("guesthouse-vmm: I/O APIC pin {pin}: {err}");
        }
    }

    /// A processor is done with `vector`. A line that is still up interrupts again.
    pub(super) fn end_of_interrupt(&self, vector: u32) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for (index, pin) in state.pins.iter_mut().enumerate() {
            if pin.entry & IN_SERVICE != 0 && (pin.entry & 0xff) as u32 == vector {
                pin.entry &= !IN_SERVICE;
                if let Err(err) = self.serve_level(pin) {
                    self.complain(index, &err);
                }
            }
        }
    }
}

impl MmioDevice for IoApic {
    fn read(&self, offset: u64, _size: usize) -> u64 {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let value = match (offset, state.select) {
            (0x00, select) => u32::from(select),
            (0x10, REG_ID | REG_ARBITRATION) => state.id,
            (0x10, REG_VERSION) => VERSION,
            (0x10, select) => {
                let index = usize::from(select.wrapping_sub(REG_TABLE));
                match state.pins.get(index / 2) {
                    Some(pin) if index % 2 == 0 => pin.entry as u32,
                    Some(pin) => (pin.entry >> 32) as u32,
                    None => 0,
                }
            }
            _ => 0,
        };
        u64::from(value)
    }

    fn write(&self, offset: u64, _size: usize, value: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let select = state.select;
        match (offset, select) {
            (0x00, _) => state.select = value as u8,
            (0x10, REG_ID) => state.id = value as u32 & 0x0f00_0000,
            (0x10, _) => {
                let index = usize::from(select.wrapping_sub(REG_TABLE));
                let Some(pin) = state.pins.get_mut(index / 2) else { return };
                let half = value & 0xffff_ffff;
                let was_masked = pin.entry & MASKED != 0;
                if index % 2 == 1 {
                    pin.entry = half << 32 | pin.entry & 0xffff_ffff;
                } else {
                    let kept = pin.entry & (0xffff_ffff << 32 | READ_ONLY);
                    pin.entry = kept | half & 0x1_ffff & !READ_ONLY;
                }
                if !is_level(pin.entry) {
                    pin.entry &= !IN_SERVICE;
                }
                let masked = pin.entry & MASKED != 0;
                if let Err(err) = self.serve_level(pin) {
                    self.complain(index / 2, &err);
                }
                if index / 2 == GSI_PIT as usize
                    && masked != was_masked
                    && let Some(tell) = self.timer_masked.get()
                {
                    tell(masked);
                }
            }
            _ => {}
        }
    }

    fn reset(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.reset();
        if let Some(tell) = self.timer_masked.get() {
            tell(true);
        }
    }

    fn name(&self) -> &'static str {
        "ioapic"
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    type Sent = Arc<Mutex<Vec<(u64, u32, u32)>>>;

    fn ioapic() -> (IoApic, Sent) {
        let sent = Sent::default();
        let into = Arc::clone(&sent);
        let deliver = move |c: &WHV_INTERRUPT_CONTROL| {
            into.lock().unwrap().push((c._bitfield, c.Destination, c.Vector));
            Ok(())
        };
        (IoApic::new(Box::new(deliver)), sent)
    }

    fn write(apic: &IoApic, register: u8, value: u32) {
        MmioDevice::write(apic, 0x00, 4, u64::from(register));
        MmioDevice::write(apic, 0x10, 4, u64::from(value));
    }

    fn read(apic: &IoApic, register: u8) -> u32 {
        MmioDevice::write(apic, 0x00, 4, u64::from(register));
        MmioDevice::read(apic, 0x10, 4) as u32
    }

    fn count(sent: &Sent) -> usize {
        sent.lock().unwrap().len()
    }

    #[test]
    fn an_edge_is_sent_once_and_lost_while_masked() {
        let (apic, sent) = ioapic();
        apic.set_line(4, true).unwrap();
        apic.set_line(4, false).unwrap();
        assert_eq!(count(&sent), 0, "every pin starts masked");
        write(&apic, 0x19, 0x0300_0000);
        write(&apic, 0x18, 0x0941); // Lowest priority, logical, edge, vector 0x41.
        assert_eq!(count(&sent), 0, "the edge from before is gone");
        apic.set_line(4, true).unwrap();
        apic.set_line(4, true).unwrap();
        assert_eq!(*sent.lock().unwrap(), [(0x101, 3, 0x41)]);
        apic.set_line(4, false).unwrap();
        apic.set_line(4, true).unwrap();
        assert_eq!(count(&sent), 2);
    }

    #[test]
    fn a_level_comes_again_until_its_line_is_down() {
        let (apic, sent) = ioapic();
        apic.set_line(16, true).unwrap();
        write(&apic, 0x30, 0x8050);
        assert_eq!(*sent.lock().unwrap(), [(0x1000, 0, 0x50)], "unmasked with its line up");
        assert_eq!(read(&apic, 0x30), 0xc050, "taken, and not done with");
        apic.set_line(16, false).unwrap();
        apic.set_line(16, true).unwrap();
        assert_eq!(count(&sent), 1, "not while the last one is in service");
        apic.end_of_interrupt(0x51);
        assert_eq!(count(&sent), 1, "another vector");
        apic.end_of_interrupt(0x50);
        assert_eq!(count(&sent), 2);
        apic.set_line(16, false).unwrap();
        apic.end_of_interrupt(0x50);
        assert_eq!(count(&sent), 2);
        assert_eq!(read(&apic, 0x30), 0x8050);
    }

    #[test]
    fn a_guest_finds_the_registers_of_an_82093aa() {
        let (apic, _) = ioapic();
        assert_eq!(read(&apic, REG_VERSION), 0x0017_0011);
        write(&apic, REG_ID, 0xffff_ffff);
        assert_eq!(read(&apic, REG_ID), 0x0f00_0000);
        write(&apic, 0x3e, 0xffff_ffff); // The last pin, masked. It can't write what is read-only.
        assert_eq!(read(&apic, 0x3e), 0x0001_afff);
        write(&apic, 0x40, 0x1234); // There is no pin 24.
        assert_eq!(read(&apic, 0x40), 0);
        assert!(apic.set_line(PINS, true).is_err());
        apic.reset();
        assert_eq!(read(&apic, 0x3e), 0x0001_0000);
        assert_eq!(read(&apic, REG_ID), 0);
    }

    #[test]
    fn an_interrupt_that_could_not_be_sent_is_not_taken_for_sent() {
        let (apic, sent) = ioapic();
        write(&apic, 0x30, 0x8250); // SMI, which Windows has no way to send.
        assert!(apic.set_line(16, true).is_err());
        write(&apic, 0x30, 0x8050);
        assert_eq!(count(&sent), 1);
        // Set up wrong while in service, it stays quiet until that is put right.
        write(&apic, 0x30, 0x8250);
        apic.end_of_interrupt(0x50);
        assert_eq!(count(&sent), 1);
        write(&apic, 0x30, 0x8050);
        assert_eq!(count(&sent), 2);
    }

    #[test]
    fn an_edge_that_could_not_be_sent_can_be_tried_again() {
        let (apic, sent) = ioapic();
        write(&apic, 0x18, 0x0241);
        assert!(apic.set_line(4, true).is_err());
        write(&apic, 0x18, 0x0041);
        assert_eq!(count(&sent), 0);
        apic.set_line(4, true).unwrap();
        assert_eq!(count(&sent), 1);
    }

    #[test]
    fn an_nmi_goes_by_the_edge_whatever_its_entry_says() {
        let (apic, sent) = ioapic();
        write(&apic, 0x10, 0x8400);
        for _ in 0..2 {
            apic.set_line(0, true).unwrap();
            apic.set_line(0, false).unwrap();
        }
        assert_eq!(*sent.lock().unwrap(), [(4, 0, 0), (4, 0, 0)]);
        assert_eq!(read(&apic, 0x10), 0x8400, "nobody will say that it is done");
    }

    #[test]
    fn the_timer_is_told_when_its_pin_is_masked() {
        let (apic, _) = ioapic();
        let told = Arc::new(Mutex::new(Vec::new()));
        let into = Arc::clone(&told);
        apic.tell_timer(Box::new(move |masked| into.lock().unwrap().push(masked)));
        write(&apic, 0x18, 0x30); // Another pin.
        write(&apic, 0x15, 0x0100_0000);
        assert!(told.lock().unwrap().is_empty());
        write(&apic, 0x14, 0x30);
        write(&apic, 0x14, 0x31);
        assert_eq!(*told.lock().unwrap(), [false]);
        write(&apic, 0x14, 0x1_0031);
        write(&apic, 0x14, 0x31);
        apic.reset();
        assert_eq!(*told.lock().unwrap(), [false, true, false, true]);
    }

    #[test]
    fn a_line_that_is_up_through_a_reset_interrupts_after_it() {
        let (apic, sent) = ioapic();
        write(&apic, 0x30, 0x8050);
        apic.set_line(16, true).unwrap();
        apic.reset();
        assert_eq!(count(&sent), 1);
        write(&apic, 0x30, 0x8050);
        assert_eq!(count(&sent), 2, "its device doesn't raise it again");
    }
}
