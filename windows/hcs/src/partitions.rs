//! A host drive's partitions, for a guest to start the system installed on some of them: the
//! drive's GPT as Windows reads it, and each chosen partition opened through its own volume and
//! locked for as long as it's held, so nothing else on the host can use it meanwhile. Only these
//! handles are ever written through, so the drive's other partitions can't be touched from here.

use crate::disk::partition_volume;
use crate::error::{Error, Result};
use crate::guest_volume::GuestVolume;
use crate::host_drive::{Descriptor, property};
use crate::text::{from_wide, wide};
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, DRIVE_LAYOUT_INFORMATION_EX, FSCTL_ALLOW_EXTENDED_DASD_IO, FSCTL_DISMOUNT_VOLUME,
    FSCTL_LOCK_VOLUME, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX,
    IOCTL_DISK_GET_PARTITION_INFO_EX, IOCTL_STORAGE_QUERY_PROPERTY, PARTITION_INFORMATION_EX,
    PARTITION_STYLE_GPT, PropertyStandardQuery, STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
    StorageAccessAlignmentProperty, StorageDeviceProperty,
};
use windows_sys::core::GUID;

/// Room for every partition a GPT can hold.
const MOST_PARTITIONS: usize = 128;

/// A drive, as a guest's disk made from its partitions needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    pub number: u32,
    /// Its maker and model, as it tells them, such as "Samsung SSD 9100 PRO 2TB". Empty if it doesn't.
    pub name: String,
    pub serial: String,
    /// Its GPT's own GUID, as the GPT stores it.
    pub guid: [u8; 16],
    pub block_size: u32,
    pub physical_block_size: u32,
    pub size: u64,
    pub partitions: Vec<DrivePartition>,
}

/// One of a GPT drive's partitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrivePartition {
    /// Windows' number for it, as in `\Device\Harddisk1\Partition2`, which counts from 1.
    pub number: u32,
    pub offset: u64,
    pub length: u64,
    /// Its type and its own GUID as a GPT stores them.
    pub type_guid: [u8; 16],
    pub guid: [u8; 16],
    pub attributes: u64,
    pub name: String,
}

/// A GUID's bytes in the order a GPT stores them.
pub fn guid_bytes(guid: &GUID) -> [u8; 16] {
    let mut bytes = [0u8; 16];
    bytes[0..4].copy_from_slice(&guid.data1.to_le_bytes());
    bytes[4..6].copy_from_slice(&guid.data2.to_le_bytes());
    bytes[6..8].copy_from_slice(&guid.data3.to_le_bytes());
    bytes[8..16].copy_from_slice(&guid.data4);
    bytes
}

