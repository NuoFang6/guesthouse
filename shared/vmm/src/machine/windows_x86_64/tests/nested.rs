// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that runs a guest: Linux loads its KVM, and has it run a few instructions that say something.
//!
//! WSL's kernel has KVM as modules. They come beside it, in an ext4 file system that the guest reads as a disk.

use super::*;
use crate::hypervisor::whp::host_is_amd;

/// What the inner guest says. Nobody else has these words.
const INNER: &str = "guesthouse: a guest in a guest\n";

/// The file system with the modules of WSL's kernel, and the folder in it that has the name of that kernel.
fn modules() -> Option<(PathBuf, String)> {
    let kernel = kernel()?;
    let disk = kernel.with_file_name("artifacts.vhd");
    let image = std::fs::read(kernel).unwrap();
    // As Linux' boot protocol has it: `kernel_version` says where the text with the release begins.
    let at = 0x200 + usize::from(u16::from_le_bytes([image[0x20e], image[0x20f]]));
    let release = image[at..].split(|&byte| byte == b' ').next()?;
    disk.is_file().then(|| (disk, String::from_utf8_lossy(release).into_owned()))
}

/// The last page below 4 GiB, where a processor starts, 16 bytes before its end. It writes [`INNER`] to a port, a
/// letter at a time, and then dots for as long as it's let.
fn inner_guest() -> Vec<u8> {
    #[rustfmt::skip]
    let code = [
        0xbe, 0x00, 0xf8,           // mov si, 0xf800
        0xb9, INNER.len() as u8, 0, // mov cx, its length
        0xba, 0xf8, 0x03,           // mov dx, 0x3f8
        0x2e, 0xac,                 // next: lodsb al, cs:[si]
        0xee,                       // out dx, al
        0xe2, 0xfb,                 // loop next
        0xb0, b'.',                 // mov al, '.'
        0x66, 0xb9, 0, 0, 0, 4,     // again: mov ecx, 1 << 26
        0x66, 0x49,                 // wait: dec ecx
        0x75, 0xfc,                 // jnz wait
        0xee,                       // out dx, al
        0xeb, 0xf3,                 // jmp again
    ];
    let mut page = vec![0xf4; 4096];
    page[..code.len()].copy_from_slice(&code);
    page[0x800..0x800 + INNER.len()].copy_from_slice(INNER.as_bytes());
    page[0xff0..0xff3].copy_from_slice(&[0xe9, 0x0d, 0xf0]); // jmp 0xf000
    page
}

/// Loads KVM from the third disk, runs [`inner_guest`] in it and writes [`GREETING`]. Then it ends as `then` says, or
/// goes on running the inner guest if that is nothing. Without KVM all calls on it fail, and nothing of the inner
/// guest is written.
fn runs_a_guest_and(release: &str, then: Option<u64>) -> Vec<u8> {
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const MMAP: u32 = 9;
    const IOCTL: u32 = 16;
    const MKDIR: u32 = 83;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    const FINIT_MODULE: u32 = 313;
    const KVM_CREATE_VM: u64 = 0xae01;
    const KVM_CREATE_VCPU: u64 = 0xae41;
    const KVM_SET_USER_MEMORY_REGION: u64 = 0x4020_ae46;
    const KVM_SET_TSS_ADDR: u64 = 0xae47;
    const KVM_RUN: u64 = 0xae80;
    const READ_ONLY: u64 = 1;
    const READ_WRITE: u64 = 2;
    const SHARED_AND_FIXED: u64 = 0x11;
    // 0 to 2 are the console, and 3 to 5 the modules.
    const KVM: u64 = 6;
    const VM: u64 = 7;
    const PROCESSOR: u64 = 8;
    /// Where the program sees why the processor left its guest. What that wrote to a port is in the second page.
    const EXIT: u64 = 0x2000_0000;

    let mut program = Program::default();
    // First, as it has to begin with a page.
    let page = program.bytes(&inner_guest());
    assert_eq!(page % 4096, 0);
    let region = program.space(&[0, 0xffff_f000, 4096, page]);
    let [devices, dev, disk, ext4, mnt, none, kvm] =
        ["devtmpfs", "/dev", "/dev/vdb", "ext4", "/mnt", "", "/dev/kvm"].map(|text| program.text(text));
    let greeting = program.text(GREETING);
    program.call(MOUNT, &[devices, dev, devices, 0, 0]);
    program.call(MKDIR, &[mnt, 0o755]);
    program.call(MOUNT, &[disk, mnt, ext4, READ_ONLY, 0]);
    let vendor = if host_is_amd() { "kvm-amd" } else { "kvm-intel" };
    for (file, module) in
        (3..).zip(["virt/lib/irqbypass", "arch/x86/kvm/kvm", &format!("arch/x86/kvm/{vendor}")])
    {
        let path = program.text(&format!("/mnt/{release}/modules/kernel/{module}.ko"));
        program.call(OPEN, &[path, 0]);
        program.call(FINIT_MODULE, &[file, none, 0]);
    }
    program.call(OPEN, &[kvm, READ_WRITE]);
    program.call(IOCTL, &[KVM, KVM_CREATE_VM, 0]);
    program.call(IOCTL, &[VM, KVM_SET_TSS_ADDR, 0xfffb_d000]);
    program.call(IOCTL, &[VM, KVM_SET_USER_MEMORY_REGION, region]);
    program.call(IOCTL, &[VM, KVM_CREATE_VCPU, 0]);
    program.call(MMAP, &[EXIT, 0x3000, 3, SHARED_AND_FIXED, PROCESSOR, 0]);
    let next_letter = |program: &mut Program| {
        program.call(IOCTL, &[PROCESSOR, KVM_RUN, 0]);
        program.call(WRITE, &[1, EXIT + 0x1000, 1]);
    };
    for _ in 0..INNER.len() {
        next_letter(&mut program);
    }
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    match then {
        Some(then) => program.call(REBOOT, &[0xfee1_dead, 672_274_793, then]),
        None => {
            let again = program.here();
            next_letter(&mut program);
            program.jump(again);
        }
    }
    program.elf()
}

