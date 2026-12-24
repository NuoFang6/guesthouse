// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The kernel's own drivers for Hyper-V on our VMBus.

use std::time::{SystemTime, UNIX_EPOCH};

use super::*;
use crate::devices::vmbus::{HV_STATUS_INVALID_CONNECTION_ID, HVCALL_SIGNAL_EVENT, HypercallInfo};
use crate::hypervisor::whp::{WhpPartition, WhpResetCause};

const CLOCKS: usize = 100;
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

/// The wall clock and the time since the start in seconds, each time.
fn readings(disk: &[u8]) -> Vec<[f64; 2]> {
    let number = |at: usize| u64::from_le_bytes(disk[at..at + 8].try_into().unwrap()) as f64;
    let seconds = |at| number(at) + number(at + 8) / 1e9;
    (0..CLOCKS).map(|n| [seconds(n * 32), seconds(n * 32 + 16)]).collect()
}

fn greetings(console: &File) -> usize {
    String::from_utf8_lossy(&all_of(console)).matches(GREETING.trim_end()).count()
}

/// As on a PC with another Windows. Only a machine with a VMBus needs what is missing there.
#[test]
fn a_windows_that_keeps_the_guests_calls_to_itself_is_told_by_name() {
    const HYPERCALL_EXIT: u64 = 1 << 5;
    const UNKNOWN_SYNIC_CONNECTION: u64 = 1 << 10;
    if WhpPartition::available().is_err() {
        skipped("no hypervisor");
        return;
    }
    let _turn = one_at_a_time();
    let mem = Arc::new(GuestMemory::new_shm(0, 1 << 20).unwrap());
    let both = HYPERCALL_EXIT | UNKNOWN_SYNIC_CONNECTION;
    for (offered, named) in [
        (both, vec![]),
        (HYPERCALL_EXIT, vec!["UnknownSynicConnection"]),
        (0, vec!["HypercallExit", "UnknownSynicConnection"]),
    ] {
        let partition = Arc::new(WhpPartition::with_exits(1, offered).unwrap());
        for hyperv in [HypervMode::Off, HypervMode::On] {
            let acpi =
                build_x86_acpi_config(&MachineConfig { hyperv, ..Default::default() }, &mem, false).unwrap();
            match Vmbus::new(&acpi, &partition, &mem, &Arc::default()) {
                Ok(vmbus) => {
                    assert_eq!(vmbus.is_some(), hyperv == HypervMode::On);
                    assert!(vmbus.is_none() || named.is_empty());
                }
                Err(refused) => {
                    assert!(hyperv == HypervMode::On && !named.is_empty(), "{refused}");
                    for name in named.iter().chain(&["--hyperv on", "Windows Hypervisor Platform"]) {
                        assert!(refused.contains(name), "{refused}");
                    }
                    println!("{refused}");
                }
            }
        }
    }
}

