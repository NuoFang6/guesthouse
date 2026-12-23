// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The kernel's own drivers for Hyper-V on our VMBus.

use super::*;
use crate::devices::vmbus::{HV_STATUS_INVALID_CONNECTION_ID, HVCALL_SIGNAL_EVENT, HypercallInfo};
use crate::hypervisor::whp::WhpResetCause;

const CLOCKS: usize = 40;
const BETWEEN: Duration = Duration::from_millis(100);

/// Writes [`GREETING`], then reads the wall clock and the time since the start [`CLOCKS`] times, and leaves what
/// they said on the NVMe disk.
fn read_clocks_and(then: u64) -> Vec<u8> {
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const PWRITE: u32 = 18;
    const NANOSLEEP: u32 = 35;
    const FSYNC: u32 = 74;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    const CLOCK_GETTIME: u32 = 228;
    const READ_WRITE: u64 = 2;
    const DISK: u64 = 3;
    let mut program = Program::default();
    let (devices, folder) = (program.text("devtmpfs"), program.text("/dev"));
    let (disk, greeting) = (program.text("/dev/nvme0n1"), program.text(GREETING));
    let pause = program.space(&[0, BETWEEN.as_nanos() as u64]);
    let clocks = program.space(&[0; CLOCKS * 4]);
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    program.call(OPEN, &[disk, READ_WRITE]);
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    for at in (clocks..).step_by(32).take(CLOCKS) {
        program.call(CLOCK_GETTIME, &[0, at]);
        program.call(CLOCK_GETTIME, &[1, at + 16]);
        program.call(NANOSLEEP, &[pause, 0]);
    }
    program.call(PWRITE, &[DISK, clocks, CLOCKS as u64 * 32, 0]);
    program.call(FSYNC, &[DISK]);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, then]);
    program.elf()
}

/// How far the wall clock was ahead of the time since the start, each time.
fn offsets(disk: &[u8]) -> Vec<f64> {
    let number = |at: usize| u64::from_le_bytes(disk[at..at + 8].try_into().unwrap()) as f64;
    let seconds = |at| number(at) + number(at + 8) / 1e9;
    (0..CLOCKS).map(|n| seconds(n * 32) - seconds(n * 32 + 16)).collect()
}

fn greetings(console: &Path) -> usize {
    String::from_utf8_lossy(&std::fs::read(console).unwrap()).matches(GREETING.trim_end()).count()
}

/// A guest that is reset from outside had no chance to close its channels. They must not write into what the
/// next one has in its RAM.
#[test]
fn a_reset_from_outside_closes_the_channels() {
    let programs = [read_clocks_and(RESTART), copy_and(0..DISK, POWER_OFF)];
    run(HypervMode::On, "", &programs, |machine, console| {
        let bus = machine.vmbus.as_ref().unwrap().handler();
        // As the guest does it to the time sync, the only device there is.
        let signal = || {
            let input = 1 << 16 | u64::from(HVCALL_SIGNAL_EVENT);
            bus.on_hypercall(HypercallInfo { input, params: [1, 0], longmode: true, ..Default::default() })
        };
        while greetings(console) < 1 {
            assert!(machine.vcpus.status().exit_reason.is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
        while signal() != 0 {
            assert!(machine.vcpus.status().exit_reason.is_none(), "it never opened its channel");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The next guest waits, so that it isn't the one who closes them.
        machine.vcpus.stop().unwrap();
        machine.vcpus.request_reset(WhpResetCause::Host);
        let deadline = Instant::now() + Duration::from_secs(10);
        while signal() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let after = signal();
        machine.vcpus.cont().unwrap();
        assert_eq!(after, u64::from(HV_STATUS_INVALID_CONNECTION_ID));
    });
}

/// A guest finds the bus and the time sync at both of its starts. In a pause its clocks stand still, and
/// after that we have it set the one on the wall, which takes messages and events in both directions.
#[test]
fn linux_finds_our_vmbus_and_sets_its_clock_after_a_pause() {
    const PAUSE: Duration = Duration::from_secs(2);
    let mut paused = 0.0;
    let programs = [copy_and(0..DISK / 2, RESTART), read_clocks_and(POWER_OFF)];
    let Some((log, _, disk)) = boot(HypervMode::On, "", &programs, |machine, console| {
        while greetings(console) < 2 && machine.vcpus.status().exit_reason.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(BETWEEN * 5);
        let stopped = Instant::now();
        machine.vcpus.stop().unwrap();
        std::thread::sleep(PAUSE);
        machine.vcpus.cont().unwrap();
        paused = stopped.elapsed().as_secs_f64();
    }) else {
        return;
    };
    for driver in ["hv_vmbus: Vmbus version:", "hv_utils: TimeSync IC version"] {
        assert_eq!(log.matches(driver).count(), programs.len(), "{driver}\n{log}");
    }
    let offsets = offsets(&disk);
    // The pause is the longest step. A shorter one may come first: until it hears from us, Linux has the time
    // from a clock that knows only whole seconds.
    let step = |at: &usize| offsets[at + 1] - offsets[*at];
    let before = (0..CLOCKS - 1).max_by(|a, b| step(a).total_cmp(&step(b))).unwrap();
    let step = offsets[CLOCKS - 1] - offsets[before];
    assert!((step - paused).abs() < 0.25, "after a pause of {paused} s: {offsets:?}\n{log}");
}
