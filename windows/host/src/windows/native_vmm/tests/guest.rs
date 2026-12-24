//! The only program of a Linux guest, for tests that need one. The service's tests build theirs with it too.

/// The line the disk starts with.
pub const ON_THE_DISK: &str = "guesthouse: this was on the disk\n";
/// What the guest writes to it, and where.
pub const WRITTEN: &str = "guesthouse: and this is the guest's";
pub const WRITES_AT: usize = 512;

pub fn disk() -> Vec<u8> {
    let mut disk = ON_THE_DISK.as_bytes().to_vec();
    disk.resize(1 << 20, 0);
    disk
}

/// Where the program is in memory, and in it what its calls read and write, a page further.
const BASE: u64 = 0x40_0000;
const DATA: u64 = 0x1000;
const HEADERS: u64 = 64 + 56;
/// Where a program finds its data.
pub const DATA_AT: u64 = BASE + DATA;

/// The code of Linux' system calls for x86-64 one after the other, whatever each returns.
pub fn calls(calls: &[(u32, &[u64])]) -> Vec<u8> {
    // mov into rdi, rsi, rdx, r10 and r8
    const INTO: [[u8; 2]; 5] = [[0x48, 0xbf], [0x48, 0xbe], [0x48, 0xba], [0x49, 0xba], [0x49, 0xb8]];
    let mut code = Vec::new();
    for (number, arguments) in calls {
        for (into, argument) in INTO.iter().zip(*arguments) {
            code.extend(into);
            code.extend(argument.to_le_bytes());
        }
        code.push(0xb8); // mov eax
        code.extend(number.to_le_bytes());
        code.extend([0x0f, 0x05]); // syscall
    }
    code
}

/// A program that starts with `code`, and has `data` at [`DATA_AT`].
pub fn program(code: &[u8], data: &[u8]) -> Vec<u8> {
    let size = DATA + data.len() as u64;
    let mut elf = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    let words =
        |elf: &mut Vec<u8>, words: &[u64]| elf.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    // A program for x86-64, version 1.
    elf.extend([2, 0, 62, 0, 1, 0, 0, 0]);
    words(&mut elf, &[BASE + HEADERS, 64, 0]);
    // No flags, the headers' sizes, and one part to load, which may be read, written and run.
    elf.extend([0, 0, 0, 0, 64, 0, 56, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    elf.extend([1, 0, 0, 0, 7, 0, 0, 0]);
    words(&mut elf, &[0, BASE, BASE, size, size, DATA]);
    elf.extend(code);
    assert!(elf.len() as u64 <= DATA);
    elf.resize(DATA as usize, 0);
    elf.extend(data);
    elf
}

/// Says what is at the start of the disk, writes something behind that, and turns the machine off.
pub fn reads_and_writes() -> Vec<u8> {
    reads_and_writes_to("/dev/vda")
}

/// The same with this disk, or one of its partitions.
pub fn reads_and_writes_to(disk: &str) -> Vec<u8> {
    let [read, write, open, seek, sync, mount, reboot] = [0, 1, 2, 8, 74, 165, 169];
    const POWER_OFF: u64 = 0x4321_fedc;
    // 0 to 2 are the console.
    const CONSOLE: u64 = 1;
    const DISK: u64 = 3;
    let mut data = Vec::new();
    let mut name = |text: &str| {
        let at = DATA_AT + data.len() as u64;
        data.extend(text.as_bytes());
        data.push(0);
        at
    };
    let (devices, folder, disk) = (name("devtmpfs"), name("/dev"), name(disk));
    // As long as what is read into it.
    let (room, written) = (name(&" ".repeat(ON_THE_DISK.len())), name(WRITTEN));
    let code = calls(&[
        (mount, &[devices, folder, devices, 0, 0]),
        (open, &[disk, 2]),
        (read, &[DISK, room, ON_THE_DISK.len() as u64]),
        (write, &[CONSOLE, room, ON_THE_DISK.len() as u64]),
        (seek, &[DISK, WRITES_AT as u64, 0]),
        (write, &[DISK, written, WRITTEN.len() as u64]),
        (sync, &[DISK]),
        (reboot, &[0xfee1_dead, 672_274_793, POWER_OFF]),
    ]);
    program(&code, &data)
}

/// What [`waits`] says.
pub const WAITING: &str = "guesthouse: waiting\n";

/// Says so, and does nothing for ever.
pub fn waits() -> Vec<u8> {
    let [write, pause] = [1, 34];
    program(&calls(&[(write, &[1, DATA_AT, WAITING.len() as u64]), (pause, &[])]), WAITING.as_bytes())
}

/// A `cpio` archive, as Linux unpacks into its first file system, with the program in it as `/init`.
pub fn initrd(program: Vec<u8>) -> Vec<u8> {
    let mut archive = Vec::new();
    for (name, mode, contents) in [("init", 0o100_755, program), ("TRAILER!!!", 0, Vec::new())] {
        let fields = [1, mode, 0, 0, 1, 0, contents.len(), 0, 0, 0, 0, name.len() + 1, 0];
        archive.extend(b"070701");
        archive.extend(fields.iter().flat_map(|field| format!("{field:08x}").into_bytes()));
        archive.extend(name.as_bytes());
        archive.push(0);
        archive.resize(archive.len().next_multiple_of(4), 0);
        archive.extend(contents);
        archive.resize(archive.len().next_multiple_of(4), 0);
    }
    archive
}
