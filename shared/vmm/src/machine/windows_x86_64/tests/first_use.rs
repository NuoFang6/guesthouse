// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How long Linux takes to start and to use memory for the first time, and what it takes of the PC's.

use super::*;

const MIB: u64 = 1 << 20;
const USED: u64 = 256 * MIB;
const MARKS: [&str; 6] =
    ["it runs", "it has waited", "first used", "waited again", "used again", "all is over"];

/// Says each of [`MARKS`] when it has got there.
fn use_twice() -> Vec<u8> {
    const WRITE: u32 = 1;
    const MMAP: u32 = 9;
    const MUNMAP: u32 = 11;
    const NANOSLEEP: u32 = 35;
    const REBOOT: u32 = 169;
    const AT: u64 = 0x1000_0000;
    // Private, anonymous, at this address, and filled.
    const HOW: u64 = 0x2 | 0x20 | 0x10 | 0x8000;
    let mut program = Program::default();
    let a_while = program.space(&[3, 0]);
    let greeting = program.text(GREETING);
    for (step, mark) in MARKS.iter().enumerate() {
        match step {
            1 | 3 => program.call(NANOSLEEP, &[a_while, 0]),
            2 | 4 => {
                program.call(MMAP, &[AT, USED, 3, HOW, u64::MAX]);
                program.call(MUNMAP, &[AT, USED]);
            }
            _ => {}
        }
        let mark = format!("{mark}\n");
        let text = program.text(&mark);
        program.call(WRITE, &[1, text, mark.len() as u64]);
    }
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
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

/// `GUESTHOUSE_TEST_MEMORY` is the guest's in MiB.
#[test]
#[ignore = "says something only on a quiet PC"]
fn how_fast_linux_starts_and_uses_memory() {
    let memory_mb = std::env::var("GUESTHOUSE_TEST_MEMORY").map_or(512, |mib| mib.parse().unwrap());
    let change = |cfg: &mut MachineConfig| {
        plain(HypervMode::On, "")(cfg);
        cfg.memory_mb = memory_mb;
    };
    let before = takes();
    boot_changed(change, &[use_twice()], |machine, console| {
        let started = Instant::now();
        let mut seen = Vec::new();
        while machine.vcpus.status().exit_reason.is_none() {
            let log = String::from_utf8_lossy(&all_of(console)).into_owned();
            while let Some(mark) = MARKS.get(seen.len()).filter(|mark| log.contains(**mark)) {
                eprintln!(
                    "{:6} ms, {:4} MiB: {mark}",
                    started.elapsed().as_millis(),
                    (takes() - before) / MIB
                );
                seen.push(started.elapsed());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(seen.len(), MARKS.len());
        eprintln!(
            "{memory_mb} MiB: started in {} ms, {} MiB used in {} ms, and again in {} ms",
            seen[0].as_millis(),
            USED / MIB,
            (seen[2] - seen[1]).as_millis(),
            (seen[4] - seen[3]).as_millis()
        );
    });
}
