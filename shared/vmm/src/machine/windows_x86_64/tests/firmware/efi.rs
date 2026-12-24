// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a test's UEFI firmware finds on a disk: programs in machine code, the disk with them, and the entry that
//! starts one. The Windows service's tests build theirs with it too, so it needs nothing of this crate's.

use guesthouse_firmware_store::Guid;

/// Where the firmware looks on a disk that it has no entry for.
pub const PROGRAM: &str = "EFI/BOOT/BOOTX64.EFI";
/// The first serial port.
const COM1: u32 = 0x3f8;

pub fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// A program for the firmware, in machine code.
#[derive(Default)]
pub struct EfiProgram {
    pub code: Vec<u8>,
    pub data: Vec<u8>,
}

impl EfiProgram {
    /// Where the code and the data are, in the file as in memory.
    pub const CODE: usize = 0x1000;
    pub const DATA: usize = 0x2000;
    pub const END: usize = 0x3000;
    /// `SetVariable`, `GetVariable` and `ResetSystem` in the table of runtime services.
    pub const GET: u8 = 72;
    pub const SET: u8 = 88;
    pub const RESET: u8 = 104;

    pub fn new() -> Self {
        let mut program = Self::default();
        program.code.extend([0x4c, 0x8b, 0x62, 0x58]); // mov r12, [rdx + 0x58], the runtime services
        program.code.extend([0x48, 0x83, 0xec, 0x48]); // sub rsp, 0x48
        program
    }

    pub fn put(&mut self, bytes: &[u8]) -> usize {
        self.data.resize(self.data.len().next_multiple_of(8), 0);
        let at = self.data.len();
        self.data.extend(bytes);
        at
    }

    /// An instruction that ends with the distance to something in the data, and `after` behind that.
    pub fn about(&mut self, instruction: &[u8], data: usize, after: &[u8]) {
        self.code.extend(instruction);
        let next = Self::CODE + self.code.len() + 4 + after.len();
        self.code.extend(((Self::DATA + data - next) as u32).to_le_bytes());
        self.code.extend(after);
    }

    /// Write the character in `al` to the serial port.
    pub fn write(&mut self) {
        self.code.extend([0xba]); // mov edx
        self.code.extend(COM1.to_le_bytes());
        self.code.push(0xee); // out dx, al
    }

    pub fn say(&mut self, text: &str) {
        for byte in text.bytes() {
            self.code.extend([0xb0, byte]); // mov al
            self.write();
        }
    }

    /// Say the byte at `data` as a digit.
    pub fn say_digit(&mut self, data: usize) {
        self.about(&[0x8a, 0x05], data, &[]); // mov al, [data]
        self.code.extend([0x04, b'0']); // add al
        self.write();
    }