/// A guest that is reset from outside had no chance to close its channels. They must not write into what the
/// next one has in its RAM.
#[test]
fn a_reset_from_outside_closes_the_channels() {
    let programs = [read_clocks_and(RESTART), copy_and(0..DISK, POWER_OFF)];
    run(HypervMode::On, "", &programs, |machine, console| {
        let bus = machine.vmbus.as_ref().unwrap().handler();
        // As the guest does it to the time sync, the first device there is.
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
    // Sooner than the time sync would find it out by itself.
    let took = sets_its_clock_after(|vcpus| vcpus.cont());
    assert!(took.is_none_or(|took| took < 1.0), "only {took:?} s after the pause");
}

/// As when the PC slept: the guest's time stood still, and nobody says so.
#[test]
fn linux_sets_its_clock_when_it_stood_still_and_nobody_says_so() {
    sets_its_clock_after(|vcpus| vcpus.go_on().map(drop));
}

/// How many seconds after the end of the pause its clock on the wall was last read wrong, and less than none if it
/// was right at once. None if this PC can't run the test.
///
/// This doesn't count from the greeting. That takes a while to get here if the disk with the console's log is busy,
/// and the guest goes on reading its clocks meanwhile.
fn sets_its_clock_after(go_on: impl FnOnce(&WhpVcpuManager) -> Result<(), VmmError>) -> Option<f64> {
    const PAUSE: Duration = Duration::from_secs(2);
    let (mut paused, mut went_on) = (0.0, 0.0);
    let programs = [copy_and(0..DISK / 2, RESTART), read_clocks_and(POWER_OFF)];
    let (log, _, disk) = boot(HypervMode::On, "", &programs, |machine, console| {
        while greetings(console) < 2 && machine.vcpus.status().exit_reason.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(BETWEEN * 5);
        let stopped = Instant::now();
        machine.vcpus.stop().unwrap();
        std::thread::sleep(PAUSE);
        went_on = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
        go_on(&machine.vcpus).unwrap();
        paused = stopped.elapsed().as_secs_f64();
    })?;
    for driver in ["hv_vmbus: Vmbus version:", "hv_utils: TimeSync IC version"] {
        assert_eq!(log.matches(driver).count(), programs.len(), "{driver}\n{log}");
    }
    let readings = readings(&disk);
    let offsets: Vec<_> = readings.iter().map(|[wall, up]| wall - up).collect();
    // The pause is the longest step. A shorter one may come first: until it hears from us, Linux has the time
    // from a clock that knows only whole seconds.
    let step = |at: &usize| offsets[at + 1] - offsets[*at];
    let before = (0..CLOCKS - 1).max_by(|a, b| step(a).total_cmp(&step(b))).unwrap();
    let step = offsets[CLOCKS - 1] - offsets[before];
    // The guest's clock is right by the last reading, which says what the guest's time was when the pause ended.
    let [took, right] = [before, before + 1].map(|at| readings[at][1] - (went_on - offsets[CLOCKS - 1]));
    println!(
        "after a pause of {paused} s last wrong {took:.3} s after its end, at the clock's reading {before}"
    );
    assert!((step - paused).abs() < 0.25, "after a pause of {paused} s: {offsets:?}\n{log}");
    // It can't be right before the pause has ended, unless its clock isn't the PC's.
    assert!(right > -0.25, "right {right} s after the pause: {offsets:?}\n{log}");
    Some(took)
}

/// Linux panics when its first program ends, and says so to Hyper-V before it starts anew.
#[test]
fn a_linux_that_crashes_says_so_once() {
    const WRITE: u32 = 1;
    const EXIT: u32 = 60;
    let mut ends = Program::default();
    let greeting = ends.text(GREETING);
    ends.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    ends.call(EXIT, &[0]);
    let mut told = (0, [0; 5]);
    let programs = [ends.elf(), copy_and(0..DISK, POWER_OFF)];
    let Some((log, _)) = run(HypervMode::On, "", &programs, |machine, console| {
        while greetings(console) < 2 && machine.vcpus.status().exit_reason.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        told = machine.vcpus.crashes_told();
    }) else {
        return;
    };
    let (count, [_, system, instruction, ..]) = told;
    assert_eq!((count, system >> 48), (1, 0x8100), "{told:x?}\n{log}");
    assert_ne!(instruction, 0);
    assert_eq!(log.matches("Attempted to kill init").count(), 1, "{log}");
}

/// Writes [`GREETING`] and never ends by itself.
fn stay() -> Vec<u8> {
    const WRITE: u32 = 1;
    const NANOSLEEP: u32 = 35;
    let mut program = Program::default();
    let (greeting, second) = (program.text(GREETING), program.space(&[1, 0]));
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    let start = program.here();
    program.call(NANOSLEEP, &[second, 0]);
    program.jump(start);
    program.elf()
}

/// The kernel has the driver in it. There is no program in this guest that could shut it down, so the kernel turns
/// it off itself. The power button is never pressed.
fn shuts_down_by_hyper_vs_service(force: bool) {
    const SERVICE: &str = "hv_utils: Shutdown IC version 3.2";
    let ran = boot(HypervMode::On, "", &[stay()], |machine, console| {
        let service = machine.vmbus.as_ref().unwrap().shutdown_service();
        let is_up = || {
            let log = String::from_utf8_lossy(&all_of(console)).into_owned();
            log.contains(SERVICE) && log.contains(GREETING.trim_end())
        };
        while !is_up() {
            assert!(machine.vcpus.status().exit_reason.is_none(), "it ended before it was asked");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The kernel says its version a moment before we hear of it. Then the guest is asked as soon as we have.
        service.ask(force);
    });
    if let Some((log, ..)) = ran {
        assert!(log.contains("Power down") || log.contains("Power off"), "{log}");
    }
}

#[test]
fn linux_shuts_down_when_hyper_vs_service_asks_it() {
    shuts_down_by_hyper_vs_service(false);
}

#[test]
fn linux_shuts_down_by_force_too() {
    shuts_down_by_hyper_vs_service(true);
}
