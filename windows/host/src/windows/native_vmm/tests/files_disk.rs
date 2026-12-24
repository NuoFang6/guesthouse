//! A Linux guest's files disk without Windows' own tools, which only an administrator may use on a disk: a GPT with
//! one FAT32 volume called `CIDATA`, as `diskpart` makes it, that holds what is in a folder.

use super::*;
use crate::guest::linux::LABEL;
use guesthouse_drive_layout::{LayoutDevice, PartIo, Partition};
use guesthouse_vmm::machine::DiskSpec;
use guesthouse_vmm::storage::{BlockBackend, open_machine_disk};
use guesthouse_vmm::{DiskCowMode, MachineConfig};
use std::collections::VecDeque;

const SECTOR: u64 = 512;
const CLUSTER: u64 = 4096;
/// Where the partition starts, in sectors, and how many it leaves for the table behind it.
const START: u64 = 2048;
const BEHIND: u64 = 2048;
/// The sectors before the first FAT.
const RESERVED: u64 = 32;
/// The first cluster there is, and what the FAT says for a file's last one.
const FIRST: u32 = 2;
const LAST: u32 = 0x0fff_ffff;
/// UEFI's system partition, as a GPT stores its type.
const SYSTEM: [u8; 16] =
    [0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b];

/// The disk as the VMM has it.
pub(super) fn opened(disk: &Path) -> Arc<dyn BlockBackend> {
    let of_a_machine = MachineConfig { disk_cow: DiskCowMode::Off, ..MachineConfig::default() };
    open_machine_disk(&of_a_machine, &DiskSpec::from_path(disk.into()), "test".into()).unwrap()
}

/// Nothing is read or written by way of the partition here, only the table around it.
struct Around;

impl PartIo for Around {
    fn read(&self, _: usize, _: u64, buffer: &mut [u8]) -> std::io::Result<()> {
        buffer.fill(0);
        Ok(())
    }

    fn write(&self, _: usize, _: u64, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }

    fn flush(&self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Volume {
    disk: Arc<dyn BlockBackend>,
    /// Which cluster follows each, from the first two, which are no clusters.
    fat: Vec<u32>,
    fat_sectors: u64,
    clusters: u64,
}

impl Volume {
    /// Writes at a place in the partition.
    fn write(&self, at: u64, bytes: &[u8]) {
        // Whole sectors are all that a disk takes.
        let mut bytes = bytes.to_vec();
        bytes.resize(bytes.len().next_multiple_of(SECTOR as usize), 0);
        // SAFETY: it's as long as it says, and nothing changes it while it's read.
        unsafe { self.disk.writev(START * SECTOR + at, &[(bytes.as_ptr(), bytes.len())]) }.unwrap();
    }

    fn place(&self, cluster: u32) -> u64 {
        (RESERVED + 2 * self.fat_sectors) * SECTOR + u64::from(cluster - FIRST) * CLUSTER
    }

    /// Clusters for this many bytes, one behind the other. A folder has one at least.
    fn give(&mut self, bytes: u64) -> u32 {
        let first = self.fat.len() as u32;
        let count = bytes.div_ceil(CLUSTER) as u32;
        self.fat.extend((1..count).map(|next| first + next));
        self.fat.push(LAST);
        assert!(self.fat.len() as u64 <= self.clusters + 2, "the files don't fit");
        first
    }
}

/// One entry of a folder, under its short name.
fn entry(short: &[u8; 11], attribute: u8, cluster: u32, size: u64) -> [u8; 32] {
    let mut entry = [0; 32];
    entry[..11].copy_from_slice(short);
    entry[11] = attribute;
    // The first day that FAT has, for when it was made, read and written.
    for date in [16, 18, 24] {
        entry[date..date + 2].copy_from_slice(&0x21_u16.to_le_bytes());
    }
    let cluster = cluster.to_le_bytes();
    entry[20..22].copy_from_slice(&cluster[2..]);
    entry[26..28].copy_from_slice(&cluster[..2]);
    entry[28..].copy_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
    entry
}

/// The entries of a file or folder called `name`, whose short name only has its number in the folder.
fn named(name: &str, number: usize, attribute: u8, cluster: u32, size: u64) -> Vec<u8> {
    let short: [u8; 11] = format!("F{number:07}   ").into_bytes().try_into().unwrap();
    let sum = short.iter().fold(0_u8, |sum, byte| sum.rotate_right(1).wrapping_add(*byte));
    let mut units: Vec<u16> = name.encode_utf16().collect();
    if !units.len().is_multiple_of(13) {
        units.push(0);
        units.resize(units.len().next_multiple_of(13), 0xffff);
    }
    let parts = units.len() / 13;
    let mut entries = Vec::new();
    // The last part of the name comes first.
    for (index, part) in units.chunks(13).enumerate().rev() {
        let mut long = [0; 32];
        long[0] = (index + 1) as u8 | if index + 1 == parts { 0x40 } else { 0 };
        long[11] = 0x0f;
        long[13] = sum;
        let places = (1..11).step_by(2).chain((14..26).step_by(2)).chain((28..32).step_by(2));
        for (place, unit) in places.zip(part) {
            long[place..place + 2].copy_from_slice(&unit.to_le_bytes());
        }
        entries.extend(long);
    }
    entries.extend(entry(&short, attribute, cluster, size));
    entries
}

/// Makes `disk`, of `size` bytes, with all that is in `folder`.
pub(super) fn pack(folder: &Path, disk: &Path, size: u64) {
    guesthouse_hcs::disk::create_vhdx(disk, size).unwrap();
    let sectors = size / SECTOR - START - BEHIND;
    let fat_sectors = (sectors / (CLUSTER / SECTOR) + 2).div_ceil(SECTOR / 4);
    let clusters = (sectors - RESERVED - 2 * fat_sectors) / (CLUSTER / SECTOR);
    assert!(clusters >= 65525, "with fewer it's FAT16");
    let mut volume = Volume { disk: opened(disk), fat: vec![0x0fff_fff8, LAST], fat_sectors, clusters };
    write_table(&volume, size / SECTOR, sectors);

    let root = volume.give(0);
    let mut folders = VecDeque::from([(folder.to_owned(), root, None::<u32>)]);
    while let Some((folder, cluster, above)) = folders.pop_front() {
        let mut entries = Vec::new();
        match above {
            None => entries.extend(entry(format!("{LABEL:11}").as_bytes().try_into().unwrap(), 8, 0, 0)),
            Some(above) => {
                entries.extend(entry(b".          ", 0x10, cluster, 0));
                // The root is called 0 there.
                entries.extend(entry(b"..         ", 0x10, if above == root { 0 } else { above }, 0));
            }
        }
        let mut found: Vec<_> = fs::read_dir(&folder).unwrap().map(|found| found.unwrap().path()).collect();
        found.sort();
        for (number, path) in found.iter().enumerate() {
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.is_dir() {
                let its_own = volume.give(0);
                entries.extend(named(name, number, 0x10, its_own, 0));
                folders.push_back((path.clone(), its_own, Some(cluster)));
            } else {
                let contents = fs::read(path).unwrap();
                let size = contents.len() as u64;
                let first = if size == 0 { 0 } else { volume.give(size) };
                if size > 0 {
                    volume.write(volume.place(first), &contents);
                }
                entries.extend(named(name, number, 0x20, first, size));
            }
        }
        write_folder(&mut volume, cluster, &entries);
    }

    let used = volume.fat.len() as u64 - 2;
    let fat: Vec<u8> = volume.fat.iter().flat_map(|next| next.to_le_bytes()).collect();
    for copy in 0..2 {
        volume.write((RESERVED + copy * fat_sectors) * SECTOR, &fat);
    }
    write_start(&volume, sectors, root, clusters - used);
    volume.disk.flush().unwrap();
}

/// A folder's entries, in its first cluster and as many more as they take.
fn write_folder(volume: &mut Volume, first: u32, entries: &[u8]) {
    let mut cluster = first;
    for (index, part) in entries.chunks(CLUSTER as usize).enumerate() {
        if index > 0 {
            let next = volume.give(0);
            volume.fat[cluster as usize] = next;
            cluster = next;
        }
        let mut part = part.to_vec();
        part.resize(CLUSTER as usize, 0);
        volume.write(volume.place(cluster), &part);
    }
}

fn write_table(volume: &Volume, disk: u64, sectors: u64) {
    let partition = Partition {
        start: START,
        blocks: sectors,
        type_guid: SYSTEM,
        guid: *b"guesthouse files",
        attributes: 0,
        name: "EFI system partition".into(),
    };
    let layout =
        guesthouse_drive_layout::Layout::new(SECTOR as u32, *b"guesthouse disk!", vec![partition]).unwrap();
    assert_eq!(layout.blocks(), disk);
    let table = LayoutDevice::new(layout, Around);
    table.show();
    for (from, count) in [(0, START), (START + sectors, BEHIND)] {
        let mut blocks = vec![0; (count * SECTOR) as usize];
        table.read(from, &mut blocks).unwrap();
        // SAFETY: it's as long as it says, and nothing changes it while it's read.
        unsafe { volume.disk.writev(from * SECTOR, &[(blocks.as_ptr(), blocks.len())]) }.unwrap();
    }
}

/// The volume's first sectors, with their copy: what it is, and how much of it is free.
fn write_start(volume: &Volume, sectors: u64, root: u32, free: u64) {
    let mut start = vec![0; 2 * SECTOR as usize];
    let mut put = |at: usize, bytes: &[u8]| start[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, b"\xeb\x58\x90MSDOS5.0");
    put(11, &(SECTOR as u16).to_le_bytes());
    put(13, &[(CLUSTER / SECTOR) as u8]);
    put(14, &(RESERVED as u16).to_le_bytes());
    put(16, &[2]);
    put(21, &[0xf8]);
    put(24, &63_u16.to_le_bytes());
    put(26, &255_u16.to_le_bytes());
    put(28, &(START as u32).to_le_bytes());
    put(32, &(sectors as u32).to_le_bytes());
    put(36, &(volume.fat_sectors as u32).to_le_bytes());
    put(44, &root.to_le_bytes());
    // Where the free sectors are counted, and where the copy is.
    put(48, &1_u16.to_le_bytes());
    put(50, &6_u16.to_le_bytes());
    put(64, &[0x80, 0, 0x29]);
    put(67, &0x4748_4653_u32.to_le_bytes());
    put(71, format!("{LABEL:11}FAT32   ").as_bytes());
    put(510, &[0x55, 0xaa]);
    put(512, b"RRaA");
    put(512 + 484, b"rrAa");
    put(512 + 488, &(free as u32).to_le_bytes());
    put(512 + 492, &(volume.fat.len() as u32).to_le_bytes());
    put(512 + 510, &[0x55, 0xaa]);
    for copy in [0, 6] {
        volume.write(copy * SECTOR, &start);
    }
}

/// What the volume on `disk` holds, read by its own FAT and long names, as a guest does: each file's path and
/// contents.
fn unpack(disk: &Path) -> Vec<(String, Vec<u8>)> {
    let disk = opened(disk);
    let read = |at: u64, count: u64| {
        let mut bytes = vec![0; count as usize];
        // SAFETY: it's as long as it says, and nothing else has it.
        unsafe { disk.readv(START * SECTOR + at, &mut [(bytes.as_mut_ptr(), bytes.len())]) }.unwrap();
        bytes
    };
    let number = |bytes: &[u8]| bytes.iter().rev().fold(0_u64, |sum, byte| sum << 8 | u64::from(*byte));
    let start = read(0, SECTOR);
    assert_eq!((&start[71..82], &start[82..90]), (&b"CIDATA     "[..], &b"FAT32   "[..]));
    let (reserved, fat_sectors) = (number(&start[14..16]), number(&start[36..40]));
    let fat = read(reserved * SECTOR, fat_sectors * SECTOR);
    assert!(fat == read((reserved + fat_sectors) * SECTOR, fat_sectors * SECTOR));
    let whole = |first: u64| {
        let (mut bytes, mut cluster) = (Vec::new(), first);
        while (2..0x0fff_fff8).contains(&cluster) {
            bytes.extend(read((reserved + 2 * fat_sectors) * SECTOR + (cluster - 2) * CLUSTER, CLUSTER));
            cluster = number(&fat[4 * cluster as usize..][..4]);
        }
        bytes
    };
    let (mut files, mut folders) = (Vec::new(), vec![(String::new(), number(&start[44..48]))]);
    while let Some((folder, first)) = folders.pop() {
        let mut name = Vec::new();
        for entry in whole(first).chunks(32).take_while(|entry| entry[0] != 0) {
            if entry[11] == 0x0f {
                let part = [&entry[1..11], &entry[14..26], &entry[28..32]].concat();
                let units: Vec<u16> = part.chunks(2).map(|unit| number(unit) as u16).collect();
                name.splice(0..0, units);
                continue;
            }
            let units = std::mem::take(&mut name);
            let long: Vec<u16> = units.into_iter().take_while(|unit| *unit != 0).collect();
            if long.is_empty() {
                continue; // the label, and the folder itself and the one above
            }
            let path = format!("{folder}{}", String::from_utf16(&long).unwrap());
            let cluster = number(&entry[20..22]) << 16 | number(&entry[26..28]);
            if entry[11] == 0x10 {
                folders.push((format!("{path}/"), cluster));
            } else {
                let mut contents = whole(cluster);
                contents.truncate(number(&entry[28..32]) as usize);
                files.push((path, contents));
            }
        }
    }
    files.sort();
    files
}

#[test]
fn the_files_disk_of_a_trial_holds_what_is_in_its_folder() {
    let folder = Folder::new("files-disk");
    let from = folder.path("from");
    let thirteen = "thirteen.text";
    let mut files = vec![
        ("EFI/BOOT/BOOTX64.EFI".to_owned(), vec![1; 3 * CLUSTER as usize + 1]),
        ("guesthouse/a name that is far longer than thirteen letters.sh".to_owned(), b"#!/bin/sh\n".to_vec()),
        (thirteen.to_owned(), vec![2; CLUSTER as usize]),
        ("user-data".to_owned(), Vec::new()),
    ];
    // More than one cluster has room for.
    files.extend((0..100).map(|number| (format!("wsl/lib/library-{number}.so"), vec![number])));
    files.sort();
    for (path, contents) in &files {
        let path = from.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let disk = folder.path("m.files.vhdx");
    pack(&from, &disk, 1 << 30);
    assert!(unpack(&disk) == files);
}
