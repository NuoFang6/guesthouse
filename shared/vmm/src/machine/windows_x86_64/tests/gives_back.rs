// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Linux uses much memory and frees it, and the PC has that again while the guest runs. The kernel of WSL has no driver
//! for the balloon, so this takes one that has it built in, by its path in `GUESTHOUSE_TEST_BALLOON_KERNEL`, and is
//! skipped without. Ubuntu's has.

use super::*;

const MIB: u64 = 1 << 20;
const USED: u64 = 256 * MIB;

const WRITE: u32 = 1;
const NANOSLEEP: u32 = 35;

impl Program {
    /// Uses [`USED`], all of it at once, and frees it.
    fn use_much(&mut self) {
        const MMAP: u32 = 9;
        const MUNMAP: u32 = 11;
        const AT: u64 = 0x1000_0000;
        // Private, anonymous, at this address, and filled.
        const HOW: u64 = 0x2 | 0x20 | 0x10 | 0x8000;
        self.call(MMAP, &[AT, USED, 3, HOW, u64::MAX]);
        self.call(MUNMAP, &[AT, USED]);
    }

    pub(super) fn say(&mut self, what: &str) {
        let text = self.text(what);
        self.call(WRITE, &[1, text, what.len() as u64]);
    }
}

const BEGINS: &str = "guesthouse: it is used now\n";
const FREED: &str = "guesthouse: it is free again\n";

/// Uses [`USED`] and frees it, twice. In between it copies the first disk to the second by way of a file in memory, so
/// that pages that were given back hold something that is looked at in the end.
fn use_and_free() -> Vec<u8> {
    const OPEN: u32 = 2;
    const SEEK: u32 = 8;
    const SENDFILE: u32 = 40;
    const FSYNC: u32 = 74;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    let mut program = Program::default();
    let (devices, folder) = (program.text("devtmpfs"), program.text("/dev"));
    let (from, to) = (program.text("/dev/vda"), program.text("/dev/vdb"));
    let copy = program.text("/copy");
    // Linux waits two seconds before it reports anything, and between any two parts of it.
    let a_while = program.space(&[12, 0]);
    let use_it = |program: &mut Program| {
        program.use_much();
        program.say(FREED);
        program.call(NANOSLEEP, &[a_while, 0]);
    };
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    program.call(OPEN, &[from, 0]);
    program.call(OPEN, &[to, 2]);
    program.call(OPEN, &[copy, 0o102, 0o600]);
    use_it(&mut program);
    program.call(SENDFILE, &[5, 3, 0, DISK as u64]);
    use_it(&mut program);
    program.call(SEEK, &[5, 0, 0]);
    program.call(SENDFILE, &[4, 5, 0, DISK as u64]);
    program.call(FSYNC, &[4]);
    program.say(GREETING);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, POWER_OFF]);
    program.elf()
}

/// How much of the PC's RAM this process has.
fn takes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut memory = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: a structure of the size said.
    let ok =
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut memory, size_of_val(&memory) as u32) };
    assert_ne!(ok, 0);
    memory.WorkingSetSize as u64
}

#[test]
fn what_linux_has_freed_goes_back_to_the_pc() {
    let Some(kernel) = std::env::var_os("GUESTHOUSE_TEST_BALLOON_KERNEL") else {
        return skipped("no kernel with a balloon");
    };
    for hyperv in [HypervMode::Off, HypervMode::On] {
        let change = |cfg: &mut MachineConfig| {
            plain(hyperv, "")(cfg);
            cfg.kernel = Some(kernel.clone().into());
            cfg.balloon = true;
            // Not every kernel has the driver for the other one built in.
            cfg.disks[1].controller = Some(DiskController::Virtio);
        };
        let (mut most, mut least_after) = (0, 0);
        let mut given_back = 0;
        let ended = boot_changed(change, &[use_and_free()], |machine, console| {
            let started = Instant::now();
            while machine.vcpus.status().exit_reason.is_none() {
                let (now, freed) = (takes(), all_of(console));
                let freed = String::from_utf8_lossy(&freed).matches(FREED.trim_end()).count();
                given_back = machine.mem.given_back();
                eprintln!(
                    "{:4.1} s: takes {} MiB, {} MiB given back, freed {freed} times",
                    started.elapsed().as_secs_f32(),
                    now / MIB,
                    given_back / MIB
                );
                if now > most {
                    (most, least_after) = (now, now);
                }
                least_after = least_after.min(now);
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        let Some((log, _, copy)) = ended else { return };
        check_copy(&copy, &log);
        assert!(given_back >= 2 * USED * 3 / 4, "{} MiB\n{log}", given_back / MIB);
        assert!(most - least_after >= USED * 3 / 4, "{} MiB, then {}", most / MIB, least_after / MIB);
    }
}

/// Uses much memory [`ROUNDS`] times, says when it begins and when it is done, and leaves time to give it back.
fn use_again_and_again() -> Vec<u8> {
    const REBOOT: u32 = 169;
    let mut program = Program::default();
    let a_while = program.space(&[5, 0]);
    for _ in 0..ROUNDS {
        program.say(BEGINS);
        program.use_much();
        program.say(FREED);
        program.call(NANOSLEEP, &[a_while, 0]);
    }
    program.say(GREETING);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, POWER_OFF]);
    program.elf()
}

const ROUNDS: usize = 5;

/// Prints how long Linux takes to use memory again, with what was free given back meanwhile and without.
#[test]
#[ignore = "takes some minutes, and says something only on a quiet PC"]
fn how_fast_linux_uses_memory_again() {
    let kernel = std::env::var_os("GUESTHOUSE_TEST_BALLOON_KERNEL").expect("a kernel with a balloon");
    let mut all = [Vec::new(), Vec::new()];
    for pair in 0..2 {
        // Each goes first in turn, in case the PC gets slower or faster meanwhile.
        for balloon in [pair % 2 == 0, pair % 2 != 0] {
            let change = |cfg: &mut MachineConfig| {
                plain(HypervMode::On, "")(cfg);
                cfg.kernel = Some(kernel.clone().into());
                cfg.balloon = balloon;
            };
            let mut seen = Vec::new();
            let mut given_back = 0;
            let ended = boot_changed(change, &[use_again_and_again()], |machine, console| {
                while machine.vcpus.status().exit_reason.is_none() {
                    let log = String::from_utf8_lossy(&all_of(console)).into_owned();
                    let marks = [BEGINS, FREED].map(|mark| log.matches(mark.trim_end()).count());
                    let now = Instant::now();
                    seen.resize(marks.iter().sum(), now);
                    given_back = machine.mem.given_back();
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            if ended.is_none() {
                return;
            }
            assert_eq!(seen.len(), 2 * ROUNDS);
            let took: Vec<_> = seen.chunks(2).map(|mark| (mark[1] - mark[0]).as_millis()).collect();
            eprintln!("balloon {balloon}: {took:?} ms, {} MiB given back", given_back / MIB);
            // The first time nothing has been given back yet but what was free since the start.
            all[usize::from(balloon)].extend_from_slice(&took[1..]);
        }
    }
    for (balloon, mut took) in [false, true].into_iter().zip(all) {
        took.sort_unstable();
        let (least, middle, most) = (took[0], took[took.len() / 2], took[took.len() - 1]);
        eprintln!("balloon {balloon}: {} MiB in {middle} ms, from {least} to {most}", USED / MIB);
    }
}
