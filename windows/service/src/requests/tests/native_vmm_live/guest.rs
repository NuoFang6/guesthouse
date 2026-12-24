//! The guest: a real Linux kernel, and one program that shows what it's typed, keeps it on the disk, and
//! answers on the network.

use super::build::{DATA_AT, calls, initrd, program};
use std::net::Ipv4Addr;

pub const WIDTH: u32 = 800;
pub const HEIGHT: u32 = 600;
/// What of the picture the console draws on: whole lines of 16.
pub const DRAWN: u32 = HEIGHT / 16 * 16;
/// Memory that Linux leaves alone, for the picture. The kernel is far below it, and its files are above.
const PICTURE: u32 = 0x1000_0000;
const COMMAND_LINE: &str = "console=ttyS0 panic=-1 quiet nokaslr memmap=16M$0x10000000";

pub fn command_line() -> String {
    COMMAND_LINE.into()
}

/// What it says once it answers on the network, on [`PORT`].
pub const LISTENS: &str = "guesthouse: the guest listens";
/// What it answers there, before its card's address.
pub const ANSWER: &str = "guesthouse: the guest answers from ";
pub const PORT: u16 = 22;

/// Clears the screen in a colour, by the number of it that is typed.
const COLOUR: &[u8] = b"\x1b[?25l\x1b[44m\x1b[2J\x1b[H";
const NUMBER_AT: u64 = 9;

pub fn jump(opcode: &[u8], distance: i64) -> Vec<u8> {
    [opcode, &i32::try_from(distance).unwrap().to_le_bytes()].concat()
}

/// `code` again and again.
pub fn forever(mut code: Vec<u8>) -> Vec<u8> {
    const JUMP: usize = 5;
    let back = -((code.len() + JUMP) as i64);
    code.extend(jump(&[0xe9], back));
    code
}