/// A handle closed when dropped.
pub(crate) struct Owned(pub HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and isn't used after this.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

pub(crate) fn open(path: &str, access: u32, flags: u32) -> Result<HANDLE> {
    let text = wide(path);
    // SAFETY: the path ends in a zero; the handle is closed by whoever takes it.
    let handle = unsafe {
        CreateFileW(
            text.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            flags,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(Error::last(format!("Opening {path}")));
    }
    Ok(handle)
}

/// Asks `handle` with no input, into `output`. Returns how much it wrote.
///
/// # Safety
/// `output` is the type the control code `code` writes, or room for it.
pub(crate) unsafe fn ask<T>(handle: HANDLE, code: u32, output: &mut T, doing: &str) -> Result<u32> {
    let mut written = 0;
    // SAFETY: the caller says `output` is what `code` writes; its size is given.
    let asked = unsafe {
        DeviceIoControl(
            handle,
            code,
            null(),
            0,
            (output as *mut T).cast(),
            size_of::<T>() as u32,
            &mut written,
            null_mut(),
        )
    };
    if asked == 0 {
        return Err(Error::last(doing));
    }
    Ok(written)
}

/// The drive numbered `number`, as in `\\.\PhysicalDrive1`, and its partitions. Only GPT drives. All of
/// it is asked through one handle, so it's all of one drive; nothing can be read or written with it.
pub fn drive(number: u32) -> Result<Drive> {
    let path = format!(r"\\.\PhysicalDrive{number}");
    let handle = Owned(open(&path, 0, 0)?);
    // SAFETY: an all-zero geometry is valid, and the call fills it.
    let mut geometry: DISK_GEOMETRY_EX = unsafe { std::mem::zeroed() };
    // SAFETY: IOCTL_DISK_GET_DRIVE_GEOMETRY_EX writes a DISK_GEOMETRY_EX.
    unsafe {
        ask(handle.0, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut geometry, &format!("Reading {path}'s size"))
    }?;
    let block_size = geometry.Geometry.BytesPerSector;
    let physical_block_size = physical_sector(handle.0).unwrap_or(block_size);

    #[repr(C)]
    struct Layout {
        head: DRIVE_LAYOUT_INFORMATION_EX,
        more: [PARTITION_INFORMATION_EX; MOST_PARTITIONS - 1],
    }
    // SAFETY: an all-zero layout is valid, and the call fills what it needs of it.
    let mut layout: Layout = unsafe { std::mem::zeroed() };
    // SAFETY: IOCTL_DISK_GET_DRIVE_LAYOUT_EX writes a DRIVE_LAYOUT_INFORMATION_EX whose entries run
    // on past its own one, into `more`.
    unsafe {
        ask(handle.0, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &mut layout, &format!("Reading {path}'s partitions"))
    }?;
    if layout.head.PartitionStyle != PARTITION_STYLE_GPT as u32 {
        return Err(Error::new(format!("{path} isn't a GPT drive"), -1, None));
    }
    // SAFETY: the drive is GPT, so its GPT half is the one Windows filled.
    let guid = guid_bytes(&unsafe { layout.head.Anonymous.Gpt }.DiskId);
    let (name, serial) = name_and_serial(handle.0);
    let count = (layout.head.PartitionCount as usize).min(MOST_PARTITIONS);
    let entries = std::iter::once(&layout.head.PartitionEntry[0]).chain(layout.more.iter()).take(count);
    let partitions = entries
        .filter(|entry| entry.PartitionNumber != 0 && entry.PartitionLength > 0)
        .map(|entry| {
            // SAFETY: the drive is GPT, so each entry's GPT half is the one Windows filled.
            let gpt = unsafe { entry.Anonymous.Gpt };
            DrivePartition {
                number: entry.PartitionNumber,
                offset: entry.StartingOffset as u64,
                length: entry.PartitionLength as u64,
                type_guid: guid_bytes(&gpt.PartitionType),
                guid: guid_bytes(&gpt.PartitionId),
                attributes: gpt.Attributes,
                name: from_wide(&gpt.Name),
            }
        })
        .collect();
    let size = geometry.DiskSize as u64;
    Ok(Drive { number, name, serial, guid, block_size, physical_block_size, size, partitions })
}

/// The maker and model that a drive tells, and its serial number.
fn name_and_serial(handle: HANDLE) -> (String, String) {
    let said = property(handle, StorageDeviceProperty).and_then(|answer| Descriptor::read(&answer));
    let Some(Descriptor { vendor, product, serial, .. }) = said else { return Default::default() };
    let name = if vendor.is_empty() || product.starts_with(&vendor) {
        product
    } else {
        format!("{vendor} {product}")
    };
    (name, serial)
}

fn physical_sector(handle: HANDLE) -> Option<u32> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageAccessAlignmentProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    // SAFETY: an all-zero descriptor is valid.
    let mut descriptor: STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut written = 0;
    // SAFETY: the input is a STORAGE_PROPERTY_QUERY and the output the descriptor it asks for.
    let asked = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&raw mut descriptor).cast(),
            size_of::<STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR>() as u32,
            &mut written,
            null_mut(),
        )
    };
    (asked != 0 && descriptor.BytesPerPhysicalSector != 0).then_some(descriptor.BytesPerPhysicalSector)
}

