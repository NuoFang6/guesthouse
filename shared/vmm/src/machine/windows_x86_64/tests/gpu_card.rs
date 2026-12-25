// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Linux's own driver for a graphics card that is shared by Hyper-V, on ours. The kernel that comes with WSL has
//! it. Behind the card is the stand-in for Windows' graphics kernel: no test touches a real one.

use guesthouse_gpupv::ProgramId;
use guesthouse_messages::wire::{u32_at, u64_at};
use guesthouse_surface_data_core::amd::allocation::sample::{Builder, surface};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

use super::*;
use crate::machine::GpuCardChoice;
use crate::pci::PciBdf;

/// What the program leaves on the disk: the numbers that it asked with, and what it heard.
const HEARD: usize = 0x800;
const LIST: usize = 0x20;
const CARDS: usize = 4;
const DEVICE: usize = 0x80;
const FENCE: usize = 0xC0;
const RAISE: usize = 0x120;
const WAIT: usize = 0x140;
const RAISED_TO: usize = 0x170;
const ALLOCATE: usize = 0x180;
const ALLOCATION: usize = 0x1E0;
const LOCK: usize = 0x240;
const FENCE_PLACE: usize = 0x260;
pub(super) const MEMORY_PLACE: usize = 0x270;
const FENCE_READ: usize = 0x280;
const MEMORY_READ: usize = 0x2A0;
const PRIVATE: usize = 0x300;
const WRITTEN: &[u8; 32] = b"written to the card by the guest";

#[test]
fn a_jailed_vmm_shows_a_guest_with_a_card_only_from_memory() {
    let cfg = |frame_memory| MachineConfig {
        gpu_card: Some(GpuCardChoice::Amd),
        frame_sock: Some(r"\\.\pipe\guesthouse-never-made".into()),
        frame_memory,
        ..Default::default()
    };
    assert!(refuse_frames_without_memory(&cfg(None), true).unwrap_err().contains("--frame-memory"));
    refuse_frames_without_memory(&cfg(Some(4)), true).unwrap();
    refuse_frames_without_memory(&cfg(None), false).unwrap();
    refuse_frames_without_memory(&MachineConfig { frame_sock: None, ..cfg(None) }, true).unwrap();
}

/// The numbers of the driver's calls, with the size of what each takes.
fn call(number: u64, size: u64) -> u64 {
    3 << 30 | size << 16 | 0x47 << 8 | number
}

/// Lists the cards, makes a device on the first, a fence that is raised and waited for, and an allocation that it
/// writes to. All with no compiler for the guest: what one call gives goes into the next through a pipe.
///
/// With no `then` it reads and writes the card's memory until somebody ends the machine.
fn use_the_card_and(then: Option<u64>) -> Vec<u8> {
    const REBOOT: u32 = 169;
    const READV: u32 = 19;
    const WRITEV: u32 = 20;
    const FROM_PIPE: u64 = 5;
    const TO_PIPE: u64 = 6;
    use_the_card(|program, at| match then {
        Some(then) => program.call(REBOOT, &[0xfee1_dead, 672_274_793, then]),
        None => {
            let again = program.code.len();
            for place in [FENCE_PLACE, MEMORY_PLACE] {
                program.call(WRITEV, &[TO_PIPE, at + place as u64, 1]);
                program.call(READV, &[FROM_PIPE, at + place as u64, 1]);
            }
            program.jump(again);
        }
    })
}

