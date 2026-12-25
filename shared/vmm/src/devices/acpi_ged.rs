// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! ACPI Generic Event Device (`ACPI0013`) MMIO event-status controller
//! (`0x0909_0000`, GIC SPI 40) matching QEMU `hw/acpi/generic_event_device.c`.
//!
//! Platform events (such as virtual power button presses) latch bits into the
//! 32-bit `ESEL` status register at offset `+0x00` and raise [`INTID_ACPI_GED`].
//! The guest ACPI `_EVT` method reads `+0x00`, atomically draining pending bits
//! and deasserting the interrupt line.

use std::sync::{Arc, Mutex};

use crate::layout::INTID_ACPI_GED;
use crate::traits::{IrqSink, MmioDevice, PowerState};

/// Bit 0 in ACPI GED event status register (`ACPI0013` `_EVT`): power button pressed.
pub const ACPI_GED_EVT_PWRBTN: u32 = 1 << 0;

/// Bit 2 in ACPI GED event status register (`ACPI0013` `_EVT`): AC/battery power status changed.
pub const ACPI_GED_EVT_POWER_STATUS: u32 = 1 << 2;

/// Bit 3 in ACPI GED event status register (`ACPI0013` `_EVT`): battery presence changed.
pub const ACPI_GED_EVT_BATTERY_PRESENCE: u32 = 1 << 3;

/// MMIO offset of the 32-bit read-to-clear GED event selector register (`ESEL`).
const REG_EVT_SEL: u64 = 0x00;
/// MMIO offset of the 32-bit read-only AC online status register (`ACST`: `1` online, `0` offline).
const REG_ACST: u64 = 0x04;
/// MMIO offset of the 32-bit read-only ACPI `_BST` battery state bitmask (`BSTA`).
const REG_BSTA: u64 = 0x08;
/// MMIO offset of the 32-bit read-only remaining battery capacity in mWh (`BCAP`: `0..=10000`).
const REG_BCAP: u64 = 0x0C;
/// MMIO offset of the 32-bit read-only battery presence flag (`BPRE`: `1` present, `0` absent).
const REG_BPRE: u64 = 0x10;

fn normalize_power_state(mut state: PowerState) -> PowerState {
    state.battery_percent = state.battery_percent.min(100);
    if !state.battery_present {
        state.battery_percent = 100;
        state.charging = false;
        state.critical = false;
    }
    state
}

fn battery_status_bits(power: PowerState) -> u32 {
    if !power.battery_present {
        return 0;
    }
    let mut bits = 0u32;
    if !power.ac_online && !power.charging {
        bits |= 1 << 0;
    }
    if power.charging {
        bits |= 1 << 1;
    }
    if power.critical {
        bits |= 1 << 2;
    }
    bits
}

fn mask_read(val: u32, size: usize) -> u64 {
    let masked = match size {
        1 => val & 0xFF,
        2 => val & 0xFFFF,
        _ => val,
    };
    u64::from(masked)
}

struct AcpiGedState {
    sel: u32,
    irq_asserted: bool,
    power: PowerState,
}

/// ACPI Generic Event Device (`ACPI0013`) MMIO controller.
pub struct AcpiGed {
    irq_sink: Arc<dyn IrqSink>,
    state: Mutex<AcpiGedState>,
}

impl AcpiGed {
    /// Create a new ACPI GED controller wired to `irq_sink` on [`INTID_ACPI_GED`] (SPI 40).
    pub fn new(irq_sink: Arc<dyn IrqSink>) -> Self {
        Self {
            irq_sink,
            state: Mutex::new(AcpiGedState { sel: 0, irq_asserted: false, power: PowerState::default() }),
        }
    }

    fn trigger_event_locked(&self, st: &mut AcpiGedState, mask: u32) {
        if mask == 0 {
            return;
        }
        st.sel |= mask;
        if st.irq_asserted {
            let _ = self.irq_sink.set_spi(INTID_ACPI_GED, false);
        }
        let _ = self.irq_sink.set_spi(INTID_ACPI_GED, true);
        st.irq_asserted = true;
    }

