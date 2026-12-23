// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The same disks as Windows sees them. Nothing here is mounted, which would need an administrator: Windows
//! copies a VHDX to a plain file and back, and so reads and writes every byte of it by its own rules.

use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SHARING_VIOLATION, HANDLE};
use windows_sys::Win32::Storage::Vhd::{
    CREATE_VIRTUAL_DISK_FLAG_FULL_PHYSICAL_ALLOCATION, CREATE_VIRTUAL_DISK_FLAG_NONE,
    CREATE_VIRTUAL_DISK_PARAMETERS, CREATE_VIRTUAL_DISK_VERSION_2, CreateVirtualDisk, GET_VIRTUAL_DISK_INFO,
    GET_VIRTUAL_DISK_INFO_SIZE, GetVirtualDiskInformation, MERGE_VIRTUAL_DISK_FLAG_NONE,
    MERGE_VIRTUAL_DISK_PARAMETERS, MERGE_VIRTUAL_DISK_VERSION_2, MergeVirtualDisk,
    OPEN_VIRTUAL_DISK_FLAG_NO_PARENTS, OPEN_VIRTUAL_DISK_FLAG_NONE, OPEN_VIRTUAL_DISK_PARAMETERS,
    OPEN_VIRTUAL_DISK_VERSION_1, OPEN_VIRTUAL_DISK_VERSION_2, OpenVirtualDisk, RESIZE_VIRTUAL_DISK_FLAG_NONE,
    RESIZE_VIRTUAL_DISK_PARAMETERS, RESIZE_VIRTUAL_DISK_VERSION_1, ResizeVirtualDisk, SET_VIRTUAL_DISK_INFO,
    SET_VIRTUAL_DISK_INFO_0_0, SET_VIRTUAL_DISK_INFO_PARENT_PATH_WITH_DEPTH, SetVirtualDiskInformation,
    VIRTUAL_DISK_ACCESS_NONE, VIRTUAL_DISK_ACCESS_READ, VIRTUAL_STORAGE_TYPE,
    VIRTUAL_STORAGE_TYPE_DEVICE_VHD, VIRTUAL_STORAGE_TYPE_DEVICE_VHDX, VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
};

use super::crash::{Drive, run};
use super::*;
use crate::machine::{DiskSpec, MachineConfig};
use crate::storage::open_machine_disk;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// What Windows is to make. A fixed `.vhd` is the plain contents with 512 bytes behind them.
#[derive(Default)]
pub(crate) struct New<'a> {
    pub(crate) size: usize,
    pub(crate) block: usize,
    pub(crate) sector: usize,
    pub(crate) fixed: bool,
    pub(crate) parent: Option<&'a Path>,
    pub(crate) source: Option<&'a Path>,
}

fn kind(path: &Path) -> VIRTUAL_STORAGE_TYPE {
    let vhd = path.extension().is_some_and(|ext| ext == "vhd");
    VIRTUAL_STORAGE_TYPE {
        DeviceId: if vhd { VIRTUAL_STORAGE_TYPE_DEVICE_VHD } else { VIRTUAL_STORAGE_TYPE_DEVICE_VHDX },
        VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    }
}

pub(crate) fn make(path: &Path, new: &New<'_>) {
    let (parent, source) = (new.parent.map(wide), new.source.map(wide));
    let mut parameters =
        CREATE_VIRTUAL_DISK_PARAMETERS { Version: CREATE_VIRTUAL_DISK_VERSION_2, ..Default::default() };
    // SAFETY: version 2 is the part of the union that is used, and all zeros are valid for it.
    let two = unsafe { &mut parameters.Anonymous.Version2 };
    two.MaximumSize = new.size as u64;
    two.BlockSizeInBytes = new.block as u32;
    two.SectorSizeInBytes = new.sector as u32;
    two.ParentPath = parent.as_ref().map_or(null(), |path| path.as_ptr());
    two.SourcePath = source.as_ref().map_or(null(), |path| path.as_ptr());
    let flags = if new.fixed {
        CREATE_VIRTUAL_DISK_FLAG_FULL_PHYSICAL_ALLOCATION
    } else {
        CREATE_VIRTUAL_DISK_FLAG_NONE
    };
    let mut handle: HANDLE = null_mut();
    // SAFETY: every pointer is to a value that outlives the call, and the paths end in a zero.
    let error = unsafe {
        CreateVirtualDisk(
            &kind(path),
            wide(path).as_ptr(),
            VIRTUAL_DISK_ACCESS_NONE,
            null_mut(),
            flags,
            0,
            &parameters,
            null(),
            &mut handle,
        )
    };
    assert_eq!(error, 0, "Windows makes {}", path.display());
    // SAFETY: our own handle, and its last use.
    unsafe { CloseHandle(handle) };
}