/// The first `bytes` of `partition` of `drive`, both as [`drive`] read them, through the system's
/// cache and without locking it or writing anything: enough for a file system's signature. A
/// partition another holds locked (a machine running from it) can't be read.
pub fn read_head(drive: &Drive, partition: &DrivePartition, bytes: usize) -> Result<Vec<u8>> {
    let path = partition_path(drive, partition);
    let file =
        open_expected(&Says::of(drive, partition), GENERIC_READ, |access| open_file(&path, access, 0))?;
    let mut head = vec![0u8; bytes];
    let mut done = 0;
    while done < head.len() {
        match file.seek_read(&mut head[done..], done as u64) {
            Ok(0) => break,
            Ok(got) => done += got,
            Err(error) => return Err(Error::io(format!("Reading the start of {path}"), error)),
        }
    }
    head.truncate(done);
    Ok(head)
}

/// The files of `partition` of `drive`, both as [`drive`] read them, through its volume, which needs
/// no drive letter.
pub fn volume(drive: &Drive, partition: &DrivePartition) -> Result<GuestVolume> {
    let root = partition_volume(drive.number, partition.number).ok_or_else(|| {
        let (partition, drive) = (partition.number, drive.number);
        Error::new(format!("Windows has no volume for partition {partition} of drive {drive}"), -1, None)
    })?;
    let volume =
        GuestVolume::open(&root).map_err(|error| Error::io(format!("Opening {}", root.display()), error))?;
    // The volume's name stays with its partition, and is asked once its files are open. Without its
    // last backslash it's the volume itself, not the folder at its root.
    let name = root.to_string_lossy();
    fitting(open_file(name.trim_end_matches('\\'), 0, 0)?, &Says::of(drive, partition))?;
    Ok(volume)
}

fn partition_path(drive: &Drive, partition: &DrivePartition) -> String {
    format!(r"\\?\GLOBALROOT\Device\Harddisk{}\Partition{}", drive.number, partition.number)
}

fn open_file(path: &str, access: u32, flags: u32) -> Result<File> {
    let handle = open(path, access, flags)?;
    // SAFETY: the handle was just opened, is valid, and is owned by the file from here on.
    Ok(unsafe { File::from_raw_handle(handle as _) })
}

/// What an open partition says that it is, whatever numbers its path had.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Says {
    /// Of the drive that it's on.
    serial: String,
    guid: [u8; 16],
    offset: u64,
    length: u64,
}

impl Says {
    /// What `partition` of `drive` has to say.
    fn of(drive: &Drive, partition: &DrivePartition) -> Says {
        Says {
            serial: drive.serial.clone(),
            guid: partition.guid,
            offset: partition.offset,
            length: partition.length,
        }
    }
}

/// An open partition, or a stand-in for one.
trait Opened: Sized {
    fn says(&self) -> Result<Says>;
}

impl Opened for File {
    fn says(&self) -> Result<Says> {
        let handle = self.as_raw_handle() as HANDLE;
        // SAFETY: an all-zero description is valid, and the call fills it.
        let mut part: PARTITION_INFORMATION_EX = unsafe { std::mem::zeroed() };
        // SAFETY: IOCTL_DISK_GET_PARTITION_INFO_EX writes a PARTITION_INFORMATION_EX.
        unsafe { ask(handle, IOCTL_DISK_GET_PARTITION_INFO_EX, &mut part, "Asking a partition what it is") }?;
        if part.PartitionStyle != PARTITION_STYLE_GPT {
            return Err(Error::new("The partition isn't a GPT drive's", -1, None));
        }
        Ok(Says {
            serial: name_and_serial(handle).1,
            // SAFETY: the partition is a GPT's, so its GPT half is the one Windows filled.
            guid: guid_bytes(&unsafe { part.Anonymous.Gpt }.PartitionId),
            offset: part.StartingOffset as u64,
            length: part.PartitionLength as u64,
        })
    }
}

