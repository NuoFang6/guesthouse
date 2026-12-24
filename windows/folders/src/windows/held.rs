// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What is done with a file or a folder that is open. The server can do this in its container, where it could open
//! none of them: Windows looks at who may do what as something is opened, and from then on at the handle.

use std::fs::File;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::SystemTime;

use guesthouse_p9::wire::Qid;
use guesthouse_p9::{Errno, Timespec, dt, mode};
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_BASIC_INFORMATION, FILE_ID_BOTH_DIR_INFORMATION, FILE_INTERNAL_INFORMATION,
    FILE_STANDARD_INFORMATION, FileAttributeTagInformation, FileBasicInformation, FileEndOfFileInformation,
    FileFsFullSizeInformation, FileIdBothDirectoryInformation, FileInternalInformation,
    FileStandardInformation, NtQueryDirectoryFile, NtQueryInformationFile, NtQueryVolumeInformationFile,
    NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{NTSTATUS, STATUS_NO_MORE_FILES, UNICODE_STRING};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SPARSE_FILE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::errno::{Refused, nt};
use crate::names;

/// Windows' file times count 100 ns steps from 1601; this many of them is 1970.
const UNIX_EPOCH: i64 = 116_444_736_000_000_000;
const STEPS_IN_A_SECOND: i64 = 10_000_000;
/// The part of a listing that is read at once.
const LISTING_BYTES: usize = 64 << 10;
/// The bit of a reparse tag that says it redirects a name: `IsReparseTagNameSurrogate`. Others, such as a
/// compressed file's or one's that is kept in the cloud, are on files and folders like any other.
const NAME_SURROGATE: u32 = 0x2000_0000;
/// The least that a guest leaves free of a volume: this much, or a part of a small one.
const LEFT_FREE: u64 = 1 << 30;
const PART_LEFT_FREE: u64 = 20;
/// Where a write goes that is to be at the end, wherever that is by then.
const AT_THE_END: u64 = u64::MAX;

/// What a file or a folder is.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub attributes: u32,
    pub link: bool,
    pub id: u64,
    pub size: u64,
    pub allocated: u64,
    pub links: u32,
    pub accessed: i64,
    pub written: i64,
    pub changed: i64,
    pub created: i64,
}

impl Seen {
    /// Whether it may have holes, see [`super::tree::Folder::let_have_holes`].
    pub fn may_have_holes(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_SPARSE_FILE != 0
    }

    pub fn is_dir(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && !self.link
    }

    pub fn qid(&self) -> Qid {
        let ty = match (self.link, self.is_dir()) {
            (true, _) => Qid::SYMLINK,
            (_, true) => Qid::DIR,
            _ => Qid::FILE,
        };
        Qid { ty, version: (self.written ^ self.size as i64) as u32, path: self.id }
    }

    /// Windows says who may open a file in its access list, which a guest has no use for. It's told that everybody
    /// may do everything, but for a file that is read-only, and Windows refuses what isn't so.
    pub fn mode(&self) -> u32 {
        match (self.link, self.is_dir()) {
            (true, _) => mode::S_IFLNK | 0o777,
            (_, true) => mode::S_IFDIR | 0o777,
            _ if self.attributes & FILE_ATTRIBUTE_READONLY != 0 => mode::S_IFREG | 0o555,
            _ => mode::S_IFREG | 0o777,
        }
    }
}

/// One entry of a folder.
#[derive(Debug, Clone)]
pub struct Entry {
    pub qid: Qid,
    pub ty: u8,
    pub name: String,
}

/// A volume's room.
#[derive(Debug, Clone, Copy)]
pub struct Room {
    pub unit: u32,
    pub units: u64,
    pub free: u64,
    pub available: u64,
}

/// `FILE_FS_FULL_SIZE_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct FullSize {
    units: i64,
    available: i64,
    free: i64,
    sectors_in_unit: u32,
    bytes_in_sector: u32,
}

/// `FILE_ATTRIBUTE_TAG_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct AttributeTag {
    attributes: u32,
    tag: u32,
}

