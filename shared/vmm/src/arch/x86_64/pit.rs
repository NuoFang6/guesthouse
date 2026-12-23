// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! PC system control port B and optional polled i8254 counters. Register the
//! speaker at 0x61. Register its companion at 0x40 only without KVM PIT2.
//! Channel 0 can interrupt as well, see [`PitSpeakerPort::with_interrupt`].

use std::sync::{Arc, Mutex, MutexGuard};

use crate::os::{counter_ticks_to_ns, host_counter_ticks};
use crate::pio::PioDevice;

mod interrupt;

use interrupt::{Line, Wiring};
pub use interrupt::{PitInterrupt, PitTick};

const PIT_HZ: u64 = 1_193_182;

fn ticks_at(ns: u64) -> u64 {
    (u128::from(ns) * u128::from(PIT_HZ) / 1_000_000_000) as u64
}

struct Channel {
    control: u8,
    reload: u64,
    start: u64,
    gate: bool,
    low_byte: Option<u8>,
    read_high: bool,
    latch: Option<u16>,
    status: Option<u8>,
    /// A whole count was written since the mode was.
    loaded: bool,
}

impl Channel {
    fn new(gate: bool) -> Self {
        Self {
            control: 0x36, // binary square wave, low then high
            reload: 65536,
            start: 0,
            gate,
            low_byte: None,
            read_high: false,
            latch: None,
            status: None,
            loaded: false,
        }
    }

    fn mode(&self) -> u8 {
        match (self.control >> 1) & 7 {
            6 => 2,
            7 => 3,
            mode => mode,
        }
    }

    fn elapsed(&self, now: u64) -> u64 {
        if self.gate { now.saturating_sub(self.start) } else { 0 }
    }

    fn output(&self, now: u64) -> bool {
        let elapsed = self.elapsed(now);
        match self.mode() {
            0 | 1 => elapsed >= self.reload,
            2 => elapsed % self.reload != self.reload - 1,
            3 => elapsed % self.reload < self.reload.div_ceil(2),
            _ => elapsed != self.reload, // strobe
        }
    }

    fn count(&self, now: u64) -> u16 {
        let elapsed = self.elapsed(now);
        match self.mode() {
            2 => (self.reload - elapsed % self.reload) as u16,
            3 => (self.reload - elapsed.wrapping_mul(2) % self.reload) as u16,
            _ => self.reload.wrapping_sub(elapsed) as u16,
        }
    }

    fn latch_count(&mut self, now: u64) {
        if self.latch.is_none() {
            self.latch = Some(self.count(now));
        }
    }

    fn read(&mut self, now: u64) -> u8 {
        if let Some(status) = self.status.take() {
            return status;
        }
        let count = self.latch.unwrap_or_else(|| self.count(now));
        let access = self.control >> 4;
        let high = access == 2 || self.read_high;
        self.read_high = access == 3 && !self.read_high;
        if !self.read_high {
            self.latch = None;
        }
        count.to_le_bytes()[usize::from(high)]
    }

    fn write(&mut self, value: u8, now: u64) {
        let count = match self.control >> 4 {
            1 => u16::from(value),
            2 => u16::from(value) << 8,
            _ => {
                let Some(lo) = self.low_byte.take() else {
                    self.low_byte = Some(value);
                    // Half a new count stops the old one in this mode only.
                    self.loaded &= self.mode() != 0;
                    return;
                };
                u16::from_le_bytes([lo, value])
            }
        };
        self.reload = if count == 0 { 65536 } else { u64::from(count) };
        self.start = now;
        self.loaded = true;
    }
}

struct Pit {
    channels: [Channel; 3],
    port_b: u8,
    line: Line,
}

impl Pit {
    fn new() -> Self {
        let channels = [Channel::new(true), Channel::new(true), Channel::new(false)];
        Self { channels, port_b: 0, line: Line::POWER_ON }
    }