struct Opened(HANDLE);

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: our own handle, and its last use.
        unsafe { CloseHandle(self.0) };
    }
}

/// Has Windows open a disk with all it is made on, to read or for everything.
fn open_by_windows(path: &Path, only_read: bool) -> Result<Opened, u32> {
    let mut parameters = OPEN_VIRTUAL_DISK_PARAMETERS::default();
    let access = if only_read {
        parameters.Version = OPEN_VIRTUAL_DISK_VERSION_1;
        VIRTUAL_DISK_ACCESS_READ
    } else {
        parameters.Version = OPEN_VIRTUAL_DISK_VERSION_2;
        VIRTUAL_DISK_ACCESS_NONE
    };
    let mut handle: HANDLE = null_mut();
    // SAFETY: every pointer is to a value that outlives the call, and the path ends in a zero.
    let error = unsafe {
        let flags = OPEN_VIRTUAL_DISK_FLAG_NONE;
        OpenVirtualDisk(&kind(path), wide(path).as_ptr(), access, flags, &parameters, &mut handle)
    };
    if error == 0 { Ok(Opened(handle)) } else { Err(error) }
}

/// The size of the disk, as Windows says it.
fn size_by_windows(disk: &Opened) -> u64 {
    let mut info = GET_VIRTUAL_DISK_INFO { Version: GET_VIRTUAL_DISK_INFO_SIZE, ..Default::default() };
    let mut bytes = size_of::<GET_VIRTUAL_DISK_INFO>() as u32;
    // SAFETY: the buffer is the whole structure, as `bytes` says.
    let error = unsafe { GetVirtualDiskInformation(disk.0, &mut bytes, &mut info, null_mut()) };
    assert_eq!(error, 0);
    // SAFETY: asked for its size, Windows filled in that part.
    unsafe { info.Anonymous.Size.VirtualSize }
}

/// What Windows finds on the disk.
pub(crate) fn read_by_windows(path: &Path) -> Vec<u8> {
    let plain = path.with_extension("copy.vhd");
    make(&plain, &New { source: Some(path), sector: 512, fixed: true, ..New::default() });
    let mut contents = fs::read(&plain).unwrap();
    fs::remove_file(plain).unwrap();
    contents.truncate(contents.len() - 512);
    contents
}

/// Has Windows write `contents` to a new VHDX.
pub(crate) fn written_by_windows(path: &Path, contents: &[u8], new: New<'_>) {
    let plain = path.with_extension("source.vhd");
    make(&plain, &New { size: contents.len(), sector: 512, fixed: true, ..New::default() });
    let file = File::options().write(true).open(&plain).unwrap();
    crate::os::FileExt::write_all_at(&file, contents, 0).unwrap();
    drop(file);
    make(path, &New { source: Some(&plain), ..new });
    fs::remove_file(plain).unwrap();
}

/// The way a machine opens it.
fn ours(path: &Path) -> Result<Arc<dyn BlockBackend>, String> {
    open_machine_disk(&MachineConfig::default(), &DiskSpec::from_path(path.into()), "vhdx".into())
}

fn some_contents(len: usize) -> Vec<u8> {
    let mut random = Random(len as u64);
    let mut contents = vec![0; len];
    for _ in 0..5 {
        let (at, pages) = (random.below(len / 4096 - 200) * 4096, random.below(200));
        let data = random.bytes(pages * 4096);
        contents[at..at + data.len()].copy_from_slice(&data);
    }
    contents
}

