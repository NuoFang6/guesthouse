// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest's program is at the card's memory when that goes, with the wide moves that a graphics program uses.

use guesthouse_gpupv::ProgramId;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_TERMINATE, PROCESS_VM_OPERATION, PROCESS_VM_WRITE, TerminateProcess,
};

use super::gpu_card::{MEMORY_PLACE, use_the_card, wait_until, with_the_stand_in};
use super::*;

/// Each with rax as the address. The writes leave the first bytes alone.
const MOVES: [(&str, &[u8]); 4] = [
    ("movdqu xmm0, [rax]", &[0xf3, 0x0f, 0x6f, 0x00]),
    ("movdqu [rax + 32], xmm0", &[0xf3, 0x0f, 0x7f, 0x40, 0x20]),
    ("vmovdqu ymm0, [rax]", &[0xc5, 0xfe, 0x6f, 0x00]),
    ("vmovdqu [rax + 32], ymm0", &[0xc5, 0xfe, 0x7f, 0x40, 0x20]),
];

/// Repeats the move for as long as what it wrote is there, and turns the machine off once it reads zeroes. Hardly
/// ever is it at the one plain move when the memory goes.
fn repeat(program: &mut Program, told: u64, wide: &[u8]) {
    const REBOOT: u32 = 169;
    const TIMES: u32 = 1 << 16;
    let code = &mut program.code;
    code.extend_from_slice(&[0x48, 0xb8]); // mov rax, the place of the address
    code.extend_from_slice(&(told + MEMORY_PLACE as u64).to_le_bytes());
    code.extend_from_slice(&[0x48, 0x8b, 0x00]); // mov rax, [rax]
    let again = code.len();
    code.push(0xb9); // mov ecx
    code.extend_from_slice(&TIMES.to_le_bytes());
    let once_more = code.len();
    code.extend_from_slice(wide);
    code.extend_from_slice(&[0xff, 0xc9]); // dec ecx
    code.extend_from_slice(&[0x75, (once_more as i32 - (code.len() + 2) as i32) as u8]); // jnz
    code.extend_from_slice(&[0x48, 0x83, 0x38, 0x00]); // cmp qword [rax], 0
    code.extend_from_slice(&[0x74, 5]); // je, over the jump
    program.jump(again);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, POWER_OFF]);
}

/// A guest that is at the card's memory for as long as it has that, and turns the machine off then.
pub(super) fn at_it_until_it_is_gone() -> Vec<u8> {
    let (_, wide) = MOVES[0];
    use_the_card(|program, told| repeat(program, told, wide))
}

/// The guest goes on, finds zeroes, and ends by itself.
fn goes_on_without(take: impl Fn(&WindowsMachine)) {
    for (name, wide) in MOVES {
        println!("{name}");
        let program = use_the_card(|program, told| repeat(program, told, wide));
        let ended = boot_changed(with_the_stand_in, &[program], |machine, console| {
            let greeted = || String::from_utf8_lossy(&all_of(console)).contains(GREETING.trim_end());
            wait_until(machine, greeted);
            // It's at its moves by then.
            std::thread::sleep(Duration::from_millis(200));
            assert!(machine.vcpus.status().exit_reason.is_none(), "{name}: it ended with the memory there");
            take(machine);
        });
        let Some((log, ..)) = ended else { return };
        assert!(!log.contains("Kernel panic"), "{name}: {log}");
    }
}

/// Ends the process of the guest's program, once that has so much more memory.
fn end_with(machine: &WindowsMachine, more: usize) {
    let card = machine.gpu_card.as_ref().unwrap();
    let number = card.process_number(ProgramId(0x4000_0100)).unwrap();
    let bytes = vec![1u8; more];
    // SAFETY: the number is of a process that this test's machine started, and that is still there. What is written is
    // as long as the new memory in it.
    unsafe {
        let rights = PROCESS_TERMINATE | PROCESS_VM_OPERATION | PROCESS_VM_WRITE;
        let process = OpenProcess(rights, 0, number);
        assert!(!process.is_null());
        if more > 0 {
            let kind = MEM_COMMIT | MEM_RESERVE;
            let at = VirtualAllocEx(process, std::ptr::null(), more, kind, PAGE_READWRITE);
            assert!(!at.is_null(), "{}", std::io::Error::last_os_error());
            let from = bytes.as_ptr().cast();
            assert!(WriteProcessMemory(process, at, from, more, std::ptr::null_mut()) != 0);
        }
        assert!(TerminateProcess(process, 7) != 0);
        CloseHandle(process);
    }
}

#[test]
fn wide_moves_go_on_when_the_programs_process_ends() {
    goes_on_without(|machine| end_with(machine, 0));
}

/// It takes Windows a while to clear that away. The shown memory may be gone long before the process is.
#[test]
fn wide_moves_go_on_while_a_large_process_ends() {
    goes_on_without(|machine| end_with(machine, 1 << 30));
}

#[test]
fn wide_moves_go_on_when_the_guest_loses_the_card() {
    goes_on_without(|machine| machine.gpu_card.as_ref().unwrap().take_away());
}
