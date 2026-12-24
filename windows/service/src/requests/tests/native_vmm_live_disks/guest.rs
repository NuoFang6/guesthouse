//! The guest: a real Linux kernel, and one program that goes through a list of things to do with its disk. It makes
//! up what it writes, puts a checksum behind it, and works that out again from what it reads. Nothing on this PC
//! has to look into the disk for that.

use super::super::native_vmm_live::build::{DATA_AT, calls, initrd, program};
use std::collections::HashMap;

pub const MIB: u64 = 1 << 20;

/// Without the kernel's words on a write that failed, which would come in between the program's own lines.
pub const COMMAND_LINE: &str = "console=ttyS0 panic=-1 quiet loglevel=1";

/// A part of the disk, in bytes. Both are whole pages, as the guest's cache is passed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub at: u64,
    pub len: u64,
}

/// The longest piece.
const LONGEST: u64 = 4 * MIB;
const PAGE: u64 = 4096;

/// What a piece says that has only zeros.
pub const NOTHING: &str = "nothing";

/// One thing to do. What a piece is filled with goes by a name of up to 7 letters and by where the piece is, so that
/// one from elsewhere on the disk shows too.
#[derive(Debug, Clone)]
pub enum Do {
    Write(Piece, String),
    /// Has the disk make it zeros, without sending any.
    Empty(Piece),
    Read(Piece),
}

/// What came of it, in the guest's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    /// Its number in the list.
    pub number: usize,
    /// The name that was written or found.
    pub name: String,
    /// `saved` for a write that was flushed too, and `whole` for a piece whose checksum is right.
    pub went: String,
}

const SAYS: &str = "guesthouse: piece ";

/// What a line of the guest's says, if it's one of the program's. One that a killed VMM cut off says nothing.
pub fn said(line: &str) -> Option<Said> {
    let (_, line) = line.split_once(SAYS)?;
    let words: Vec<&str> = line.split_whitespace().collect();
    let [number, name @ .., went] = &words[..] else { return None };
    if !WENT.contains(went) {
        return None;
    }
    Some(Said { number: number.parse().ok()?, name: name.join(" "), went: (*went).to_owned() })
}

/// An entry of the list, as the program has it in memory: what to do, where, how long, and the line that is said of
/// it. The name and how it went are the last two words of that, and the program puts them in.
const ENTRY: usize = 64;
const WRITE: u64 = 1;
const READ: u64 = 2;
const EMPTY: u64 = 3;
/// How it can go.
const WENT: [&str; 6] = ["whole", "broken", "unread", "saved", "refused", "unsaved"];

/// Eight letters, as one word of the processor's.
fn letters(text: &str) -> u64 {
    assert!(text.len() <= 8 && text.is_ascii(), "{text}");
    u64::from_le_bytes(format!("{text:<8}").into_bytes().try_into().unwrap())
}

fn entry(number: usize, what: &Do) -> Vec<u8> {
    let (kind, piece, name) = match what {
        Do::Write(piece, name) => (WRITE, piece, name.as_str()),
        Do::Read(piece) => (READ, piece, ""),
        Do::Empty(piece) => (EMPTY, piece, NOTHING),
    };
    // A longer one would run into how it went.
    assert!(name.len() < 8, "{name}");
    assert!((PAGE..=LONGEST).contains(&piece.len) && (piece.at | piece.len).is_multiple_of(PAGE));
    let mut entry: Vec<u8> = [kind, piece.at, piece.len].iter().flat_map(|word| word.to_le_bytes()).collect();
    entry.extend(format!("{SAYS}{number:05} ").as_bytes());
    entry.extend(letters(name).to_le_bytes());
    entry.resize(ENTRY, b' ');
    entry
}

/// Code with names for places in it.
#[derive(Default)]
struct Code {
    bytes: Vec<u8>,
    places: HashMap<&'static str, usize>,
    jumps: Vec<(usize, &'static str)>,
}

impl Code {
    fn add(&mut self, bytes: &[u8]) {
        self.bytes.extend(bytes);
    }

    /// An instruction with a word of 8 bytes behind it.
    fn with(&mut self, instruction: &[u8], word: u64) {
        self.add(instruction);
        self.add(&word.to_le_bytes());
    }

    fn here(&mut self, name: &'static str) {
        assert!(self.places.insert(name, self.bytes.len()).is_none(), "{name}");
    }

    /// A jump or a call to the place called `name`.
    fn to(&mut self, instruction: &[u8], name: &'static str) {
        self.add(instruction);
        self.jumps.push((self.bytes.len(), name));
        self.add(&[0; 4]);
    }