#[test]
fn we_and_windows_read_what_the_other_has_written() {
    let dir = tempfile::tempdir().unwrap();
    // 0 is the size Windows takes by itself, 32 MiB.
    for (block, fixed) in [(M, false), (2 * M, false), (0, false), (M, true)] {
        let path = dir.path().join(format!("{block}-{fixed}.vhdx"));
        let mut model = some_contents(20 * M);
        written_by_windows(&path, &model, New { block, sector: 512, fixed, ..New::default() });
        let before = fs::metadata(&path).unwrap().len();
        let mut random = Random(block as u64);
        for _ in 0..2 {
            let disk = ours(&path).unwrap();
            assert_same(&read(disk.as_ref(), 0, model.len()), &model, "Windows wrote it");
            play(disk.as_ref(), &mut model, &mut random, 25);
            drop(disk);
            for only_read in [true, false] {
                let opened = open_by_windows(&path, only_read).unwrap();
                assert_eq!(size_by_windows(&opened), model.len() as u64);
            }
            assert_same(&read_by_windows(&path), &model, "we wrote it");
        }
        assert!(!fixed || fs::metadata(&path).unwrap().len() == before);
    }

    // Windows has no plain file with sectors of 4 KiB, so it copies to another VHDX.
    let (path, copy) = (dir.path().join("4k.vhdx"), dir.path().join("4k-copy.vhdx"));
    make(&path, &New { size: 20 * M, block: M, sector: 4096, ..New::default() });
    let mut model = vec![0; 20 * M];
    let disk = ours(&path).unwrap();
    assert_eq!(disk.logical_block_size(), 4096);
    play(disk.as_ref(), &mut model, &mut Random(4), 25);
    drop(disk);
    make(&copy, &New { source: Some(&path), sector: 4096, fixed: true, ..New::default() });
    assert_same(&read(ours(&copy).unwrap().as_ref(), 0, model.len()), &model, "copied by Windows");
}

/// As large as Windows makes them, with files of less than 100 MiB. In blocks of 1 MiB the table alone is a file of
/// 512 MiB, so that isn't made here.
#[test]
fn the_largest_disks_of_windows_are_used() {
    const TIB: usize = 1 << 40;
    let dir = tempfile::tempdir().unwrap();
    for (size, block) in [(64 * TIB, 32 * M), (16 * TIB, 2 * M)] {
        let path = dir.path().join(format!("{block}.vhdx"));
        make(&path, &New { size, block, sector: 512, ..New::default() });
        let before = fs::metadata(&path).unwrap().len();
        for round in 1..3 {
            let disk = ours(&path).unwrap();
            assert_eq!(disk.capacity_bytes(), size as u64);
            for at in [0, size / 3 / M * M, size - 4096] {
                assert_same(&read(disk.as_ref(), at, 4096), &[round - 1; 4096], "from before");
                write(disk.as_ref(), at, &[round; 4096]).unwrap();
            }
            drop(disk);
            assert_eq!(size_by_windows(&open_by_windows(&path, false).unwrap()), size as u64);
        }
        assert!(fs::metadata(&path).unwrap().len() <= before + 3 * block as u64);
    }
}

#[test]
fn a_chain_of_snapshots_reads_the_same_in_windows() {
    let dir = tempfile::tempdir().unwrap();
    let place = |name: &str| dir.path().join(name);
    // As the app does it: each snapshot is the disk of before, moved, and a new disk is made on it.
    fs::create_dir(place("snapshots")).unwrap();
    let (first, second, disk) = (place("snapshots/1.vhdx"), place("snapshots/2.vhdx"), place("disk.vhdx"));
    let mut model = some_contents(20 * M);
    let mut random = Random(5);
    written_by_windows(&first, &model, New { block: 2 * M, sector: 512, ..New::default() });
    let mut told = Vec::new();
    for (path, parent) in [(&second, &first), (&disk, &second)] {
        make(path, &New { parent: Some(parent), ..New::default() });
        told.push(model.clone());
        let ours = ours(path).unwrap();
        assert_same(&read(ours.as_ref(), 0, model.len()), &model, "nothing written yet");
        play(ours.as_ref(), &mut model, &mut random, 12);
        drop(ours);
        assert_same(&read_by_windows(path), &model, "on what it is made on");
    }
    assert_same(&read_by_windows(&first), &told[0], "the snapshot is as it was");

    // Windows puts the disk's own blocks into the snapshot it is made on.
    let opened = open_by_windows(&disk, false).unwrap();
    let mut parameters =
        MERGE_VIRTUAL_DISK_PARAMETERS { Version: MERGE_VIRTUAL_DISK_VERSION_2, ..Default::default() };
    parameters.Anonymous.Version2.MergeSourceDepth = 1;
    parameters.Anonymous.Version2.MergeTargetDepth = 2;
    // SAFETY: the handle is open, and the parameters outlive the call, which waits to finish.
    assert_eq!(unsafe { MergeVirtualDisk(opened.0, MERGE_VIRTUAL_DISK_FLAG_NONE, &parameters, null()) }, 0);
    drop(opened);
    assert_same(&read(ours(&second).unwrap().as_ref(), 0, model.len()), &model, "merged by Windows");

    // Once somebody writes to a snapshot, nothing that was made on it can be right.
    write(ours(&first).unwrap().as_ref(), 0, &[1; 512]).unwrap();
    let refused = ours(&second).err().unwrap();
    assert!(refused.contains("1.vhdx was written to since"), "{refused}");
    assert!(open_by_windows(&second, true).is_err());
}