/// What `handle` has open.
pub fn look(handle: &impl AsRawHandle) -> Result<Seen, Refused> {
    let basic: FILE_BASIC_INFORMATION = query(handle, FileBasicInformation)?;
    let standard: FILE_STANDARD_INFORMATION = query(handle, FileStandardInformation)?;
    let internal: FILE_INTERNAL_INFORMATION = query(handle, FileInternalInformation)?;
    let link = basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        // One whose tag can't be read counts as a link.
        && query::<AttributeTag>(handle, FileAttributeTagInformation)
            .map_or(true, |info| info.tag & NAME_SURROGATE != 0);
    Ok(Seen {
        attributes: basic.FileAttributes,
        link,
        id: internal.IndexNumber as u64,
        size: standard.EndOfFile as u64,
        allocated: standard.AllocationSize as u64,
        links: standard.NumberOfLinks,
        accessed: basic.LastAccessTime,
        written: basic.LastWriteTime,
        changed: basic.ChangeTime,
        created: basic.CreationTime,
    })
}

/// Reads at `offset`, up to as much as there is room for. Nothing is there at the end of the file and after it.
pub fn read(file: &File, offset: u64, into: &mut [u8]) -> Result<usize, Refused> {
    // Numbers after that mean other places to Windows.
    let offset = i64::try_from(offset).map_err(|_| Refused(Errno::EINVAL))?;
    file.seek_read(into, offset as u64).map_err(Refused::from)
}

/// Writes at `offset`, or at the end, and says how much of `data` it took.
pub fn write(file: &File, offset: Option<u64>, data: &[u8]) -> Result<usize, Refused> {
    let offset = match offset {
        Some(offset) => i64::try_from(offset).map_err(|_| Refused(Errno::EINVAL))? as u64,
        None => AT_THE_END,
    };
    file.seek_write(data, offset).map_err(Refused::from)
}

/// Whether the volume of what `handle` has open can take `more` bytes and still have some left for its user.
pub fn has_room(handle: &impl AsRawHandle, more: u64) -> Result<(), Refused> {
    let room = room(handle)?;
    let bytes = |units: u64| units.saturating_mul(u64::from(room.unit));
    let left = LEFT_FREE.min(bytes(room.units) / PART_LEFT_FREE);
    if bytes(room.available) >= more.saturating_add(left) { Ok(()) } else { Err(Refused(Errno::ENOSPC)) }
}

pub fn room(handle: &impl AsRawHandle) -> Result<Room, Refused> {
    let mut info = FullSize::default();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open, and the structure is the class's and of the size given.
    nt(unsafe {
        NtQueryVolumeInformationFile(
            handle.as_raw_handle(),
            &mut status,
            (&raw mut info).cast(),
            size_of::<FullSize>() as u32,
            FileFsFullSizeInformation,
        )
    })?;
    Ok(Room {
        unit: info.sectors_in_unit.saturating_mul(info.bytes_in_sector),
        units: info.units as u64,
        free: info.free as u64,
        available: info.available as u64,
    })
}

pub fn resize(file: &File, size: u64) -> Result<(), Refused> {
    // The class is a structure with this number and nothing else.
    let size = i64::try_from(size).map_err(|_| Refused(Errno::EINVAL))?;
    set(file, FileEndOfFileInformation, &size)
}

/// Windows' time as the guest has it. One before 1970 is negative there, and goes over the wire as it is.
pub fn from_file_time(time: i64) -> Timespec {
    let since = time - UNIX_EPOCH;
    let nsec = since.rem_euclid(STEPS_IN_A_SECOND) * 100;
    Timespec { sec: since.div_euclid(STEPS_IN_A_SECOND) as u64, nsec: nsec as u64 }
}

/// The time now.
pub fn now() -> Result<i64, Refused> {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let time = Timespec { sec: since.as_secs(), nsec: u64::from(since.subsec_nanos()) };
    to_file_time(time).ok_or(Refused(Errno::EINVAL))
}

/// The other way. There is none for a time that Windows has no number for, and zero and less mean something else.
pub fn to_file_time(time: Timespec) -> Option<i64> {
    let nsec = i64::try_from(time.nsec).ok().filter(|nsec| *nsec < 1_000_000_000)?;
    let since = (time.sec as i64).checked_mul(STEPS_IN_A_SECOND)?.checked_add(nsec / 100)?;
    since.checked_add(UNIX_EPOCH).filter(|time| *time > 0)
}

