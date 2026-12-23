// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Linux reads 4 KiB at a time, one after the other and past its cache, so that each read is a wakeup of the disk's
//! thread and an interrupt, and an exit for each time that the guest has to tell the device something.
//! `GUESTHOUSE_TEST_READS` reads more often than the test needs, and it prints how fast that went.

use super::*;

const PIECE: u32 = 4096;
const READ_ONLY_PAST_THE_CACHE: u64 = 0x4000;

/// Copies the virtio disk to the NVMe disk as [`run`] expects it, reads `count` pieces of each and turns the
/// machine off.
fn copy_and_read(count: u32) -> Vec<u8> {
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const SENDFILE: u32 = 40;
    const FSYNC: u32 = 74;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    let mut program = Program::default();
    let (devices, folder) = (program.text("devtmpfs"), program.text("/dev"));
    let (from, to) = (program.text("/dev/vda"), program.text("/dev/nvme0n1"));
    let greeting = program.text(GREETING);
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    program.call(OPEN, &[from, 0]);
    program.call(OPEN, &[to, 2]);
    program.call(SENDFILE, &[4, 3, 0, DISK as u64]);
    program.call(FSYNC, &[4]);
    for (disk, file) in [(from, 5u32), (to, 6)] {
        program.call(OPEN, &[disk, READ_ONLY_PAST_THE_CACHE]);
        program.read_pieces(file, count);
    }
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, POWER_OFF]);
    program.elf()
}

impl Program {
    /// Reads `count` pieces of an open disk, each 17 pieces after the last, onto the stack.
    fn read_pieces(&mut self, file: u32, count: u32) {
        const PREAD: u32 = 17;
        let mut code = vec![0x41, 0xbc]; // mov r12d, count
        code.extend(count.to_le_bytes());
        code.extend([0x45, 0x31, 0xed]); // xor r13d, r13d
        let again = code.len();
        code.push(0xbf); // mov edi, file
        code.extend(file.to_le_bytes());
        code.extend([0x48, 0x8d, 0xb4, 0x24]); // lea rsi, [rsp - 0x4000]
        code.extend((-0x4000i32).to_le_bytes());
        code.extend([0x48, 0x81, 0xe6]); // and rsi, -4096
        code.extend((-4096i32).to_le_bytes());
        code.push(0xba); // mov edx, PIECE
        code.extend(PIECE.to_le_bytes());
        code.extend([0x4d, 0x89, 0xea, 0xb8]); // mov r10, r13; mov eax, PREAD
        code.extend(PREAD.to_le_bytes());
        code.extend([0x0f, 0x05, 0x41, 0x81, 0xc5]); // syscall; add r13d, 17 pieces
        code.extend((17 * PIECE).to_le_bytes());
        code.extend([0x41, 0x81, 0xe5]); // and r13d, the last piece of the disk
        code.extend((DISK as u32 - PIECE).to_le_bytes());
        code.extend([0x41, 0xff, 0xcc, 0x0f, 0x85]); // dec r12d; jnz again
        let back = again as i32 - (code.len() as i32 + 4);
        code.extend(back.to_le_bytes());
        self.code.extend(code);
    }
}

/// How long the middle eight tenths of the pieces took, seen from the disk's count of read bytes.
fn time(before: u64, count: u32, read: impl Fn() -> u64) -> Option<Duration> {
    let end = Instant::now() + Duration::from_secs(60);
    let when = |tenths: u64| {
        while read() < before + u64::from(count) * u64::from(PIECE) * tenths / 10 {
            if Instant::now() > end {
                return None;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        Some(Instant::now())
    };
    let started = when(1)?;
    Some(when(9)? - started)
}

#[test]
fn linux_tells_the_disks_less_than_it_asks_of_them() {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};

    let count = std::env::var("GUESTHOUSE_TEST_READS").map_or(2000, |n| n.parse().unwrap());
    run(HypervMode::Off, "", &[copy_and_read(count)], |machine, _| {
        let blk = &machine.board.blk_devices[0];
        let nvme = machine.board.nvme_primary.iter().chain(&machine.board.nvme_extras).next().unwrap();
        // Each time that a thread went to sleep without having found anything, the guest has to tell it once. How often
        // that is goes by how busy the PC is.
        let slept = || machine.mem.looks.gave_up.load(SeqCst);
        let told = || (blk.notified.load(Relaxed), nvme.register_doorbells() as u32);
        // The whole disk is read once before, for the copy.
        let copied = time(0, DISK as u32 / PIECE, || blk.rd_bytes()).map(|_| (slept(), told()));
        let (slept_before, before) = copied.expect("the copy");
        let virtio = time(DISK as u64, count, || blk.rd_bytes()).expect("the reads of the virtio disk");
        let (notified, slept_between, between) = (told().0 - before.0, slept(), told());
        let nvme_took = time(0, count, || nvme.rd_bytes()).expect("the reads of the NVMe disk");
        let (doorbells, slept_after) = (told().1 - between.1, slept());
        for (name, took) in [("virtio", virtio), ("NVMe", nvme_took)] {
            let each = took / (count * 8 / 10);
            eprintln!("{name}: {:.0} reads a second, {each:.1?} each", 1.0 / each.as_secs_f64());
        }
        eprintln!("{count} reads of each: {notified} notifications, {doorbells} doorbells");
        // Without a look it is one for each read, and without shadow doorbells one more for each completion.
        let few = count / 20;
        assert!(
            notified <= slept_between - slept_before + few && doorbells <= slept_after - slept_between + few
        );
    });
}