    /// Call `SetVariable` or `GetVariable`, whose third argument differs, and say the low byte of the result, from
    /// `A` for 0.
    pub fn variable(&mut self, service: u8, name: &str, vendor: Guid, third: u32, size: u32, data: usize) {
        let (name, vendor) = (self.put(&utf16(name)), self.put(&vendor));
        self.about(&[0x48, 0x8d, 0x05], data, &[]); // lea rax, [data]
        self.code.extend([0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp + 0x20], rax
        self.about(&[0x48, 0x8d, 0x0d], name, &[]); // lea rcx
        self.about(&[0x48, 0x8d, 0x15], vendor, &[]); // lea rdx
        self.code.extend([0x41, 0xb8]); // mov r8d
        self.code.extend(third.to_le_bytes());
        if service == Self::GET {
            let size = self.put(&u64::from(size).to_le_bytes());
            self.about(&[0x4c, 0x8d, 0x0d], size, &[]); // lea r9
        } else {
            self.code.extend([0x41, 0xb9]); // mov r9d
            self.code.extend(size.to_le_bytes());
        }
        self.code.extend([0x41, 0xff, 0x54, 0x24, service]); // call [r12 + service]
        self.code.extend([0x04, b'A']); // add al
        self.write();
    }

    /// Restart, or turn the machine off if the byte at `data` is `last`.
    pub fn reset_until(&mut self, data: usize, last: u8) {
        self.code.extend([0x31, 0xc9]); // xor ecx, ecx
        self.about(&[0x80, 0x3d], data, &[last]); // cmp byte [data], last
        self.code.extend([0x75, 0x05, 0xb9, 2, 0, 0, 0]); // jne over: mov ecx, 2
        self.code.extend([0x31, 0xd2, 0x45, 0x31, 0xc0, 0x45, 0x31, 0xc9]); // no status and no data
        self.code.extend([0x41, 0xff, 0x54, 0x24, Self::RESET, 0xf4, 0xeb, 0xfd]);
    }

    /// The program as a file, as the PE format has it.
    pub fn file(self) -> Vec<u8> {
        let numbers = |list: &[u32]| list.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>();
        let mut file = b"MZ".to_vec();
        file.resize(0x3c, 0);
        file.extend(numbers(&[0x40]));
        file.extend(b"PE\0\0");
        file.extend([0x64, 0x86, 2, 0]); // For x86-64, with two sections.
        file.extend(numbers(&[0, 0, 0]));
        file.extend([240, 0, 0x22, 0]);
        file.extend([0x0b, 0x02, 0, 0]);
        file.extend(numbers(&[0x1000, 0x1000, 0, Self::CODE as u32, Self::CODE as u32]));
        file.extend(0x1_0000_0000u64.to_le_bytes());
        file.extend(numbers(&[0x1000, 0x1000, 0, 0, 0, 0, Self::END as u32, 0x1000]));
        file.extend(numbers(&[0, 10])); // No checksum, and a UEFI application.
        file.extend([0; 32]);
        file.extend(numbers(&[0, 16]));
        file.extend([0; 128]);
        for (name, at, kind) in
            [(b".text\0\0\0", Self::CODE, 0x6000_0020), (b".data\0\0\0", Self::DATA, 0xc000_0040)]
        {
            file.extend(name);
            file.extend(numbers(&[0x1000, at as u32, 0x1000, at as u32, 0, 0, 0, kind]));
        }
        assert!(self.code.len() <= 0x1000 && self.data.len() <= 0x1000);
        file.resize(Self::CODE, 0);
        file.extend(self.code);
        file.resize(Self::DATA, 0);
        file.extend(self.data);
        file.resize(Self::END, 0);
        file
    }
}

/// What a variable `Boot####` holds to start [`PROGRAM`] with this command line. `disk` is the way to the disk, in
/// the nodes of a device path. Without one it's any disk.
pub fn load_option(name: &str, disk: &[u8], command_line: &str) -> Vec<u8> {
    let program = utf16(&format!("\\{}", PROGRAM.replace('/', "\\")));
    let file = [&[4, 4], &(program.len() as u16 + 4).to_le_bytes()[..], &program].concat();
    let path = [disk, &file, &[0x7f, 0xff, 4, 0]].concat();
    const ACTIVE: u32 = 1;
    let sizes = [&ACTIVE.to_le_bytes()[..], &(path.len() as u16).to_le_bytes()].concat();
    [sizes, utf16(name), path, utf16(command_line)].concat()
}

/// A FAT16 disk with these files. The folders in their names are made, and names are of eight and three
/// letters.
pub fn fat(files: &[(&str, &[u8])]) -> Vec<u8> {
    fat_in(512, files)
}

/// The same for a disk with sectors of this size, of 512 to 4096 bytes.
pub fn fat_in(sector: usize, files: &[(&str, &[u8])]) -> Vec<u8> {
    const CLUSTER: usize = 4096;
    const CLUSTERS: usize = 12_000;
    /// For 512 entries.
    const ROOT: usize = 512 * 32;
    let per_cluster = CLUSTER / sector;
    let fat_sectors = (CLUSTERS + 2) * 2 / sector + 1;
    let data = (1 + fat_sectors) * sector + ROOT;
    let total = data / sector + CLUSTERS * per_cluster;
    let mut disk = vec![0; total * sector];
    disk[..11].copy_from_slice(b"\xeb\x3c\x90MSDOS5.0");
    disk[11..26].copy_from_slice(&[
        0,
        (sector >> 8) as u8,
        per_cluster as u8,
        1,
        0,
        1,
        0,
        2,
        0,
        0,
        0xf8,
        fat_sectors as u8,
        0,
        63,
        0,
    ]);
    disk[26] = 16;
    disk[32..36].copy_from_slice(&(total as u32).to_le_bytes());
    disk[36..39].copy_from_slice(&[0x80, 0, 0x29]);
    disk[43..62].copy_from_slice(b"GUESTHOUSE FAT16   ");
    disk[510..512].copy_from_slice(&[0x55, 0xaa]);
    disk[sector..sector + 4].copy_from_slice(&[0xf8, 0xff, 0xff, 0xff]);
    let mut free = 2;
    // Gives clusters one after the other, and says where they are.
    let mut give = |disk: &mut Vec<u8>, bytes: usize| {
        let (first, count) = (free, bytes.div_ceil(CLUSTER).max(1));
        free += count;
        assert!(free <= CLUSTERS);
        for cluster in first..free {
            let next = if cluster + 1 == free { 0xffff } else { cluster as u16 + 1 };
            disk[sector + 2 * cluster..][..2].copy_from_slice(&next.to_le_bytes());
        }
        (first, data + (first - 2) * CLUSTER)
    };
    let entry = |name: &str, folder: bool, cluster: usize, size: usize| {
        let (base, extension) = name.split_once('.').filter(|_| !name.starts_with('.')).unwrap_or((name, ""));
        let mut entry = format!("{base:8}{extension:3}").into_bytes();
        entry.push(if folder { 0x10 } else { 0x20 });
        entry.resize(26, 0);
        entry.extend((cluster as u16).to_le_bytes());
        entry.extend((size as u32).to_le_bytes());
        entry
    };
    let add = |disk: &mut Vec<u8>, folder: usize, entry: Vec<u8>| {
        let at = (folder..).step_by(32).find(|&at| disk[at] == 0).unwrap();
        disk[at..at + 32].copy_from_slice(&entry);
    };
    let root = (1 + fat_sectors) * sector;
    let mut folders = vec![(String::new(), 0, root)];
    for (path, contents) in files {
        let mut parts: Vec<_> = path.split('/').collect();
        let name = parts.pop().unwrap();
        let (mut path, mut above, mut into) = (String::new(), 0, root);
        for part in parts {
            path = format!("{path}/{part}");
            if let Some((_, cluster, at)) = folders.iter().find(|(there, ..)| *there == path) {
                (above, into) = (*cluster, *at);
                continue;
            }
            let (cluster, at) = give(&mut disk, 0);
            add(&mut disk, into, entry(part, true, cluster, 0));
            add(&mut disk, at, entry(".", true, cluster, 0));
            add(&mut disk, at, entry("..", true, above, 0));
            folders.push((path.clone(), cluster, at));
            (above, into) = (cluster, at);
        }
        let (cluster, at) = give(&mut disk, contents.len());
        disk[at..at + contents.len()].copy_from_slice(contents);
        add(&mut disk, into, entry(name, false, cluster, contents.len()));
    }
    disk
}
