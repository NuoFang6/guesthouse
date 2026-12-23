// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The timer chip's interrupt, on a clock that goes on when a test says so.

use super::*;
use crate::hypervisor::VmClock;

struct Clock(AtomicU64);

impl VmClock for Clock {
    fn pause_clock(&self) -> Result<u64, VmmError> {
        unreachable!()
    }

    fn resume_clock(&self, _paused_at: u64) -> Result<(), VmmError> {
        unreachable!()
    }

    fn clock_offset(&self) -> u64 {
        0
    }

    fn guest_time_ns(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

struct Bench {
    clock: Arc<Clock>,
    io: PioRouter,
    interrupt: PitInterrupt,
    told: Arc<AtomicU32>,
}

/// Periodic, and once.
const RATE: u8 = 0x34;
const SQUARE: u8 = 0x36;
const TERMINAL: u8 = 0x30;
const STROBE: u8 = 0x38;
/// Nearly a millisecond.
const COUNT: u16 = 1193;
const PERIOD: Duration = Duration::from_nanos(999_848);
const NOTHING: PitTick = PitTick { interrupt: false, wait: None };

fn bench() -> Bench {
    // Not at zero, where a count that was never written would have begun.
    let clock = Arc::new(Clock(AtomicU64::new(5_000_000_000)));
    let told = Arc::new(AtomicU32::new(0));
    let into = Arc::clone(&told);
    let changed = move || {
        into.fetch_add(1, Ordering::Relaxed);
    };
    let speaker = Arc::new(PitSpeakerPort::with_interrupt(clock.clone(), Box::new(changed)));
    let interrupt = speaker.interrupt();
    let mut builder = PioRouter::builder();
    builder.register(PORT_PIT_BASE, 4, Arc::new(speaker.pit_device())).register(PORT_SPEAKER, 1, speaker);
    let bench = Bench { clock, io: builder.build().unwrap(), interrupt, told };
    bench.interrupt.set_masked(false);
    bench.told();
    bench
}

impl Bench {
    fn set(&self, mode: u8, count: u16) {
        self.io.write(0x43, 1, u32::from(mode));
        self.count(count);
    }

    fn count(&self, count: u16) {
        for byte in count.to_le_bytes() {
            self.io.write(0x40, 1, u32::from(byte));
        }
    }

    fn pass(&self, time: Duration) {
        self.clock.0.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }

    /// How often it said since the last call that something has changed.
    fn told(&self) -> u32 {
        self.told.swap(0, Ordering::Relaxed)
    }

    /// Ask when it says to for `time`, and return when it interrupted, in microseconds from now.
    fn interrupts(&self, time: Duration) -> Vec<u64> {
        let start = self.clock.guest_time_ns();
        let end = start + time.as_nanos() as u64;
        let mut seen = Vec::new();
        loop {
            let now = self.clock.guest_time_ns();
            let tick = self.interrupt.poll();
            if tick.interrupt {
                seen.push((now - start) / 1000);
            }
            match tick.wait {
                Some(wait) if now + (wait.as_nanos() as u64) < end => self.pass(wait),
                _ => break,
            }
        }
        self.clock.0.store(end, Ordering::Relaxed);
        seen
    }
}

#[test]
fn periodic_modes_interrupt_once_a_period_and_stay_in_step() {
    for mode in [RATE, SQUARE, 0x3c, 0x3e] {
        let bench = bench();
        assert_eq!(bench.interrupt.poll(), NOTHING);
        bench.set(mode, COUNT);
        assert_eq!(bench.told(), 1);
        let seen = bench.interrupts(Duration::from_secs(1));
        assert_eq!(seen.len(), 1000, "mode {mode:#x}");
        for (n, at) in (1..).zip(seen) {
            let due = n * u64::from(COUNT) * 1_000_000 / 1_193_182;
            assert!((due..=due + 2).contains(&at), "mode {mode:#x}: number {n} at {at}, due at {due}");
        }
        // A count of zero is the longest one, 55 ms.
        bench.count(0);
        assert_eq!(bench.interrupts(Duration::from_secs(1)).len(), 18);
    }
}

#[test]
fn one_shot_modes_interrupt_once_for_each_count() {
    for mode in [TERMINAL, STROBE] {
        let bench = bench();
        bench.set(mode, COUNT);
        for _ in 0..3 {
            let seen = bench.interrupts(Duration::from_secs(1));
            assert!(matches!(seen[..], [999..=1002]), "mode {mode:#x}: {seen:?}");
            assert_eq!(bench.interrupt.poll(), NOTHING);
            bench.count(COUNT);
        }
        // One that comes before the last one was up takes its place.
        for _ in 0..5 {
            bench.pass(PERIOD / 2);
            assert!(!bench.interrupt.poll().interrupt);
            bench.count(COUNT);
        }
        assert_eq!(bench.interrupts(Duration::from_secs(1)).len(), 1);
    }
    // These two wait for the gate, which nothing moves on this channel.
    for mode in [0x32, 0x3a] {
        let bench = bench();
        bench.set(mode, COUNT);
        assert_eq!(bench.interrupt.poll(), NOTHING);
    }
}

#[test]
fn a_new_mode_stops_the_count_and_half_a_count_only_the_first_one() {
    for mode in [RATE, SQUARE, TERMINAL, STROBE] {
        let bench = bench();
        bench.set(mode, COUNT);
        bench.io.write(0x40, 1, 0x34);
        assert_eq!(bench.interrupts(PERIOD * 3 / 2).len(), usize::from(mode != TERMINAL), "mode {mode:#x}");
        // What Linux does when it is done with the chip: a mode, the longest count, and the mode again.
        bench.set(mode, COUNT);
        bench.io.write(0x43, 1, u32::from(TERMINAL));
        assert_eq!(bench.interrupt.poll(), NOTHING);
        bench.count(0);
        bench.io.write(0x43, 1, u32::from(TERMINAL));
        assert_eq!(bench.interrupts(Duration::from_secs(1)).len(), 0);
        // Reading what it counted is no new mode.
        bench.set(mode, COUNT);
        bench.io.write(0x43, 1, 0x00);
        bench.io.write(0x43, 1, 0xc2);
        assert_eq!(bench.interrupts(PERIOD * 3 / 2).len(), 1, "mode {mode:#x}");
    }
}

#[test]
fn a_few_late_ticks_are_made_up_for_and_many_are_not() {
    let bench = bench();
    bench.set(RATE, COUNT);
    // Three were due by now, and a fourth comes up meanwhile. After those the fifth is in its time.
    bench.pass(PERIOD * 13 / 4);
    let seen = bench.interrupts(PERIOD * 2);
    assert!(matches!(seen[..], [0, 498..=502, 998..=1002, 1498..=1502, 1748..=1752]), "{seen:?}");
    // An hour's worth is not a flood. After a few it is back in step.
    bench.pass(Duration::from_secs(3600));
    let seen = bench.interrupts(PERIOD * 100);
    assert!((105..=109).contains(&seen.len()), "{}", seen.len());
    assert!(seen.windows(2).all(|pair| pair[1] - pair[0] >= 199), "{seen:?}");
    let last = seen.windows(2).skip(20).map(|pair| pair[1] - pair[0]);
    assert!(last.into_iter().all(|apart| (998..=1002).contains(&apart)), "{seen:?}");
}

#[test]
fn nobody_waits_for_a_masked_pin_and_what_comes_meanwhile_is_lost() {
    for mode in [RATE, TERMINAL] {
        let bench = bench();
        bench.interrupt.set_masked(true);
        bench.set(mode, COUNT);
        assert_eq!(bench.interrupt.poll(), NOTHING);
        assert_eq!(bench.told(), 0, "there is nothing to wake up for");
        bench.pass(PERIOD * 5 / 2);
        bench.interrupt.set_masked(false);
        assert_eq!(bench.told(), 1);
        let seen = bench.interrupts(PERIOD);
        // The periodic one is still in step.
        let expected = if mode == RATE { 499..=501 } else { 0..=0 };
        assert_eq!(seen.len(), usize::from(mode == RATE), "{seen:?}");
        assert!(seen.iter().all(|at| expected.contains(at)), "{seen:?}");
    }
}

#[test]
fn a_paused_guest_misses_nothing() {
    for mode in [RATE, TERMINAL] {
        let bench = bench();
        bench.set(mode, COUNT);
        bench.pass(PERIOD / 4);
        bench.told();
        bench.interrupt.set_stopped(true);
        assert_eq!((bench.interrupt.poll(), bench.told()), (NOTHING, 0));
        bench.interrupt.set_stopped(false);
        assert_eq!(bench.told(), 1);
        let seen = bench.interrupts(PERIOD);
        assert!(matches!(seen[..], [749..=751]), "mode {mode:#x}: {seen:?}");
    }
}

#[test]
fn a_reset_ends_it_and_one_microsecond_does_not_keep_a_thread_busy() {
    let bench = bench();
    bench.set(RATE, 1);
    let seen = bench.interrupts(Duration::from_millis(100));
    assert!((400..=501).contains(&seen.len()), "{}", seen.len());
    bench.set(TERMINAL, 1);
    assert_eq!(bench.interrupts(Duration::from_millis(100)).len(), 1);
    bench.set(RATE, COUNT);
    bench.io.reset_all();
    // The I/O APIC is reset as well. The next guest unmasks its pin before it sets the timer.
    bench.interrupt.set_masked(true);
    bench.interrupt.set_masked(false);
    assert_eq!(bench.interrupts(Duration::from_secs(1)).len(), 0);
    bench.set(RATE, COUNT);
    assert_eq!(bench.interrupts(PERIOD * 3 / 2).len(), 1);
    let gone = bench.interrupt.clone();
    drop(bench);
    assert_eq!(gone.poll(), NOTHING);
}

#[test]
fn the_counters_stand_still_with_the_clock() {
    let bench = bench();
    let read = || {
        bench.io.write(0x43, 1, 0x80);
        [bench.io.read(0x42, 1) as u8, bench.io.read(0x42, 1) as u8]
    };
    bench.io.write(0x61, 1, 1);
    bench.io.write(0x43, 1, 0xb0);
    bench.io.write(0x42, 1, 0xff);
    bench.io.write(0x42, 1, 0xff);
    let first = read();
    assert_eq!((first, read()), ([0xff, 0xff], first));
    bench.pass(PERIOD);
    assert_eq!(u16::from_le_bytes(read()), 0xffff - COUNT);
    assert_eq!(bench.io.read(0x61, 1) & 0x20, 0);
    bench.pass(Duration::from_millis(55));
    assert_eq!(bench.io.read(0x61, 1) & 0x20, 0x20);
}