/// The files of a guest whose screen is blue at first, or as the disk has it. A number and Enter give it
/// another colour, which it keeps on the disk.
pub fn files() -> Vec<u8> {
    let [write, open, close, ioctl, pread, pwrite] = [1, 2, 3, 16, 17, 18];
    let [readv, socket, accept, bind, listen, fork] = [19, 41, 43, 49, 50, 57];
    let [sync, mount] = [74, 165];
    const CONSOLE: u64 = 1;
    const DISK: u64 = 3;
    const SCREEN: u64 = 4;
    const LISTENER: u64 = 5;
    const VISITOR: u64 = 6;
    let [set_flags, set_address, set_mask, get_card] = [0x8914, 0x8916, 0x891c, 0x8927];

    let mut data = Vec::new();
    let mut keep = |bytes: &[u8]| {
        data.resize(data.len().next_multiple_of(8), 0);
        let at = DATA_AT + data.len() as u64;
        data.extend(bytes);
        at
    };
    let [devices, folder] = [&b"devtmpfs\0"[..], b"/dev\0"].map(&mut keep);
    let [disk, screen] = [&b"/dev/vda\0"[..], b"/dev/tty1\0"].map(&mut keep);
    let length = COLOUR.len() as u64;
    let (colour, kept, rest) = (keep(COLOUR), keep(&[0; COLOUR.len()]), keep(&[0; 256]));
    // Of a line, its first byte and all the others.
    let pieces: Vec<u8> =
        [colour + NUMBER_AT, 1, rest, 256].iter().flat_map(|word: &u64| word.to_le_bytes()).collect();
    let pieces = keep(&pieces);

    let address = |port: u16, address: [u8; 4]| {
        let mut raw = [0; 16];
        raw[0] = 2;
        raw[2..4].copy_from_slice(&port.to_be_bytes());
        raw[4..8].copy_from_slice(&address);
        raw
    };
    let card = |rest: [u8; 16]| [&b"eth0\0\0\0\0\0\0\0\0\0\0\0\0"[..], &rest, &[0; 8]].concat();
    let own = keep(&card(address(0, Ipv4Addr::new(10, 0, 2, 15).octets())));
    let mask = keep(&card(address(0, [255, 255, 255, 0])));
    let up = keep(&card([0x41, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    let ask = keep(&card([0; 16]));
    let anyone = keep(&address(PORT, [0; 4]));
    let (listens, answer) = (keep(format!("{LISTENS}\n").as_bytes()), keep(ANSWER.as_bytes()));

    let start = calls(&[
        (mount, &[devices, folder, devices, 0, 0]),
        (open, &[disk, 2]),
        (open, &[screen, 2]),
        (pread, &[DISK, kept, length, 0]),
        (write, &[SCREEN, colour, length]),
        // Nothing the first time, as the disk is empty.
        (write, &[SCREEN, kept, length]),
        (socket, &[2, 1, 0]),
        (ioctl, &[LISTENER, set_address, own]),
        (ioctl, &[LISTENER, set_mask, mask]),
        (ioctl, &[LISTENER, set_flags, up]),
        (ioctl, &[LISTENER, get_card, ask]),
        (bind, &[LISTENER, anyone, 16]),
        (listen, &[LISTENER, 4]),
        (write, &[CONSOLE, listens, LISTENS.len() as u64 + 1]),
        (fork, &[]),
    ]);
    let answers = forever(calls(&[
        (accept, &[LISTENER, 0, 0]),
        (write, &[VISITOR, answer, ANSWER.len() as u64]),
        (write, &[VISITOR, ask + 18, 6]),
        (close, &[VISITOR]),
    ]));
    let shows = forever(calls(&[
        (readv, &[0, pieces, 2]),
        (write, &[SCREEN, colour, length]),
        (pwrite, &[DISK, colour, length, 0]),
        (sync, &[DISK]),
    ]));
    // The one that has a child, which fork gives the number of, goes on behind what the child does.
    let is_parent = [vec![0x85, 0xc0], jump(&[0x0f, 0x85], answers.len() as i64)].concat();
    initrd(program(&[start, is_parent, answers, shows].concat(), &data))
}

/// The kernel with a screen. Firmware sets one up and tells Linux, and this guest has none. So a few
/// instructions behind the kernel do, which it starts with, and which then put back its own first ones.
///
/// `etc/ramfb` and its description are QEMU's (docs/specs/fw_cfg), and what Linux is told is its
/// `struct screen_info` (Documentation/arch/x86/zero-page).
pub fn with_a_screen(mut kernel: Vec<u8>) -> Vec<u8> {
    const START: usize = 0x200;
    const CODE: usize = 256;
    let sectors = match kernel[0x1f1] {
        0 => 4,
        count => usize::from(count),
    };
    let setup = (sectors + 1) * 512;
    // Where the VMM puts all but the setup.
    let loaded = u32::try_from(u64::from_le_bytes(kernel[0x258..0x260].try_into().unwrap())).unwrap();
    kernel.resize(kernel.len().next_multiple_of(16), 0);
    let behind = kernel.len() - setup;
    let start = loaded + START as u32;
    let code_at = loaded + behind as u32;
    let data_at = code_at + CODE as u32;

    // The data: a description of the picture, the request to read it, what Linux is told, the kernel's first
    // bytes, the start of the file's name, and room for an entry of the directory.
    let [picture, request, told, first, name, entry] = [0, 32, 64, 128, 136, 192].map(|at| data_at + at);
    let mut data = vec![0u8; 256];
    data[4..8].copy_from_slice(&PICTURE.to_be_bytes());
    data[8..12].copy_from_slice(b"42RX");
    data[16..20].copy_from_slice(&WIDTH.to_be_bytes());
    data[20..24].copy_from_slice(&HEIGHT.to_be_bytes());
    data[24..28].copy_from_slice(&(WIDTH * 4).to_be_bytes());
    // Select the file, whose number comes first, and write its 28 bytes.
    data[35] = 0x18;
    data[39] = 28;
    data[44..48].copy_from_slice(&picture.to_be_bytes());
    let screen = &mut data[64..128];
    screen[0x0f] = 0x70; // as from UEFI
    screen[0x12..0x14].copy_from_slice(&(WIDTH as u16).to_le_bytes());
    screen[0x14..0x16].copy_from_slice(&(HEIGHT as u16).to_le_bytes());
    screen[0x16] = 32;
    screen[0x18..0x1c].copy_from_slice(&PICTURE.to_le_bytes());
    screen[0x1c..0x20].copy_from_slice(&(WIDTH * 4 * HEIGHT).to_le_bytes());
    screen[0x24..0x26].copy_from_slice(&(WIDTH as u16 * 4).to_le_bytes());
    // How many bits red, green, blue and nothing have, and where.
    screen[0x26..0x2e].copy_from_slice(&[8, 16, 8, 8, 8, 0, 8, 24]);
    data[128..136].copy_from_slice(&kernel[setup + START..][..8]);
    data[136..144].copy_from_slice(b"etc/ramf");

    let mut code: Vec<u8> = Vec::new();
    let mut add = |bytes: &[u8], address: Option<u32>| {
        code.extend(bytes);
        code.extend(address.into_iter().flat_map(u32::to_le_bytes));
    };
    // Select the directory, and pass over the count in front of it.
    add(&[0xfc, 0x66, 0xba, 0x10, 0x05, 0x66, 0xb8, 0x19, 0x00, 0x66, 0xef], None);
    add(&[0xff, 0xc2, 0xb9, 4, 0, 0, 0, 0xec, 0xe2, 0xfd], None);
    // Read 64 bytes to `entry`, until its name is the one.
    add(&[0xbf], Some(entry));
    add(&[0xb9, 64, 0, 0, 0, 0xec, 0xaa, 0xe2, 0xfc], None);
    add(&[0x48, 0x8b, 0x04, 0x25], Some(name));
    add(&[0x48, 0x3b, 0x04, 0x25], Some(entry + 8));
    add(&[0x75, 0xe0], None);
    // Its number goes into the request, and the request's address to the device.
    add(&[0x66, 0x8b, 0x04, 0x25], Some(entry + 4));
    add(&[0x66, 0x89, 0x04, 0x25], Some(request));
    add(&[0x66, 0xba, 0x14, 0x05, 0x31, 0xc0, 0xef, 0x66, 0xba, 0x18, 0x05], None);
    add(&[0xb8], Some(request.swap_bytes()));
    add(&[0xef], None);
    // Linux finds what it's told where rsi points, and rsi has to stay.
    add(&[0x48, 0x89, 0xf3, 0x48, 0x89, 0xf7], None);
    add(&[0xbe], Some(told));
    add(&[0xb9, 64, 0, 0, 0, 0xf3, 0xa4, 0x48, 0x89, 0xde], None);
    // The kernel's own first bytes, and on with those.
    add(&[0x48, 0x8b, 0x04, 0x25], Some(first));
    add(&[0x48, 0x89, 0x04, 0x25], Some(start));
    add(&[0xb8], Some(start));
    add(&[0xff, 0xe0], None);
    assert!(code.len() <= CODE);
    code.resize(CODE, 0);

    let to_code = jump(&[0xe9], (behind - START) as i64 - 5);
    kernel[setup + START..][..5].copy_from_slice(&to_code);
    kernel.extend(code);
    kernel.extend(data);
    kernel
}