/// The app moves a machine by copying its folder, telling each disk where its own snapshot is now, and only
/// then deleting the old copy, which until then is as good a match.
#[test]
fn a_machine_that_was_moved_is_read_from_its_new_place() {
    let dir = tempfile::tempdir().unwrap();
    let place = |name: &str| dir.path().join(name);
    let mut model = some_contents(8 * M);
    for folder in ["old", "old/snapshots", "new", "new/snapshots"] {
        fs::create_dir(place(folder)).unwrap();
    }
    let new = New { block: M, sector: 512, ..New::default() };
    written_by_windows(&place("old/snapshots/1.vhdx"), &model, new);
    make(&place("old/disk.vhdx"), &New { parent: Some(&place("old/snapshots/1.vhdx")), ..New::default() });
    let disk = ours(&place("old/disk.vhdx")).unwrap();
    play(disk.as_ref(), &mut model, &mut Random(31), 12);
    drop(disk);
    // The snapshot has another name than it had.
    fs::copy(place("old/snapshots/1.vhdx"), place("new/snapshots/2.vhdx")).unwrap();
    fs::copy(place("old/disk.vhdx"), place("new/disk.vhdx")).unwrap();

    let mut parameters =
        OPEN_VIRTUAL_DISK_PARAMETERS { Version: OPEN_VIRTUAL_DISK_VERSION_2, ..Default::default() };
    let mut handle: HANDLE = null_mut();
    let (path, parent) = (wide(&place("new/disk.vhdx")), wide(&place("new/snapshots/2.vhdx")));
    let mut info =
        SET_VIRTUAL_DISK_INFO { Version: SET_VIRTUAL_DISK_INFO_PARENT_PATH_WITH_DEPTH, ..Default::default() };
    info.Anonymous.ParentPathWithDepthInfo =
        SET_VIRTUAL_DISK_INFO_0_0 { ChildDepth: 1, ParentFilePath: parent.as_ptr() };
    parameters.Anonymous.Version2.GetInfoOnly = 0;
    // SAFETY: every pointer is to a value that outlives the calls, and the paths end in a zero.
    unsafe {
        let (kind, flags) = (kind(&place("new/disk.vhdx")), OPEN_VIRTUAL_DISK_FLAG_NO_PARENTS);
        let none = VIRTUAL_DISK_ACCESS_NONE;
        assert_eq!(OpenVirtualDisk(&kind, path.as_ptr(), none, flags, &parameters, &mut handle), 0);
        let opened = Opened(handle);
        assert_eq!(SetVirtualDiskInformation(opened.0, &info), 0);
    }
    let disk = ours(&place("new/disk.vhdx")).unwrap();
    assert_same(&read(disk.as_ref(), 0, model.len()), &model, "moved");
    // What it reads from is held against changes, and the old copy isn't.
    let writable = |name: &str| File::options().write(true).open(place(name)).is_ok();
    assert!(writable("old/snapshots/1.vhdx") && !writable("new/snapshots/2.vhdx"));
}

