//! The power button of a guest that no agent answers for, pressed on a pretend QEMU.

use super::system_drive_tests::{ButtonTimes, SleepClock, TO_CUT_THE_POWER, stuck_qemu};
use super::*;
use crate::clock::Clock;
use crate::machine::Kind;
use crate::monitor::{Command as Qmp, Monitor};
use crate::testing::{Scratch, scratch_context};
use std::fs;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const AT_ONCE: Duration = Duration::ZERO;
const FIVE_SECONDS: Duration = Duration::from_secs(5);

/// A guest that shuts down at the press of this number.
struct Sleeper {
    button: ButtonTimes,
    goes_at: usize,
    process: PathBuf,
}

impl Monitor for Sleeper {
    fn ask(&self, socket: &Path, command: &Qmp) -> Option<serde_json::Value> {
        let answer = self.button.ask(socket, command);
        if self.button.pressed.lock().unwrap().len() == self.goes_at {
            let _ = fs::remove_dir_all(&self.process);
        }
        answer
    }

    fn ask_handing(&self, _: &Path, _: BorrowedFd<'_>, _: &[Qmp]) -> Vec<serde_json::Value> {
        Vec::new()
    }
}

/// How a stop within `seconds` went, when the button was pressed, and how long it all took.
fn stop(kind: Kind, goes_at: usize, seconds: u64) -> (Result<Stopped>, Vec<Duration>, Duration) {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    fs::create_dir_all(context.run_folder(None)).unwrap();
    let mut qemu = stuck_qemu(&context);
    let process = context.processes.join(qemu.id().to_string());
    assert!(process.is_dir());
    let clock = Arc::new(SleepClock::default());
    let button = ButtonTimes { clock: clock.clone(), pressed: Mutex::default() };
    let guest = Arc::new(Sleeper { button, goes_at, process });
    (context.monitor, context.clock) = (guest.clone(), clock.clone());
    let machine = Machine { kind, ..Machine::new("vm", "VM", "/d", "/v") };
    let stopped = LocalHost::new(&context).stop(&machine, seconds);
    let _ = qemu.kill();
    let _ = qemu.wait();
    let pressed = guest.button.pressed.lock().unwrap().clone();
    (stopped, pressed, clock.now())
}

#[test]
fn a_guest_that_only_wakes_at_the_first_press_is_pressed_once_more() {
    for kind in [Kind::Plain, Kind::Linux] {
        let (stopped, pressed, took) = stop(kind, 2, 100);
        assert_eq!(stopped, Ok(Stopped::Cleanly));
        assert_eq!(pressed, [AT_ONCE, FIVE_SECONDS]);
        assert_eq!(took, FIVE_SECONDS, "it isn't waited for any longer");
    }
}

#[test]
fn a_guest_that_goes_at_the_first_press_gets_no_second() {
    let (stopped, pressed, took) = stop(Kind::Plain, 1, 100);
    assert_eq!((stopped, pressed, took), (Ok(Stopped::Cleanly), vec![AT_ONCE], AT_ONCE));
}

#[test]
fn a_guest_that_stays_is_pressed_twice_and_has_no_more_time_than_before() {
    let (stopped, pressed, took) = stop(Kind::Plain, usize::MAX, 100);
    // Its folder in the pretend /proc stays, so even the end of its process isn't seen.
    assert!(stopped.is_err());
    assert_eq!(pressed, [AT_ONCE, FIVE_SECONDS]);
    let given = Duration::from_secs(100);
    assert!(took >= given && took <= given + TO_CUT_THE_POWER, "{took:?}");
}

#[test]
fn a_stop_too_short_for_a_second_press_makes_do_with_one() {
    let (stopped, pressed, took) = stop(Kind::Plain, usize::MAX, 5);
    assert!(stopped.is_err());
    assert_eq!(pressed, [AT_ONCE]);
    assert!(took >= FIVE_SECONDS && took <= FIVE_SECONDS + TO_CUT_THE_POWER, "{took:?}");
}