    fn done(mut self) -> Vec<u8> {
        for (at, name) in self.jumps {
            let distance = self.places[name] as i64 - (at as i64 + 4);
            self.bytes[at..at + 4].copy_from_slice(&i32::try_from(distance).unwrap().to_le_bytes());
        }
        self.bytes
    }
}

const JUMP: &[u8] = &[0xe9];
const CALL: &[u8] = &[0xe8];
const IF_SAME: &[u8] = &[0x0f, 0x84];
const IF_NOT: &[u8] = &[0x0f, 0x85];

/// The files of a guest that does all of `list` in its order, says of each how it went, and turns the machine off.
///
/// A piece starts with its name and its place, and ends with the checksum of all before that.
pub fn files(list: &[Do]) -> Vec<u8> {
    let [write, open, map, control, sync, mount, reboot] = [1, 2, 9, 16, 74, 165, 169];
    const CONSOLE: u64 = 1;
    /// To read and write, past the guest's cache.
    const DIRECT: u64 = 0x4002;
    /// Where the piece at hand is in memory.
    const ROOM: u64 = 0x1000_0000;
    /// Waits until the console has sent everything.
    const DRAIN: u64 = 0x5409;
    const POWER_OFF: u64 = 0x4321_fedc;

    let mut data = b"devtmpfs\0/dev\0/dev/vda\0".to_vec();
    let [devices, folder, disk] = [0, 9, 14].map(|at| DATA_AT + at);
    data.resize(ENTRY, 0);
    let entries = DATA_AT + data.len() as u64;
    data.extend(list.iter().enumerate().flat_map(|(number, what)| entry(number, what)));
    data.extend([0; 8]);

    let mut code = Code::default();
    code.add(&calls(&[
        (mount, &[devices, folder, devices, 0, 0]),
        // The first after the console's three, so it's number 3.
        (open, &[disk, DIRECT]),
        // To read and write, at this very place, of no file.
        (map, &[ROOM, LONGEST, 3, 0x32, u64::MAX]),
    ]));
    // rbx is at the entry, and rbp at the piece in memory.
    code.with(&[0x48, 0xbb], entries);
    code.with(&[0x48, 0xbd], ROOM);

    code.here("next");
    code.add(&[0x48, 0x8b, 0x03]); // mov rax, [rbx]
    code.add(&[0x85, 0xc0]); // test eax, eax
    code.to(IF_SAME, "end");
    code.add(&[0x83, 0xf8, READ as u8]); // cmp eax, READ
    code.to(IF_SAME, "read");
    code.add(&[0x83, 0xf8, EMPTY as u8]); // cmp eax, EMPTY
    code.to(IF_SAME, "empty");

    // Writes a piece: the name, the place, and numbers that each come of the one before.
    code.add(&[0x48, 0x8b, 0x43, 48]); // mov rax, [rbx+48]
    code.add(&[0x48, 0x89, 0x45, 0]); // mov [rbp], rax
    code.add(&[0x48, 0x8b, 0x53, 8]); // mov rdx, [rbx+8]
    code.add(&[0x48, 0x89, 0x55, 8]); // mov [rbp+8], rdx
    code.add(&[0x48, 0x01, 0xd0]); // add rax, rdx
    code.add(&[0x48, 0x8d, 0x75, 16]); // lea rsi, [rbp+16]
    code.add(&[0x48, 0x8b, 0x4b, 16]); // mov rcx, [rbx+16]
    code.add(&[0x48, 0xc1, 0xe9, 3]); // shr rcx, 3
    code.add(&[0x48, 0x83, 0xe9, 3]); // sub rcx, 3
    code.with(&[0x48, 0xba], 0x5851_f42d_4c95_7f2d); // mov rdx, a factor that comes round to no number early
    code.here("number");
    code.add(&[0x48, 0x0f, 0xaf, 0xc2]); // imul rax, rdx
    code.add(&[0x48, 0xff, 0xc0]); // inc rax
    code.add(&[0x48, 0x89, 0x06]); // mov [rsi], rax
    code.add(&[0x48, 0x83, 0xc6, 8]); // add rsi, 8
    code.add(&[0x48, 0xff, 0xc9]); // dec rcx
    code.to(IF_NOT, "number");
    code.to(CALL, "sum");
    code.add(&[0x48, 0x89, 0x06]); // mov [rsi], rax
    let transfer = |code: &mut Code, number: u8| {
        code.add(&[0xbf, 3, 0, 0, 0]); // mov edi, 3
        code.add(&[0x48, 0x89, 0xee]); // mov rsi, rbp
        code.add(&[0x48, 0x8b, 0x53, 16]); // mov rdx, [rbx+16]
        code.add(&[0x4c, 0x8b, 0x53, 8]); // mov r10, [rbx+8]
        code.add(&[0xb8, number, 0, 0, 0, 0x0f, 0x05]); // pread64 or pwrite64
        code.add(&[0x48, 0x3b, 0x43, 16]); // cmp rax, [rbx+16]
    };
    transfer(&mut code, 18);
    code.to(IF_NOT, "refused");

    code.here("flush");
    code.add(&[0xbf, 3, 0, 0, 0]); // mov edi, 3
    code.add(&[0xb8, sync as u8, 0, 0, 0, 0x0f, 0x05]);
    code.add(&[0x48, 0x85, 0xc0]); // test rax, rax
    code.to(IF_NOT, "unsaved");
    code.to(JUMP, "saved");

    // The place and the length are beside each other in the entry, as Linux wants them for BLKZEROOUT.
    code.here("empty");
    code.add(&[0xbf, 3, 0, 0, 0]); // mov edi, 3
    code.add(&[0xbe, 0x7f, 0x12, 0, 0]); // mov esi, BLKZEROOUT
    code.add(&[0x48, 0x8d, 0x53, 8]); // lea rdx, [rbx+8]
    code.add(&[0xb8, control as u8, 0, 0, 0, 0x0f, 0x05]);
    code.add(&[0x48, 0x85, 0xc0]); // test rax, rax
    code.to(IF_NOT, "refused");
    code.to(JUMP, "flush");

    code.here("read");
    transfer(&mut code, 17);
    code.to(IF_NOT, "unread");
    code.add(&[0x48, 0x8b, 0x55, 0]); // mov rdx, [rbp]
    code.add(&[0x48, 0x89, 0x53, 48]); // mov [rbx+48], rdx
    code.add(&[0x48, 0x85, 0xd2]); // test rdx, rdx
    code.to(IF_NOT, "named");
    code.with(&[0x48, 0xb8], letters(NOTHING)); // mov rax, ...
    code.add(&[0x48, 0x89, 0x43, 48]); // mov [rbx+48], rax
    code.here("named");
    code.to(CALL, "sum");
    code.add(&[0x48, 0x3b, 0x06]); // cmp rax, [rsi]
    code.to(IF_NOT, "broken");
    // The checksum of zeros is zero, and there is no place in them.
    code.add(&[0x48, 0x85, 0xd2]); // test rdx, rdx
    code.to(IF_SAME, "whole");
    code.add(&[0x48, 0x8b, 0x43, 8]); // mov rax, [rbx+8]
    code.add(&[0x48, 0x39, 0x45, 8]); // cmp [rbp+8], rax
    code.to(IF_NOT, "broken");

    // Each way that it can go, the first of them also for what comes from above.
    for went in WENT {
        code.here(went);
        code.with(&[0x48, 0xb8], letters(&format!("{went:<7}\n"))); // mov rax, ...
        code.to(JUMP, "say");
    }
    code.here("say");
    code.add(&[0x48, 0x89, 0x43, 56]); // mov [rbx+56], rax
    code.add(&[0xbf, CONSOLE as u8, 0, 0, 0]); // mov edi, CONSOLE
    code.add(&[0x48, 0x8d, 0x73, 24]); // lea rsi, [rbx+24]
    code.add(&[0xba, 40, 0, 0, 0]); // mov edx, 40
    code.add(&[0xb8, write as u8, 0, 0, 0, 0x0f, 0x05]);
    code.add(&[0x48, 0x83, 0xc3, ENTRY as u8]); // add rbx, ENTRY
    code.to(JUMP, "next");

    // The checksum of all but the last word goes to rax, and that word's place to rsi. rcx is lost.
    code.here("sum");
    code.add(&[0x48, 0x89, 0xee]); // mov rsi, rbp
    code.add(&[0x48, 0x8b, 0x4b, 16]); // mov rcx, [rbx+16]
    code.add(&[0x48, 0xc1, 0xe9, 3]); // shr rcx, 3
    code.add(&[0x48, 0xff, 0xc9]); // dec rcx
    code.add(&[0x31, 0xc0]); // xor eax, eax
    code.here("word");
    code.add(&[0xf2, 0x48, 0x0f, 0x38, 0xf1, 0x06]); // crc32 rax, [rsi]
    code.add(&[0x48, 0x83, 0xc6, 8]); // add rsi, 8
    code.add(&[0x48, 0xff, 0xc9]); // dec rcx
    code.to(IF_NOT, "word");
    code.add(&[0xc3]); // ret

    code.here("end");
    code.add(&calls(&[(control, &[CONSOLE, DRAIN, 1]), (reboot, &[0xfee1_dead, 672_274_793, POWER_OFF])]));
    initrd(program(&code.done(), &data))
}

#[test]
fn a_line_of_the_guests_is_taken_apart() {
    let entry = entry(7, &Do::Write(Piece { at: 0, len: PAGE }, "first".into()));
    assert_eq!(entry.len(), ENTRY);
    let line = format!("{}{:<7}\n", std::str::from_utf8(&entry[24..56]).unwrap(), "saved");
    assert_eq!(line.len(), 40);
    let wanted = Said { number: 7, name: "first".into(), went: "saved".into() };
    assert_eq!(said(&line), Some(wanted));
    assert_eq!(said("guesthouse: something else"), None);
    for end in 0..line.find("saved").unwrap() + 4 {
        assert_eq!(said(&line[..end]), None, "cut off after {end}");
    }
}