/// What the guest wrote, or `None` where it can't be tried.
fn boot_with_kvm(
    nested: bool,
    ends: &[Option<u64>],
    meanwhile: impl FnOnce(&WindowsMachine, &File),
) -> Option<String> {
    let Some((disk, release)) = modules().filter(|_| can_run()) else {
        skipped("no hypervisor, or WSL's kernel or its modules aren't there");
        return None;
    };
    let programs: Vec<_> = ends.iter().map(|&then| runs_a_guest_and(&release, then)).collect();
    let change = |cfg: &mut MachineConfig| {
        plain(HypervMode::Off, "")(cfg);
        cfg.nested = nested;
        cfg.disks.push(DiskSpec {
            read_only: true,
            controller: Some(DiskController::Virtio),
            ..DiskSpec::from_path(disk)
        });
    };
    boot_changed(change, &programs, meanwhile).map(|(log, ..)| log)
}

/// Whether this PC's Windows lets a guest do that.
fn can_nest() -> bool {
    WhpPartition::can_nest().inspect_err(|err| skipped(&err.to_string())).is_ok()
}

#[test]
fn linux_runs_a_guest_of_its_own_also_after_a_restart() {
    if !can_nest() {
        return;
    }
    let Some(log) = boot_with_kvm(true, &[Some(RESTART), Some(POWER_OFF)], |_, _| ()) else { return };
    assert_eq!(log.matches(INNER.trim_end()).count(), 2, "{log}");
}

/// Whether one of the processors is in the inner guest. All of them have to be paused.
fn is_in_the_inner_guest(machine: &WindowsMachine) -> bool {
    /// `WHvX64RegisterNestedGuestState`, which the bindings don't have.
    const STATE: i32 = 0x5050;
    const GUEST_MODE: u64 = 1 << 1;
    let partition = machine.vcpus.partition();
    (0..partition.num_vcpus()).any(|vp| {
        // SAFETY: every bit pattern is a valid number.
        unsafe { partition.registers(vp, &[STATE]).unwrap()[0].Reg64 & GUEST_MODE != 0 }
    })
}

/// Pauses the machine while one of its processors is in the inner guest.
fn pause_in_the_inner_guest(machine: &WindowsMachine) {
    // It is there nearly all the time, and in between Linux has something to do.
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(50));
        machine.vcpus.stop().unwrap();
        if is_in_the_inner_guest(machine) {
            return;
        }
        machine.vcpus.cont().unwrap();
    }
    panic!("no processor was in the inner guest");
}

/// The dots that the inner guest has written, which nothing else ends a line with.
fn dots(console: &File) -> usize {
    let log = String::from_utf8_lossy(&all_of(console)).into_owned();
    log.rsplit(GREETING.trim_end()).next().unwrap().matches('.').count()
}

/// Nobody in either guest has a chance to put anything away before the reset.
#[test]
fn a_guest_in_a_guest_goes_on_after_a_pause_and_ends_at_a_reset() {
    if !can_nest() {
        return;
    }
    let log = boot_with_kvm(true, &[None, Some(POWER_OFF)], |machine, console| {
        while !String::from_utf8_lossy(&all_of(console)).contains(GREETING.trim_end()) {
            assert!(machine.vcpus.status().exit_reason.is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
        pause_in_the_inner_guest(machine);
        // What it wrote just before may still be on its way.
        std::thread::sleep(Duration::from_millis(100));
        let before = dots(console);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(dots(console), before, "it is paused");
        machine.vcpus.cont().unwrap();
        while dots(console) < before + 5 {
            assert!(machine.vcpus.status().exit_reason.is_none(), "it doesn't go on");
            std::thread::sleep(Duration::from_millis(5));
        }
        pause_in_the_inner_guest(machine);
        machine.vcpus.request_reset(WhpResetCause::Host);
        machine.vcpus.cont().unwrap();
    });
    let Some(log) = log else { return };
    assert_eq!(log.matches(INNER.trim_end()).count(), 2, "{log}");
}

#[test]
fn linux_without_the_switch_has_no_kvm() {
    let Some(log) = boot_with_kvm(false, &[Some(POWER_OFF)], |_, _| ()) else { return };
    assert!(!log.contains("a guest in a guest"), "{log}");
    let why = if host_is_amd() { "SVM not supported by CPU" } else { "VMX not supported by CPU" };
    assert!(log.contains(why), "the module was loaded and said why it can't: {log}");
}