/// `partition`, if it says that it's the `expected` one.
fn fitting<P: Opened>(partition: P, expected: &Says) -> Result<P> {
    if partition.says()? != *expected {
        return Err(Error::new(
            "The partition isn't the one that was chosen any more, so nothing is done with it",
            -1,
            None,
        ));
    }
    Ok(partition)
}

/// The partition that `open` opens with `access`, if it's the `expected` one. It's opened with no
/// access first, and with this one only once that one fits; then it's asked again, as its numbers could
/// be another's by then.
fn open_expected<P: Opened>(expected: &Says, access: u32, open: impl Fn(u32) -> Result<P>) -> Result<P> {
    fitting(open(0)?, expected)?;
    fitting(open(access)?, expected)
}

/// A partition opened to be read and written past the system's cache, and locked: no one else on
/// the host can open it to write, nor mount it, until this is dropped.
pub struct Locked {
    file: File,
    pub length: u64,
}

impl Locked {
    /// Opens and locks `partition` of `drive`, both as [`drive`] read them. Fails if another is there
    /// now, or if anything on the host has it open, as it does a mounted volume in use.
    pub fn open(drive: &Drive, partition: &DrivePartition) -> Result<Locked> {
        let path = partition_path(drive, partition);
        let file = open_expected(&Says::of(drive, partition), GENERIC_READ | GENERIC_WRITE, |access| {
            open_file(&path, access, FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH)
        })?;
        let drive = drive.number;
        let control = |code: u32, doing: String| -> Result<()> {
            let mut written = 0;
            // SAFETY: both codes take and give nothing.
            let asked = unsafe {
                DeviceIoControl(
                    file.as_raw_handle() as HANDLE,
                    code,
                    null(),
                    0,
                    null_mut(),
                    0,
                    &mut written,
                    null_mut(),
                )
            };
            if asked == 0 { Err(Error::last(doing)) } else { Ok(()) }
        };
        control(
            FSCTL_LOCK_VOLUME,
            format!("Locking partition {} of drive {drive}, which may be in use", partition.number),
        )?;
        // A file system Windows had mounted on it, idle, goes; the lock keeps it from coming back.
        control(
            FSCTL_DISMOUNT_VOLUME,
            format!("Dismounting partition {} of drive {drive}", partition.number),
        )?;
        // A volume's handle reads and writes only as far as the file system on it says it runs, and
        // FAT ends short of its partition: the guest reads the whole partition. A volume with no file
        // system Windows knows (RAW) refuses the switch, as it already reaches the whole partition.
        let _ = control(FSCTL_ALLOW_EXTENDED_DASD_IO, String::new());
        Ok(Locked { file, length: partition.length })
    }

    /// Whether that many bytes from `offset` on are all the partition's. Whoever asks for them sees to that too,
    /// and here it doesn't depend on that.
    fn holds(&self, offset: u64, bytes: usize) -> std::io::Result<()> {
        let end = u64::try_from(bytes).ok().and_then(|bytes| offset.checked_add(bytes));
        if end.is_some_and(|end| end <= self.length) {
            return Ok(());
        }
        Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "that is past the partition's end"))
    }

    /// Fills `buffer` from `offset` bytes into the partition. Both are whole sectors, and the
    /// buffer is aligned to one. If any of it is past the partition's end, nothing is read.
    pub fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
        self.holds(offset, buffer.len())?;
        let mut done = 0;
        while done < buffer.len() {
            let got = self.file.seek_read(&mut buffer[done..], offset + done as u64)?;
            if got == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            done += got;
        }
        Ok(())
    }

    /// The same the other way: all of `buffer` is within the partition, or none of it is written.
    pub fn write_at(&self, offset: u64, buffer: &[u8]) -> std::io::Result<()> {
        self.holds(offset, buffer.len())?;
        let mut done = 0;
        while done < buffer.len() {
            let wrote = self.file.seek_write(&buffer[done..], offset + done as u64)?;
            if wrote == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            done += wrote;
        }
        Ok(())
    }

    pub fn flush(&self) -> std::io::Result<()> {
        self.file.sync_all()
    }
}

#[cfg(test)]
mod tests;