/// What is in the open folder `folder`, which is `own`, with `.` and `..` first: itself, and `above`. A name that
/// the guest couldn't use is left out. `room` is asked for each with the bytes that it takes.
pub fn entries(
    folder: &OwnedHandle,
    own: &Seen,
    above: &Seen,
    room: &mut dyn FnMut(usize) -> Result<(), Refused>,
) -> Result<Vec<Entry>, Refused> {
    let dir = |name: &str, seen: &Seen| Entry { qid: seen.qid(), ty: dt::DIR, name: name.to_owned() };
    let mut entries = vec![dir(".", own), dir("..", above)];
    list(folder, None, &mut |found| {
        let Some(name) = String::from_utf16(&found.name).ok().filter(|name| names::plain(name).is_ok())
        else {
            return Ok(());
        };
        // The list may have room for as many again, as it grows.
        room(2 * size_of::<Entry>() + name.capacity())?;
        let qid = found.seen.qid();
        let ty = match qid.ty {
            Qid::SYMLINK => dt::LNK,
            Qid::DIR => dt::DIR,
            _ => dt::REG,
        };
        entries.push(Entry { qid, ty, name });
        Ok(())
    })?;
    Ok(entries)
}

/// One that a listing found.
pub struct Found {
    pub name: Vec<u16>,
    seen: Seen,
}

/// Gives `each` what is in the open folder `folder`, or what of it has the name `only`, its short one included.
pub fn list(
    folder: &OwnedHandle,
    only: Option<&[u16]>,
    each: &mut dyn FnMut(Found) -> Result<(), Refused>,
) -> Result<(), Refused> {
    let only = only.map(|name| UNICODE_STRING {
        Length: size_of_val(name) as u16,
        MaximumLength: size_of_val(name) as u16,
        Buffer: name.as_ptr().cast_mut(),
    });
    let mut buffer = vec![0u64; LISTING_BYTES / 8];
    let mut restart = true;
    loop {
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: the handle is an open folder, the name is as long as said, and so is the buffer.
        let code = unsafe {
            NtQueryDirectoryFile(
                folder.as_raw_handle(),
                null_mut(),
                None,
                null(),
                &mut status,
                buffer.as_mut_ptr().cast(),
                LISTING_BYTES as u32,
                FileIdBothDirectoryInformation,
                false,
                only.as_ref().map_or(null(), |name| name),
                restart,
            )
        };
        if code == STATUS_NO_MORE_FILES {
            return Ok(());
        }
        match nt(code) {
            // None has that name.
            Err(Refused(Errno::ENOENT)) if only.is_some() => return Ok(()),
            other => other?,
        }
        restart = false;
        let base = buffer.as_ptr().cast::<u8>();
        let mut offset = 0usize;
        loop {
            // SAFETY: the listing put whole entries in the buffer, each at the offset that the one before gives.
            // Unaligned, as the structure's end may be after the last one's.
            let info = unsafe { &*base.add(offset).cast::<FILE_ID_BOTH_DIR_INFORMATION>() };
            // SAFETY: as above, and the name is that many bytes from there.
            let name = unsafe {
                std::slice::from_raw_parts(
                    (&raw const info.FileName).cast::<u16>(),
                    info.FileNameLength as usize / 2,
                )
            };
            if name != [u16::from(b'.')] && name != [u16::from(b'.'); 2] {
                let link = info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
                    // Which is the tag then.
                    && info.EaSize & NAME_SURROGATE != 0;
                each(Found {
                    name: name.to_vec(),
                    seen: Seen {
                        attributes: info.FileAttributes,
                        link,
                        id: info.FileId as u64,
                        size: info.EndOfFile as u64,
                        allocated: info.AllocationSize as u64,
                        links: 1,
                        accessed: info.LastAccessTime,
                        written: info.LastWriteTime,
                        changed: info.ChangeTime,
                        created: info.CreationTime,
                    },
                })?;
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            offset += info.NextEntryOffset as usize;
        }
    }
}

fn query<T: Default>(handle: &impl AsRawHandle, class: i32) -> Result<T, Refused> {
    let mut info = T::default();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open, and the structure is the class's and of the size given.
    nt(unsafe {
        NtQueryInformationFile(
            handle.as_raw_handle(),
            &mut status,
            (&raw mut info).cast(),
            size_of::<T>() as u32,
            class,
        )
    })?;
    Ok(info)
}

pub fn set<T>(handle: &impl AsRawHandle, class: i32, info: &T) -> Result<(), Refused> {
    nt(set_raw(handle, class, info, size_of::<T>()))
}

/// `info` has to be of `length` bytes, and what the class wants.
pub fn set_raw<T>(handle: &impl AsRawHandle, class: i32, info: *const T, length: usize) -> NTSTATUS {
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open, and every caller here passes the class's structure with its length.
    unsafe { NtSetInformationFile(handle.as_raw_handle(), &mut status, info.cast(), length as u32, class) }
}
