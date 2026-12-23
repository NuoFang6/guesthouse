// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Channel 0's interrupt, for a host whose hypervisor brings no timer chip.
//!
//! The chip runs nothing by itself, it works out what it counted when somebody looks. So whoever brings the
//! interrupt asks [`PitInterrupt::poll`] whether one is due and how long to wait for the next, and is told
//! when that may have changed. The guest's time is what counts, which stands still while it is paused.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use super::{Channel, Chip, PIT_HZ, Pit, PitSpeakerPort, ticks_at};
use crate::hypervisor::VmClock;

/// How many periodic interrupts are still brought when whoever asks [`PitInterrupt::poll`] is late, half a
/// period apart.
///
/// A processor remembers one of them, so a burst would be lost anyway. But a few have to follow: Linux
/// wants to see five in its first ten periods. What a guest missed beyond that it has to read from a clock, as
/// after a pause of a real PC.
///
/// This doesn't help a guest whose processor is late. One that comes while the last still waits there is lost,
/// and nobody hears of it: Windows reports the end of an interrupt only for a level, and this is an edge.
const CATCH_UP: u64 = 8;

/// A guest can ask for an interrupt every microsecond, which must not keep a thread of ours busy.
const SHORTEST_WAIT: Duration = Duration::from_micros(200);

pub(super) struct Wiring {
    pub(super) clock: Arc<dyn VmClock>,
    changed: Box<dyn Fn() + Send + Sync>,
}

/// What the interrupt needs to know besides the counter.
pub(super) struct Line {
    /// The I/O APIC doesn't pass it on.
    masked: bool,
    /// The guest is paused.
    stopped: bool,
    /// How often the output has gone up since the count was written, as far as an interrupt was asked for or
    /// it was given up. Whether the guest took it is not known.
    done: u64,
}

impl Line {
    /// Every pin of an I/O APIC starts out masked.
    pub(super) const POWER_ON: Self = Self { masked: true, stopped: false, done: 0 };
}

/// What [`PitInterrupt::poll`] found.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PitTick {
    /// The guest is to get one interrupt now.
    pub interrupt: bool,
    /// When to ask again, if nothing changes before. `None` is not until something does.
    pub wait: Option<Duration>,
}

impl Channel {
    /// How often the output has gone up since the count was written. That is what interrupts.
    fn rises(&self, now: u64) -> u64 {
        let elapsed = self.elapsed(now);
        match self.mode() {
            _ if !self.loaded => 0,
            0 => u64::from(elapsed >= self.reload),
            2 | 3 => elapsed / self.reload,
            4 => u64::from(elapsed > self.reload),
            // The others start with the gate, and channel 0's is always open.
            _ => 0,
        }
    }

    /// When it goes up for the `n`th time, counted from one.
    fn rise(&self, n: u64) -> Option<u64> {
        match self.mode() {
            _ if !self.loaded => None,
            0 if n == 1 => Some(self.start + self.reload),
            2 | 3 => Some(self.start + n * self.reload),
            4 if n == 1 => Some(self.start + self.reload + 1),
            _ => None,
        }
    }
}

/// The first nanosecond at which `ticks` have passed.
fn ns_at(ticks: u64) -> u64 {
    (u128::from(ticks) * 1_000_000_000).div_ceil(u128::from(PIT_HZ)) as u64
}

impl Pit {
    /// To be called after a write to channel 0. Whether that began a count somebody has to wait for.
    pub(super) fn takes_new_count(&mut self) -> bool {
        let ch = &self.channels[0];
        if !ch.loaded || ch.low_byte.is_some() {
            return false;
        }
        self.line.done = 0;
        !self.line.masked && !self.line.stopped
    }

    fn poll(&mut self, now_ns: u64) -> PitTick {
        let (ch, line) = (&self.channels[0], &mut self.line);
        if line.masked || line.stopped {
            return PitTick { interrupt: false, wait: None };
        }
        let rises = ch.rises(ticks_at(now_ns));
        let interrupt = rises > line.done;
        if interrupt {
            line.done = (line.done + 1).max(rises.saturating_sub(CATCH_UP));
        }
        let wait = if rises > line.done {
            Some(ns_at(ch.reload / 2))
        } else {
            ch.rise(line.done + 1).map(|at| ns_at(at).saturating_sub(now_ns))
        };
        PitTick { interrupt, wait: wait.map(|ns| Duration::from_nanos(ns).max(SHORTEST_WAIT)) }
    }
}

impl Chip {
    /// To be called without the lock.
    pub(super) fn tell(&self) {
        if let Some(wiring) = &self.wiring {
            (wiring.changed)();
        }
    }
}

impl PitSpeakerPort {
    /// A chip whose channel 0 interrupts, and which counts the time of `clock`. `changed` is called when the
    /// answer of [`PitInterrupt::poll`] is no longer good, by a processor's thread, so it must be quick.
    pub fn with_interrupt(clock: Arc<dyn VmClock>, changed: Box<dyn Fn() + Send + Sync>) -> Self {
        Self { chip: Arc::new(Chip { pit: Mutex::new(Pit::new()), wiring: Some(Wiring { clock, changed }) }) }
    }

    pub fn interrupt(&self) -> PitInterrupt {
        PitInterrupt(Arc::downgrade(&self.chip))
    }
}

/// The other end of channel 0. It doesn't keep the chip, and says that nothing is due when that is gone.
#[derive(Clone)]
pub struct PitInterrupt(Weak<Chip>);

impl PitInterrupt {
    pub fn poll(&self) -> PitTick {
        let Some(chip) = self.0.upgrade() else { return PitTick { interrupt: false, wait: None } };
        let mut pit = chip.lock();
        pit.poll(chip.now_ns())
    }

    /// Whether the I/O APIC passes the interrupt on. What comes up while it doesn't is lost.
    pub fn set_masked(&self, masked: bool) {
        let Some(chip) = self.0.upgrade() else { return };
        let mut pit = chip.lock();
        if pit.line.masked && !masked {
            pit.line.done = pit.channels[0].rises(chip.ticks());
        }
        pit.line.masked = masked;
        drop(pit);
        if !masked {
            chip.tell();
        }
    }

    /// Whether the guest's time stands still, so that nobody waits for it to go on.
    pub fn set_stopped(&self, stopped: bool) {
        let Some(chip) = self.0.upgrade() else { return };
        chip.lock().line.stopped = stopped;
        if !stopped {
            chip.tell();
        }
    }
}