/// The same with an end of its own, which gets the address of all that the program was told.
pub(super) fn use_the_card(end: impl FnOnce(&mut Program, u64)) -> Vec<u8> {
    const READ: u32 = 0;
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const IOCTL: u32 = 16;
    const PWRITE: u32 = 18;
    const READV: u32 = 19;
    const WRITEV: u32 = 20;
    const FSYNC: u32 = 74;
    const PIPE: u32 = 22;
    const MOUNT: u32 = 165;
    const READ_WRITE: u64 = 2;
    // 0 to 2 are the console.
    const DISK: u64 = 3;
    const CARD: u64 = 4;
    const FROM_PIPE: u64 = 5;
    const TO_PIPE: u64 = 6;
    const MONITORED_FENCE: u32 = 5;
    const VALUE: u64 = 7;

    let mut program = Program::default();
    let (devices, folder) = (program.text("devtmpfs"), program.text("/dev"));
    let (disk, card) = (program.text("/dev/nvme0n1"), program.text("/dev/dxg"));
    let greeting = program.text(GREETING);
    let written = program.bytes(WRITTEN);
    let pipe = program.space(&[0]);

    let private =
        Builder { surfaces: vec![surface(64, 64, 0)], size: 0x1_0000, ..Default::default() }.build();
    let mut data = vec![0; HEARD];
    data[PRIVATE..PRIVATE + private.len()].copy_from_slice(&private);
    let at = program.space(&[0; HEARD / 8]);
    let mut put = |place: usize, bytes: &[u8]| data[place..place + bytes.len()].copy_from_slice(bytes);
    let address = |place: usize| (at + place as u64).to_le_bytes();
    // The list of cards.
    put(0, &(CARDS as u32).to_le_bytes());
    put(8, &address(LIST));
    // The fence, and which of the device's fences to raise and to wait for, to what value.
    put(FENCE + 8, &MONITORED_FENCE.to_le_bytes());
    put(RAISED_TO, &VALUE.to_le_bytes());
    for ask in [RAISE, WAIT] {
        put(ask + 4, &1u32.to_le_bytes());
        put(ask + 8, &address(FENCE + 88));
        put(ask + 16, &address(RAISED_TO));
    }
    // One allocation with its private data.
    put(ALLOCATE + 44, &1u32.to_le_bytes());
    put(ALLOCATE + 48, &address(ALLOCATION));
    put(ALLOCATION + 16, &address(PRIVATE));
    put(ALLOCATION + 24, &(private.len() as u32).to_le_bytes());
    // How much there is at the places that the driver will say.
    put(FENCE_PLACE + 8, &8u64.to_le_bytes());
    put(MEMORY_PLACE + 8, &(WRITTEN.len() as u64).to_le_bytes());
    program.put(at, &data);

    let told = at;
    let at = |place: usize| told + place as u64;
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    program.call(OPEN, &[disk, READ_WRITE]);
    program.call(OPEN, &[card, READ_WRITE]);
    program.call(PIPE, &[pipe]);
    let copy = |program: &mut Program, from: usize, to: usize, bytes: u64| {
        program.call(WRITE, &[TO_PIPE, at(from), bytes]);
        program.call(READ, &[FROM_PIPE, at(to), bytes]);
    };
    program.call(IOCTL, &[CARD, call(0x14, 16), at(0)]);
    copy(&mut program, LIST, DEVICE, 4);
    program.call(IOCTL, &[CARD, call(0x02, 64), at(DEVICE)]);
    for ask in [FENCE, RAISE, WAIT, ALLOCATE, LOCK] {
        copy(&mut program, DEVICE + 12, ask, 4);
    }
    program.call(IOCTL, &[CARD, call(0x10, 96), at(FENCE)]);
    program.call(IOCTL, &[CARD, call(0x31, 32), at(RAISE)]);
    // Goes on once the host has told the driver that the fence got there.
    program.call(IOCTL, &[CARD, call(0x3a, 40), at(WAIT)]);
    // Reads the fence where the driver put it into the program's memory.
    copy(&mut program, FENCE + 24, FENCE_PLACE, 8);
    program.call(WRITEV, &[TO_PIPE, at(FENCE_PLACE), 1]);
    program.call(READ, &[FROM_PIPE, at(FENCE_READ), 8]);

    program.call(IOCTL, &[CARD, call(0x06, 72), at(ALLOCATE)]);
    copy(&mut program, ALLOCATION, LOCK + 4, 4);
    program.call(IOCTL, &[CARD, call(0x25, 24), at(LOCK)]);
    copy(&mut program, LOCK + 16, MEMORY_PLACE, 8);
    program.call(WRITE, &[TO_PIPE, written, WRITTEN.len() as u64]);
    program.call(READV, &[FROM_PIPE, at(MEMORY_PLACE), 1]);
    program.call(WRITEV, &[TO_PIPE, at(MEMORY_PLACE), 1]);
    program.call(READ, &[FROM_PIPE, at(MEMORY_READ), WRITTEN.len() as u64]);

    program.call(PWRITE, &[DISK, at(0), HEARD as u64, 0]);
    program.call(FSYNC, &[DISK]);
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    end(&mut program, told);
    program.elf()
}

pub fn with_the_stand_in(cfg: &mut MachineConfig) {
    cfg.no_net = true;
    cfg.gpu_card = Some(GpuCardChoice::StandIn);
}

