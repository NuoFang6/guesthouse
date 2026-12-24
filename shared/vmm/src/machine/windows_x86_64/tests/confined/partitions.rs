// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A disk around some partitions, for a VMM in a container. Files stand in for the partitions. They are where the
//! container isn't let at, and only the two pipes to whoever serves the disk get into it.

use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;

use guesthouse_drive_layout::{DeviceError, Layout, LayoutDevice, PartIo, Partition};
use guesthouse_nbd_server::{BlockDevice, BlockError, Ended, serve};

use super::*;
use crate::storage::open_machine_disk;
use crate::virtio::BlockBackend;

/// The cases, before the numbers of the pipes.
pub(super) const READS_AND_WRITES: &str = "reads and writes partitions, ";
pub(super) const BOOTS: &str = "boots beside partitions, ";

const FIRST: usize = MIB;
/// Where they start on the drive, with a gap between them.
const STARTS: [usize; 2] = [MIB, 4 * MIB];

/// What stands in for the drive's partitions.
struct Files {
    parts: [File; 2],
    flushes: AtomicU32,
}

impl PartIo for Files {
    fn read(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        assert_eq!(self.parts[index].seek_read(buffer, offset)?, buffer.len());
        Ok(())
    }

    fn write(&self, index: usize, offset: u64, buffer: &[u8]) -> io::Result<()> {
        assert_eq!(self.parts[index].seek_write(buffer, offset)?, buffer.len());
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        self.flushes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct Disk(LayoutDevice<Files>);

fn block_error(error: DeviceError) -> BlockError {
    match error {
        DeviceError::OutOfRange => BlockError::OutOfRange,
        DeviceError::Refused => BlockError::Refused,
        DeviceError::Io(error) => BlockError::Failed(error.to_string()),
    }
}

impl BlockDevice for Disk {
    fn block_size(&self) -> u32 {
        self.0.layout().block_size()
    }

    fn blocks(&self) -> u64 {
        self.0.layout().blocks()
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.0.read(lba, buffer).map_err(block_error)
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<(), BlockError> {
        self.0.write(lba, buffer).map_err(block_error)
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.0.flush().map_err(block_error)
    }
}

/// The disk, served on a thread here for a VMM elsewhere.
struct Served {
    disk: Arc<Disk>,
    server: JoinHandle<io::Result<Ended>>,
    /// The VMM's ends of the pipes, and their numbers.
    for_vmm: Vec<OwnedHandle>,
    numbers: String,
    _elsewhere: tempfile::TempDir,
}

impl Served {
    fn new(block: u32) -> Self {
        let elsewhere = tempfile::tempdir().unwrap();
        let part = |name: &str, size: usize, filled: u8| {
            let path = elsewhere.path().join(name);
            std::fs::write(&path, vec![filled; size]).unwrap();
            File::options().read(true).write(true).open(path).unwrap()
        };
        let files = Files { parts: [part("1", FIRST, 0x11), part("2", DISK, 0)], flushes: AtomicU32::new(0) };
        let partition = |index: usize, size: usize| Partition {
            start: STARTS[index] as u64 / u64::from(block),
            blocks: size as u64 / u64::from(block),
            type_guid: [0xaf; 16],
            guid: [index as u8 + 1; 16],
            attributes: 0,
            name: format!("part {index}"),
        };
        let layout = Layout::new(block, [7; 16], vec![partition(0, FIRST), partition(1, DISK)]).unwrap();
        let disk = Arc::new(Disk(LayoutDevice::new(layout, files)));
        disk.0.show();
        let (answers, write) = io::pipe().unwrap();
        let (read, requests) = io::pipe().unwrap();
        let for_vmm = vec![OwnedHandle::from(answers), requests.into()];
        let numbers: Vec<_> = for_vmm.iter().map(|end| (end.as_raw_handle() as usize).to_string()).collect();
        let serving = disk.clone();
        let server = std::thread::spawn(move || serve(read, write, serving.as_ref()));
        Self { disk, server, for_vmm, numbers: numbers.join(","), _elsewhere: elsewhere }
    }

    /// Runs the case in a container, and returns what the partitions hold after it and how often it flushed them.
    fn run(self, case: &str, folder: &Path) -> ([Vec<u8>; 2], u32) {
        passes_with(self.for_vmm, &format!("{case}{}", self.numbers), folder, Start::Contained);
        // The VMM's ends went with it, so this ends by itself.
        self.server.join().unwrap().unwrap();
        let files = self.disk.0.parts();
        (files.parts.each_ref().map(all_of), files.flushes.load(Ordering::Relaxed))
    }
}

/// The disk as the service tells the VMM of it.
fn spec(pipes: &str) -> DiskSpec {
    let (fd, requests) = pipes.split_once(',').unwrap();
    let spec = format!(
        r#"{{"fd":{fd},"requests_fd":{requests},"kind":"nbd","controller":"nvme","serial":"gh-parts"}}"#
    );
    DiskSpec::parse(&spec).unwrap()
}

fn open(spec: &DiskSpec) -> Result<Arc<dyn BlockBackend>, String> {
    open_machine_disk(&MachineConfig::default(), spec, "gh-parts".into())
}

/// All that a VMM can ask of the disk, without a guest.
pub(super) fn reads_and_writes(pipes: &str) {
    let spec = spec(pipes);
    let disk = open(&spec).unwrap();
    // The numbers work once.
    assert!(open(&spec).is_err());
    confine();
    let block = disk.logical_block_size() as usize;
    let read = |offset: usize, length: usize| {
        let mut bytes = vec![0xee; length];
        // SAFETY: the buffer is there until this returns.
        unsafe { disk.readv(offset as u64, &mut [(bytes.as_mut_ptr(), length)]) }.map(|()| bytes)
    };
    let write = |offset: usize, bytes: &[u8]| {
        // SAFETY: as above.
        unsafe { disk.writev(offset as u64, &[(bytes.as_ptr(), bytes.len())]) }
    };
    assert_eq!(&read(block, block).unwrap()[..8], b"EFI PART");
    assert_eq!(read(STARTS[0], block).unwrap(), vec![0x11; block]);
    let ends = STARTS[0] + FIRST;
    assert_eq!(read(ends, block).unwrap(), vec![0; block]);

    let new = vec![0x22; 2 * block];
    let last = disk.capacity_bytes() as usize - block;
    // The table and its copy, the gap, and across either end of the first partition.
    for outside in [0, block, ends, ends - block, STARTS[0] - block, last - block] {
        let refused = write(outside, &new).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "at {outside}: {refused}");
    }
    assert!(write(last + block, &new).is_err());
    assert_eq!(read(ends - block, block).unwrap(), vec![0x11; block]);
    write(ends - 2 * block, &new).unwrap();
    assert_eq!(read(ends - 2 * block, 2 * block).unwrap(), new);
    disk.flush().unwrap();
}

pub(super) fn boots(place: Place, pipes: &str) {
    let programs = [
        copy_to("/dev/nvme0n1p2", 0..DISK / 2, RESTART),
        copy_to("/dev/nvme0n1p2", DISK / 2..DISK, POWER_OFF),
    ];
    let change = |cfg: &mut MachineConfig| {
        plain(HypervMode::Off, "")(cfg);
        cfg.disks[1] = spec(pipes);
    };
    let (log, ..) = boot_in(place, change, &programs, |_, _| ()).unwrap();
    assert!(log.contains("nvme0n1: p1 p2"), "{log}");
}

#[test]
fn a_vmm_in_its_container_writes_to_the_partitions_and_nowhere_else() {
    for block in [512, 4096] {
        let (served, folder) = (Served::new(block), tempfile::tempdir().unwrap());
        let ([first, second], flushes) = served.run(READS_AND_WRITES, folder.path());
        let new = FIRST - 2 * block as usize;
        assert!(first[..new].iter().all(|&byte| byte == 0x11), "blocks of {block}");
        assert!(first[new..].iter().all(|&byte| byte == 0x22), "blocks of {block}");
        assert_eq!((first.len(), flushes), (FIRST, 1));
        assert!(second == [0; DISK], "blocks of {block}");
    }
}

#[test]
fn a_confined_guest_finds_the_partitions_and_writes_to_one() {
    if !can_run() {
        return;
    }
    let _turn = one_at_a_time();
    for block in [512, 4096] {
        let (served, folder) = (Served::new(block), tempfile::tempdir().unwrap());
        for name in FILES {
            std::fs::write(folder.path().join(name), "").unwrap();
        }
        let ([first, second], flushes) = served.run(BOOTS, folder.path());
        assert!(second == disk_contents(), "the copy differs, with blocks of {block}");
        assert!(first == [0x11; FIRST], "blocks of {block}");
        // Once in each of the two starts at least.
        assert!(flushes >= 2, "{flushes}");
        leaves_nothing_more_in(folder.path());
    }
}