    fn command(&mut self, cmd: u8, now: u64) {
        if let Some(ch) = self.channels.get_mut(usize::from(cmd >> 6)) {
            if cmd & 0x30 == 0 {
                ch.latch_count(now);
            } else {
                ch.control = cmd & 0x3f;
                ch.low_byte = None;
                ch.read_high = false;
                ch.latch = None;
                ch.status = None;
                ch.loaded = false;
            }
        } else {
            // 8254 read-back command, active-low count/status requests.
            for (i, ch) in self.channels.iter_mut().enumerate() {
                if cmd & (2 << i) == 0 {
                    continue;
                }
                if cmd & 0x20 == 0 {
                    ch.latch_count(now);
                }
                if cmd & 0x10 == 0 && ch.status.is_none() {
                    ch.status = Some(ch.control | (u8::from(ch.output(now)) << 7));
                }
            }
        }
    }
}

/// The chip behind its ports and its interrupt.
struct Chip {
    pit: Mutex<Pit>,
    /// Without it channel 0 is only there to be read, and all of them count the host's time.
    wiring: Option<Wiring>,
}

impl Chip {
    fn lock(&self) -> MutexGuard<'_, Pit> {
        self.pit.lock().unwrap()
    }

    fn now_ns(&self) -> u64 {
        match &self.wiring {
            Some(wiring) => wiring.clock.guest_time_ns(),
            None => counter_ticks_to_ns(host_counter_ticks()),
        }
    }

    fn ticks(&self) -> u64 {
        ticks_at(self.now_ns())
    }
}

pub struct PitSpeakerPort {
    chip: Arc<Chip>,
}

impl Default for PitSpeakerPort {
    fn default() -> Self {
        Self::new()
    }
}

impl PitSpeakerPort {
    pub fn new() -> Self {
        Self { chip: Arc::new(Chip { pit: Mutex::new(Pit::new()), wiring: None }) }
    }

    pub fn pit_device(&self) -> I8254Pit {
        I8254Pit { chip: Arc::clone(&self.chip) }
    }
}

impl PioDevice for PitSpeakerPort {
    fn pio_read(&self, offset: u16, size: usize) -> u32 {
        if (offset, size) != (0, 1) {
            return u32::MAX;
        }
        let pit = self.chip.lock();
        let now = self.chip.ticks();
        // Refresh toggles every 18 PIT ticks. No parity or channel-check error.
        let refresh = ((now / 18) & 1) as u32;
        u32::from(pit.port_b) | (refresh << 4) | (u32::from(pit.channels[2].output(now)) << 5)
    }

    fn pio_write(&self, offset: u16, size: usize, value: u32) {
        if (offset, size) != (0, 1) {
            return;
        }
        let mut pit = self.chip.lock();
        pit.port_b = value as u8 & 15;
        let ch = &mut pit.channels[2];
        let gate = value & 1 != 0;
        if gate && !ch.gate {
            ch.start = self.chip.ticks();
        }
        ch.gate = gate;
    }

    fn reset(&self) {
        // The companion I8254Pit shares this state.
        *self.chip.lock() = Pit::new();
    }

    fn name(&self) -> &'static str {
        "pit-speaker"
    }
}

/// Counter, latch and read-back ports for firmware calibration when the
/// in-kernel PIT is unavailable. Where there is a KVM PIT2, periodic IRQ delivery belongs to it.
pub struct I8254Pit {
    chip: Arc<Chip>,
}

impl PioDevice for I8254Pit {
    fn pio_read(&self, offset: u16, size: usize) -> u32 {
        if offset >= 3 || size != 1 {
            return u32::MAX;
        }
        u32::from(self.chip.lock().channels[usize::from(offset)].read(self.chip.ticks()))
    }

    fn pio_write(&self, offset: u16, size: usize, value: u32) {
        if size != 1 {
            return;
        }
        let mut pit = self.chip.lock();
        match offset {
            0..=2 => pit.channels[usize::from(offset)].write(value as u8, self.chip.ticks()),
            3 => pit.command(value as u8, self.chip.ticks()),
            _ => {}
        }
        if offset == 0 && pit.takes_new_count() {
            drop(pit);
            self.chip.tell();
        }
    }

    fn name(&self) -> &'static str {
        "i8254"
    }
}