/// A disk that is in part in the one below, sector by sector, as Hyper-V makes them and we don't.
#[test]
fn windows_finds_the_same_sectors_in_a_disk_made_on_another() {
    let dir = tempfile::tempdir().unwrap();
    let (mut child, mut wanted, below, below_file) = on_every_state(512);
    fs::write(dir.path().join("below.vhdx"), below_file.image().bytes()).unwrap();
    // Windows copies no disk that is larger than the one below, unless it made it so itself.
    child.disk = below.capacity_bytes() as usize;
    wanted.truncate(child.disk);
    let path = dir.path().join("child.vhdx");
    child.parent.as_mut().unwrap().1[0].1 = r".\below.vhdx".into();
    fs::write(&path, child.build()).unwrap();
    let disk = ours(&path).unwrap();
    assert_same(&read(disk.as_ref(), 0, wanted.len()), &wanted, "ours");
    drop(disk);
    assert_same(&read_by_windows(&path), &wanted, "Windows'");
    let disk = ours(&path).unwrap();
    for at in [5 * 512, M - 512, 7 * M + 41 * 512, 5 * M] {
        write(disk.as_ref(), at, &[0x44; 1536]).unwrap();
        wanted[at..at + 1536].fill(0x44);
    }
    drop(disk);
    assert_same(&read_by_windows(&path), &wanted, "Windows', with what we wrote");
}

/// Windows has the end of the last block, which the snapshot lacks, in the new disk, and the rest of that
/// block in the snapshot. What is behind it is in no state that a new disk's blocks have.
#[test]
fn a_disk_that_windows_has_grown_over_its_snapshot_reads_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let (below, path) = (dir.path().join("below.vhdx"), dir.path().join("disk.vhdx"));
    let mut model = Random(12).bytes(7 * M + 9 * 512);
    written_by_windows(&below, &model, New { block: 2 * M, sector: 512, ..New::default() });
    make(&path, &New { parent: Some(&below), ..New::default() });
    model.resize(12 * M, 0);
    let mut larger =
        RESIZE_VIRTUAL_DISK_PARAMETERS { Version: RESIZE_VIRTUAL_DISK_VERSION_1, ..Default::default() };
    larger.Anonymous.Version1.NewSize = model.len() as u64;
    let opened = open_by_windows(&path, false).unwrap();
    // SAFETY: the handle is open, and the parameters outlive the call, which waits to finish.
    assert_eq!(unsafe { ResizeVirtualDisk(opened.0, RESIZE_VIRTUAL_DISK_FLAG_NONE, &larger, null()) }, 0);
    drop(opened);
    let entry = u64::from_le_bytes(fs::read(&path).unwrap()[maker::TABLE + 3 * 8..][..8].try_into().unwrap());
    assert_eq!(entry & 7, PARTIAL, "or this tests nothing");

    assert_same(&read(ours(&path).unwrap().as_ref(), 0, model.len()), &model, "grown by Windows");
    let disk = ours(&path).unwrap();
    write(disk.as_ref(), 7 * M + 5 * 512, &[1; 8 * 512]).unwrap();
    model[7 * M + 5 * 512..][..8 * 512].fill(1);
    play(disk.as_ref(), &mut model, &mut Random(13), 12);
    drop(disk);
    assert_same(&read_by_windows(&path), &model, "written by us");
}

#[test]
fn windows_goes_on_after_a_power_cut_as_we_do() {
    let dir = tempfile::tempdir().unwrap();
    let maker = Maker::dynamic(3 * M, M, 512);
    let run = run(Image::of(&maker.build()), vec![0; maker.disk], None, 6, 45);
    let mut random = Random(6);
    let mut drive = Drive::new(run.start.clone(), &run.events);
    let mut replayed = 0;
    for count in (0..run.events.len()).step_by(run.events.len() / 40) {
        let image = drive.cut(count, |_| random.below(3) != 0);
        let file = Arc::new(Fake::new(image.clone()));
        let disk = open_with(&file, None, options(BlockFlushMode::Full, true)).unwrap();
        let found = read(&disk, 0, maker.disk);
        let log = disk.tables.read().unwrap().headers.log_guid();
        drop(disk);
        let path = dir.path().join(format!("{count}.vhdx"));
        fs::write(&path, image.bytes()).unwrap();
        drop(open_by_windows(&path, false).unwrap_or_else(|e| panic!("after {count}: {e:#x}")));
        if log != Guid::ZERO {
            replayed += 1;
            let file = Medium::File(File::open(&path).unwrap());
            assert_eq!(Headers::read(&file).unwrap().log_guid(), Guid::ZERO, "Windows has replayed the log");
        }
        assert_same(&read_by_windows(&path), &found, &format!("after {count}"));
        fs::remove_file(path).unwrap();
    }
    assert!(replayed > 5, "only {replayed} had something in the log");
}