/// Whoever started the VMM is told by this line why it ended, and may start it again without the card.
#[test]
fn a_machine_whose_card_cant_be_opened_ends_before_its_guest_runs() {
    if WhpPartition::available().is_err() {
        skipped("no hypervisor");
        return;
    }
    in_a_folder(|place| {
        let file = |name: &str| place.folder.join(name);
        std::fs::write(file("code.fd"), firmware()).unwrap();
        std::fs::write(file("vars.fd"), [0xff; 4096]).unwrap();
        let mut cfg = MachineConfig {
            cpus: 1,
            memory_mb: 64,
            code_path: file("code.fd"),
            vars_path: file("vars.fd"),
            gpu_card_at: Some(PciBdf::new(11, 0, 0)),
            ..MachineConfig::default()
        };
        with_the_stand_in(&mut cfg);
        let said = WindowsMachine::new(&cfg).err().expect("no machine");
        let why = "this PC has no AMD graphics at 0b:00.0, but at 03:00.0";
        assert_eq!(said, format!("the guest can't have the graphics card: {why}"));
    });
}

pub(super) fn wait_until(machine: &WindowsMachine, mut so: impl FnMut() -> bool) {
    while !so() {
        assert!(machine.vcpus.status().exit_reason.is_none(), "the guest ended before");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Twice, as the second guest has to find the card as the first did, which left all it made.
#[test]
fn linux_uses_the_card_with_its_own_driver_and_again_after_a_restart() {
    in_a_folder(|place| uses_the_card_twice(place, with_the_stand_in));
}

pub fn uses_the_card_twice(place: Place, with_a_card: impl FnOnce(&mut MachineConfig)) {
    let programs = [Some(RESTART), Some(POWER_OFF)].map(use_the_card_and);
    let is_linux = |machine: &WindowsMachine, _: &File| {
        let card = machine.gpu_card.as_ref().unwrap();
        let render = card.render();
        wait_until(machine, || render.guest_is_linux() && card.sees_the_pc());
    };
    let Some((log, _, heard)) = boot_in(place, with_a_card, &programs, is_linux) else { return };
    // Its driver says so there when a call goes wrong.
    assert!(!log.contains("dxgk: "), "{log}");
    let number = |at: usize| u32_at(&heard, at).unwrap();
    assert_eq!(number(0), 1, "one card\n{log}");
    for (what, at) in
        [("card", LIST), ("device", DEVICE + 12), ("fence", FENCE + 88), ("allocation", ALLOCATION)]
    {
        assert_ne!(number(at), 0, "no {what}\n{log}");
    }
    // The first is written by a process on the host and read by the guest, the second by the guest alone.
    assert_eq!(u64_at(&heard, FENCE_READ), Ok(7), "{log}");
    assert_eq!(heard[MEMORY_READ..][..WRITTEN.len()], *WRITTEN, "{log}");
}

/// The guest goes on reading and writing memory of a process that is gone. That may harm neither the VMM nor the
/// rest of the guest, and the memory has to go from the guest without a word from it.
#[test]
fn a_program_whose_process_dies_under_it_leaves_the_guest_running() {
    let ended = boot_changed(with_the_stand_in, &[use_the_card_and(None)], |machine, console| {
        let greeted = || String::from_utf8_lossy(&all_of(console)).contains(GREETING.trim_end());
        wait_until(machine, greeted);
        let card = machine.gpu_card.as_ref().unwrap();
        let program = ProgramId(0x4000_0100);
        assert_eq!(card.shown(), 2, "the fence and the allocation");
        // SAFETY: the number is of a process that this test's machine started, and that is still there.
        unsafe {
            let process = OpenProcess(PROCESS_TERMINATE, 0, card.process_number(program).unwrap());
            assert!(!process.is_null() && TerminateProcess(process, 7) != 0);
            CloseHandle(process);
        }
        wait_until(machine, || card.shown() == 0);
        // It still turns in its loop, with nothing there any more.
        std::thread::sleep(Duration::from_millis(500));
        assert!(machine.vcpus.status().exit_reason.is_none());
        machine.vcpus.request_shutdown(ExitReason::PowerOff);
    });
    if let Some((log, took, _)) = ended {
        assert!(!log.contains("Kernel panic"), "{log}");
        println!("{took:?}");
    }
}