    /// Atomically OR `mask` into the pending GED event bitmask and assert [`INTID_ACPI_GED`].
    ///
    /// If the interrupt line is already asserted (e.g. a repeated press before the guest
    /// serviced the prior event), the line is briefly lowered before re-asserting so
    /// edge-triggered ARM GICv3 handlers observe a fresh rising edge while level-triggered
    /// handlers remain asserted until `_EVT` reads offset `0x00`.
    pub fn trigger_event(&self, mask: u32) {
        if mask == 0 {
            return;
        }
        let mut st = self.state.lock().unwrap();
        self.trigger_event_locked(&mut st, mask);
    }

    /// Trigger the ACPI power button event ([`ACPI_GED_EVT_PWRBTN`]).
    pub fn trigger_powerdown(&self) {
        self.trigger_event(ACPI_GED_EVT_PWRBTN);
    }

    /// Return the currently latched, unread GED event bitmask without clearing it.
    pub fn pending_events(&self) -> u32 {
        self.state.lock().unwrap().sel
    }

    /// Return the current normalized virtual AC/battery power state.
    pub fn power_state(&self) -> PowerState {
        self.state.lock().unwrap().power
    }

    /// Update the virtual AC/battery power state, raising [`ACPI_GED_EVT_POWER_STATUS`] (and
    /// [`ACPI_GED_EVT_BATTERY_PRESENCE`] if `battery_present` changed) only if the normalized
    /// state changed.
    pub fn set_power_state(&self, state: PowerState) -> PowerState {
        let next = normalize_power_state(state);
        let mut st = self.state.lock().unwrap();
        if st.power != next {
            let mut mask = ACPI_GED_EVT_POWER_STATUS;
            if st.power.battery_present != next.battery_present {
                mask |= ACPI_GED_EVT_BATTERY_PRESENCE;
            }
            st.power = next;
            self.trigger_event_locked(&mut st, mask);
        }
        next
    }
}

impl MmioDevice for AcpiGed {
    fn read(&self, offset: u64, size: usize) -> u64 {
        let mut st = self.state.lock().unwrap();
        let val = match offset {
            REG_EVT_SEL => {
                let prev = std::mem::replace(&mut st.sel, 0);
                if st.irq_asserted {
                    st.irq_asserted = false;
                    let _ = self.irq_sink.set_spi(INTID_ACPI_GED, false);
                }
                prev
            }
            REG_ACST => u32::from(st.power.ac_online),
            REG_BSTA => battery_status_bits(st.power),
            REG_BCAP => u32::from(st.power.battery_percent) * 100,
            REG_BPRE => u32::from(st.power.battery_present),
            _ => return 0,
        };
        mask_read(val, size)
    }

    fn write(&self, _offset: u64, _size: usize, _value: u64) {
        // GED event status register is read-to-clear only; guest writes are ignored.
    }

    fn reset(&self) {
        // Reading the selector drains it and lowers the line.
        let _ = self.read(REG_EVT_SEL, 4);
    }

    fn name(&self) -> &'static str {
        "acpi-ged"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::{FakeIrqSink, IrqEvent};