#[test]
fn a_disk_has_one_user_that_writes_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let (below, path) = (dir.path().join("below.vhdx"), dir.path().join("disk.vhdx"));
    make(&below, &New { size: 8 * M, block: M, sector: 512, ..New::default() });
    make(&path, &New { parent: Some(&below), ..New::default() });
    let disk = ours(&path).unwrap();
    assert!(ours(&path).err().unwrap().contains("in use"));
    assert_eq!(open_by_windows(&path, false).err(), Some(ERROR_SHARING_VIOLATION));
    assert!(ours(&below).err().unwrap().contains("in use"), "nor may the one below change");
    assert!(File::options().write(true).open(&below).is_err());
    drop(disk);
    let windows = open_by_windows(&path, false).unwrap();
    assert!(ours(&path).err().unwrap().contains("in use"));
    drop(windows);
    drop(ours(&path).unwrap());
}

/// The files a throwaway run was given, byte for byte as they were, and with nothing beside them.
#[test]
fn a_throwaway_run_only_reads_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let maker = Maker::dynamic(3 * M, M, 512);
    let run = run(Image::of(&maker.build()), vec![0; maker.disk], None, 8, 30);
    // One that is closed, and one with something left in its log.
    let count = run.events.iter().rposition(super::touches_table).unwrap();
    let left = Drive::new(run.start.clone(), &run.events).cut(count, |_| true).bytes();
    let closed = Drive::new(run.start.clone(), &run.events).cut(run.events.len(), |_| true).bytes();
    let path: PathBuf = dir.path().join("disk.VHDX");
    for file in [closed, left] {
        fs::write(&path, &file).unwrap();
        for cow in [DiskCowMode::Auto, DiskCowMode::Overlay] {
            let cfg = MachineConfig { disk_cow: cow, ..MachineConfig::default() };
            let open = || open_machine_disk(&cfg, &DiskSpec::from_path(path.clone()), "vhdx".into()).unwrap();
            let disk = open();
            assert!(!disk.read_only());
            let mut model = read(disk.as_ref(), 0, maker.disk);
            play(disk.as_ref(), &mut model, &mut Random(9), 25);
            disk.flush().unwrap();
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            drop(disk);
            assert!(fs::read(&path).unwrap() == file, "{cow:?}");
        }
        let read_only = DiskSpec { read_only: true, ..DiskSpec::from_path(path.clone()) };
        let disk = open_machine_disk(&MachineConfig::default(), &read_only, "vhdx".into()).unwrap();
        assert!(disk.read_only() && write(disk.as_ref(), 0, &[1; 512]).is_err());
        assert!(disk.discard(0, M as u64).is_err() && disk.write_zeroes(0, M as u64, true).is_err());
        disk.flush().unwrap();
        drop(disk);
        assert!(fs::read(&path).unwrap() == file);
    }
    let cfg = MachineConfig { disk_cow: DiskCowMode::Reflink, ..MachineConfig::default() };
    assert!(open_machine_disk(&cfg, &DiskSpec::from_path(path), "vhdx".into()).is_err());
}

/// What a guest writes to its raw disk must not have it taken for a VHDX, which can name other files.
#[test]
fn the_name_says_what_is_a_vhdx() {
    let dir = tempfile::tempdir().unwrap();
    let (raw, named) = (dir.path().join("disk.raw"), dir.path().join("disk.vhdx"));
    let file = Maker::dynamic(3 * M, M, 512).build();
    fs::write(&raw, &file).unwrap();
    fs::write(&named, vec![0x5a; 4 * M]).unwrap();
    assert!(ours(&raw).err().unwrap().contains("don't rename the file"));
    assert!(ours(&named).err().unwrap().contains("not a VHDX file"));
    assert!(fs::read(&raw).unwrap() == file && fs::read(&named).unwrap() == vec![0x5a; 4 * M]);
}
