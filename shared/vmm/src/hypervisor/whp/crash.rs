// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a guest says when its system crashes.
//!
//! Hyper-V has five registers for a guest to put numbers in, and one with which it says that they are there. Windows
//! writes the code of its blue screen and what belongs to that, and Linux where its kernel was. On Hyper-V they come
//! into the PC's event log, and here into the machine's log. The guest does it while it crashes, and without this a
//! crash looks like any other restart.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

const FIRST: u32 = 0x4000_0100;
const LAST: u32 = FIRST + NUMBERS as u32 - 1;
const CONTROL: u32 = 0x4000_0105;
const NUMBERS: usize = 5;
/// In [`CONTROL`], the numbers are there. It reads as this alone: we take no text with them.
const NOTIFY: u64 = 1 << 63;
/// So many crashes are told one by one, and then the 16th, the 32nd and so on, so that no guest fills the log with them.
const ALL_TOLD: u64 = 8;

/// The registers, which all processors share.
#[derive(Default)]
pub(super) struct CrashRegisters {
    numbers: [AtomicU64; NUMBERS],
    /// How often the guest has said so, over its restarts too.
    crashes: AtomicU64,
    #[cfg(test)]
    last: std::sync::Mutex<[u64; NUMBERS]>,
}

/// One crash, by the guest's own word.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Crash([u64; NUMBERS]);

impl CrashRegisters {
    /// How many crashes there were, and the numbers of the last one that was told.
    #[cfg(test)]
    pub(super) fn told(&self) -> (u64, [u64; NUMBERS]) {
        (self.crashes.load(Ordering::Relaxed), *self.last.lock().unwrap())
    }

    /// The next system finds nothing of the last one's numbers.
    pub(super) fn reset(&self) {
        self.numbers.iter().for_each(|number| number.store(0, Ordering::Relaxed));
    }

    pub(super) fn read(&self, msr: u32) -> Option<u64> {
        match msr {
            FIRST..=LAST => Some(self.numbers[(msr - FIRST) as usize].load(Ordering::Relaxed)),
            CONTROL => Some(NOTIFY),
            _ => None,
        }
    }

    /// Whether the register is one of these, and the crash if that is what the guest says with it.
    pub(super) fn write(&self, msr: u32, value: u64) -> Option<Option<Crash>> {
        match msr {
            FIRST..=LAST => self.numbers[(msr - FIRST) as usize].store(value, Ordering::Relaxed),
            CONTROL => {
                if value & NOTIFY == 0 {
                    return Some(None);
                }
                let count = self.crashes.fetch_add(1, Ordering::Relaxed) + 1;
                if count > ALL_TOLD && !count.is_power_of_two() {
                    return Some(None);
                }
                let numbers = self.numbers.each_ref().map(|number| number.load(Ordering::Relaxed));
                #[cfg(test)]
                {
                    *self.last.lock().unwrap() = numbers;
                }
                return Some(Some(Crash(numbers)));
            }
            _ => return None,
        }
        Some(None)
    }
}

impl Crash {
    /// In words, for a guest that says in `system` what it is (`HV_X64_MSR_GUEST_OS_ID`).
    pub(super) fn of(&self, system: u64) -> impl fmt::Display {
        // Open source or not, and then who made it and which of theirs it is.
        const LINUX: u64 = 0x8100;
        const WINDOWS: u64 = 0x0001;
        let [first, rest @ ..] = self.0;
        let rest = rest.map(|number| format!("0x{number:x}")).join(", ");
        match system >> 48 {
            WINDOWS => format!("Windows has crashed in the guest, with the stop code 0x{first:08x} ({rest})"),
            LINUX => format!("the guest's Linux has crashed, and says 0x{first:x}, {rest}"),
            _ => format!("the guest's system has crashed, and says 0x{first:x}, {rest}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_is_told_with_the_numbers_that_the_guest_wrote() {
        let registers = CrashRegisters::default();
        assert_eq!(registers.read(CONTROL), Some(NOTIFY));
        for (msr, number) in (FIRST..=LAST).zip([0x9f, 3, 0xffff_8000_0000_1000, 0, u64::MAX]) {
            assert_eq!(registers.write(msr, number), Some(None));
            assert_eq!(registers.read(msr), Some(number));
        }
        assert_eq!(registers.write(CONTROL, 0), Some(None), "nothing is said with this");
        let crash = registers.write(CONTROL, NOTIFY).unwrap().unwrap();
        let numbers = "0x3, 0xffff800000001000, 0x0, 0xffffffffffffffff";
        for (system, said) in [
            (
                0x0001_0a00_0000_6589,
                format!("Windows has crashed in the guest, with the stop code 0x0000009f ({numbers})"),
            ),
            (0x8100_0006_1200_0000, format!("the guest's Linux has crashed, and says 0x9f, {numbers}")),
            (0, format!("the guest's system has crashed, and says 0x9f, {numbers}")),
        ] {
            assert_eq!(crash.of(system).to_string(), said);
        }
        registers.reset();
        assert!((FIRST..=LAST).all(|msr| registers.read(msr) == Some(0)), "the next system finds them");
        for other in [FIRST - 1, CONTROL + 1] {
            assert_eq!((registers.read(other), registers.write(other, 1)), (None, None));
        }
    }

    #[test]
    fn a_guest_that_goes_on_crashing_fills_no_log() {
        let registers = CrashRegisters::default();
        let mut told = Vec::new();
        for crash in 1..=100 {
            if registers.write(CONTROL, NOTIFY).unwrap().is_some() {
                told.push(crash);
            }
            registers.reset();
        }
        assert_eq!(told, [1, 2, 3, 4, 5, 6, 7, 8, 16, 32, 64]);
    }
}