    #[test]
    fn powerdown_asserts_spi40_and_mmio_read_atomically_clears_and_deasserts() {
        let irq = Arc::new(FakeIrqSink::new());
        let ged = AcpiGed::new(irq.clone());

        assert_eq!(ged.name(), "acpi-ged");
        assert_eq!(ged.pending_events(), 0);
        assert!(irq.take_events().is_empty());

        // Reading when idle returns 0 and emits no spurious IRQ transitions.
        assert_eq!(ged.read(0x00, 4), 0);
        assert!(irq.take_events().is_empty());

        // Trigger power button -> latches bit 0 and asserts SPI 40.
        ged.trigger_powerdown();
        assert_eq!(ged.pending_events(), ACPI_GED_EVT_PWRBTN);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: true }]);

        // Reads at power-status/unused offsets and writes do not disturb latched events or IRQ state.
        assert_eq!(ged.read(0x04, 4), 1);
        assert_eq!(ged.read(0x14, 4), 0);
        ged.write(0x00, 4, 0xDEAD_BEEF);
        assert_eq!(ged.pending_events(), ACPI_GED_EVT_PWRBTN);
        assert!(irq.take_events().is_empty());

        // 4-byte MMIO read at offset 0x00 atomically returns bitmask, clears pending, lowers SPI 40.
        assert_eq!(ged.read(0x00, 4), u64::from(ACPI_GED_EVT_PWRBTN));
        assert_eq!(ged.pending_events(), 0);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: false }]);

        // Subsequent read returns 0 and does not emit redundant IRQ deassertions.
        assert_eq!(ged.read(0x00, 4), 0);
        assert!(irq.take_events().is_empty());
    }

    #[test]
    fn repeated_presses_and_coalesced_events_produce_fresh_rising_edges() {
        let irq = Arc::new(FakeIrqSink::new());
        let ged = AcpiGed::new(irq.clone());

        // Zero mask is a no-op.
        ged.trigger_event(0);
        assert_eq!(ged.pending_events(), 0);
        assert!(irq.take_events().is_empty());

        // First press raises SPI 40.
        ged.trigger_powerdown();
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: true }]);

        // Second event before guest reads coalesces bitmask and creates a fresh rising edge.
        let extra_evt: u32 = 1 << 4;
        ged.trigger_event(extra_evt);
        assert_eq!(ged.pending_events(), ACPI_GED_EVT_PWRBTN | extra_evt);
        assert_eq!(
            irq.take_events(),
            vec![
                IrqEvent::Spi { intid: INTID_ACPI_GED, level: false },
                IrqEvent::Spi { intid: INTID_ACPI_GED, level: true },
            ]
        );

        // Single read drains both coalesced bits and deasserts SPI 40.
        assert_eq!(ged.read(0x00, 4), u64::from(ACPI_GED_EVT_PWRBTN | extra_evt));
        assert_eq!(ged.pending_events(), 0);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: false }]);

        // A later press after servicing raises SPI 40 cleanly again.
        ged.trigger_powerdown();
        assert_eq!(ged.pending_events(), ACPI_GED_EVT_PWRBTN);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: true }]);
        assert_eq!(ged.read(0x00, 4), u64::from(ACPI_GED_EVT_PWRBTN));
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: false }]);
    }

    #[test]
    fn concurrent_triggers_and_reads_preserve_irq_and_event_atomicity() {
        let irq = Arc::new(FakeIrqSink::new());
        let ged = Arc::new(AcpiGed::new(irq.clone()));

        let mut handles = Vec::new();
        for bit in 0..8u32 {
            let g = Arc::clone(&ged);
            handles.push(std::thread::spawn(move || {
                g.trigger_event(1u32 << bit);
            }));
        }

        let mut observed = 0u32;
        for _ in 0..32 {
            observed |= ged.read(0x00, 4) as u32;
            std::thread::yield_now();
        }
        for h in handles {
            h.join().unwrap();
        }
        observed |= ged.read(0x00, 4) as u32;

        assert_eq!(observed, 0xFF, "every distinct triggered event bit must be observed");
        assert_eq!(ged.pending_events(), 0);
        let events = irq.take_events();
        assert!(!events.is_empty());
        assert_eq!(
            events.last(),
            Some(&IrqEvent::Spi { intid: INTID_ACPI_GED, level: false }),
            "SPI 40 must end deasserted after final drain"
        );
    }

    #[test]
    fn power_status_defaults_mmio_registers_and_irq_coalescing() {
        let irq = Arc::new(FakeIrqSink::new());
        let ged = AcpiGed::new(irq.clone());

        // Default desktop AC-only state: AC online, no battery present.
        assert_eq!(ged.power_state(), PowerState::default());
        assert_eq!(ged.read(0x04, 4), 1); // ACST
        assert_eq!(ged.read(0x08, 4), 0); // BSTA
        assert_eq!(ged.read(0x0C, 4), 10_000); // BCAP
        assert_eq!(ged.read(0x10, 4), 0); // BPRE
        assert!(irq.take_events().is_empty());

        // Updating to the same state (even with unnormalized fields) is a no-op with no IRQ.
        let same = ged.set_power_state(PowerState {
            ac_online: true,
            battery_present: false,
            battery_percent: 150,
            charging: true,
            critical: true,
        });
        assert_eq!(same, PowerState::default());
        assert_eq!(ged.pending_events(), 0);
        assert!(irq.take_events().is_empty());

        // Switch to battery discharging at 42%.
        let discharging = PowerState {
            ac_online: false,
            battery_present: true,
            battery_percent: 42,
            charging: false,
            critical: false,
        };
        assert_eq!(ged.set_power_state(discharging), discharging);
        assert_eq!(ged.power_state(), discharging);
        assert_eq!(ged.pending_events(), ACPI_GED_EVT_POWER_STATUS | ACPI_GED_EVT_BATTERY_PRESENCE);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: true }]);

        // MMIO offsets reflect discharging state and respect size masking.
        assert_eq!(ged.read(0x04, 4), 0); // ACST
        assert_eq!(ged.read(0x08, 4), 0x01); // BSTA: bit 0 discharging
        assert_eq!(ged.read(0x0C, 4), 4_200); // BCAP: 0x1068
        assert_eq!(ged.read(0x0C, 2), 4_200);
        assert_eq!(ged.read(0x0C, 1), 0x68);
        assert_eq!(ged.read(0x10, 4), 1); // BPRE
        // Reading power registers does not clear ESEL or drop the IRQ.
        assert_eq!(ged.pending_events(), ACPI_GED_EVT_POWER_STATUS | ACPI_GED_EVT_BATTERY_PRESENCE);
        assert!(irq.take_events().is_empty());

        // Drain ESEL.
        assert_eq!(ged.read(0x00, 4), u64::from(ACPI_GED_EVT_POWER_STATUS | ACPI_GED_EVT_BATTERY_PRESENCE));
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: false }]);

        // Re-applying identical state does not re-assert IRQ.
        assert_eq!(ged.set_power_state(discharging), discharging);
        assert_eq!(ged.pending_events(), 0);
        assert!(irq.take_events().is_empty());

        // Charging + critical sets bits 1 and 2 (and not bit 0); presence unchanged -> status bit only.
        let charging_crit = PowerState {
            ac_online: true,
            battery_present: true,
            battery_percent: 5,
            charging: true,
            critical: true,
        };
        assert_eq!(ged.set_power_state(charging_crit), charging_crit);
        assert_eq!(ged.pending_events(), ACPI_GED_EVT_POWER_STATUS);
        assert_eq!(ged.read(0x04, 4), 1);
        assert_eq!(ged.read(0x08, 4), 0x06);
        assert_eq!(ged.read(0x0C, 4), 500);
        assert_eq!(ged.read(0x10, 4), 1);
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: true }]);
        assert_eq!(ged.read(0x00, 4), u64::from(ACPI_GED_EVT_POWER_STATUS));
        assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_ACPI_GED, level: false }]);

        // Discharging + critical sets bits 0 and 2.
        let discharging_crit = PowerState {
            ac_online: false,
            battery_present: true,
            battery_percent: 3,
            charging: false,
            critical: true,
        };
        assert_eq!(ged.set_power_state(discharging_crit), discharging_crit);
        assert_eq!(ged.read(0x08, 4), 0x05);
        assert_eq!(ged.read(0x00, 4), u64::from(ACPI_GED_EVT_POWER_STATUS));
        let _ = irq.take_events();

        // Partial transition to absent battery normalizes battery_percent to 100 so a follow-up
        // AC-only default update does not emit a spurious status IRQ.
        let removed = PowerState {
            ac_online: true,
            battery_present: false,
            battery_percent: 42,
            charging: false,
            critical: false,
        };
        assert_eq!(ged.set_power_state(removed), PowerState::default());
        assert_eq!(ged.read(0x0C, 4), 10_000);
        assert_eq!(ged.read(0x00, 4), u64::from(ACPI_GED_EVT_POWER_STATUS | ACPI_GED_EVT_BATTERY_PRESENCE));
        let _ = irq.take_events();
        assert_eq!(ged.set_power_state(PowerState::default()), PowerState::default());
        assert_eq!(ged.pending_events(), 0);
        assert!(irq.take_events().is_empty());
    }
}
