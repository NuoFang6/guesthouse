// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A shared folder, and the only way that anything in it is opened.
//!
//! Whoever started this program has the folder open, by a handle that keeps it from being moved or put in another's
//! place. Every path is opened from that handle, in one call and with not a single link followed on the way, so
//! there is no moment between looking and opening at which a folder could be swapped for a link. No path is held
//! open: one that has been moved out of the folder isn't there any more the next time it's named.
//!
//! - Symbolic links, junctions and mount points are shown as links, may be renamed and removed, and never lead
//!   anywhere, wherever they point.
//! - A name is a plain one ([`crate::names`]) and the file's own. Windows' second, short one for it isn't taken.

use std::fs::File;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::SystemTime;

use guesthouse_p9::wire::Qid;
use guesthouse_p9::{Errno, Timespec, dt, mode};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_BASIC_INFORMATION, FILE_CREATE, FILE_DIRECTORY_FILE, FILE_DISPOSITION_INFORMATION,
    FILE_DISPOSITION_INFORMATION_EX, FILE_ID_BOTH_DIR_INFORMATION, FILE_INTERNAL_INFORMATION,
    FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION,
    FILE_STANDARD_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT, FileAttributeTagInformation,
    FileBasicInformation, FileDispositionInformation, FileDispositionInformationEx, FileEndOfFileInformation,
    FileFsFullSizeInformation, FileIdBothDirectoryInformation, FileInternalInformation,
    FileRenameInformation, FileRenameInformationEx, FileStandardInformation, NtCreateFile,
    NtQueryDirectoryFile, NtQueryInformationFile, NtQueryVolumeInformationFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, STATUS_INVALID_INFO_CLASS,
    STATUS_INVALID_PARAMETER, STATUS_NO_MORE_FILES, STATUS_NOT_SUPPORTED, UNICODE_STRING,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_WRITE_ATTRIBUTES,
    FILE_WRITE_DATA, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::errno::{self, Refused, nt};
use crate::names;

/// Windows' file times count 100 ns steps from 1601; this many of them is 1970.
const UNIX_EPOCH: i64 = 116_444_736_000_000_000;
const STEPS_IN_A_SECOND: i64 = 10_000_000;
/// The part of a listing that is read at once.
const LISTING_BYTES: usize = 64 << 10;
/// The bit of a reparse tag that says it redirects a name: `IsReparseTagNameSurrogate`. Others, such as a
/// compressed file's or one's that is kept in the cloud, are on files and folders like any other.
const NAME_SURROGATE: u32 = 0x2000_0000;
/// Of the two `...InformationEx` classes, as in Windows' SDK: put away at once even while somebody has it open, and
/// whatever its read-only attribute says.
const DISPOSITION_DELETE: u32 = 0x1 | 0x2 | 0x10;
const RENAME_REPLACE: u32 = 0x1 | 0x2 | 0x40;
/// Where a write goes that is to be at the end, wherever that is by then.
const AT_THE_END: u64 = u64::MAX;

/// A folder that is shared, by its open handle.
pub struct Folder {
    pub name: String,
    pub read_only: bool,
    pub root: OwnedHandle,
}

/// What a file or a folder is.
#[derive(Debug, Clone, Copy)]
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

/// Whether two names or paths are the same to Windows, which doesn't tell capitals from small letters.
pub fn same(one: &[u16], other: &[u16]) -> bool {
    // SAFETY: both texts are as long as said.
    let compared = unsafe {
        CompareStringOrdinal(one.as_ptr(), one.len() as i32, other.as_ptr(), other.len() as i32, 1)
    };
    compared == CSTR_EQUAL
}

/// The folder that `path` is in, and its last part.
fn split(path: &[u16]) -> (&[u16], &[u16]) {
    match path.iter().rposition(|&unit| unit == u16::from(b'\\')) {
        Some(at) => (&path[..at], &path[at + 1..]),
        None => (&[], path),
    }
}

/// How something is opened.
#[derive(Clone, Copy)]
struct Way {
    access: u32,
    disposition: u32,
    options: u32,
    attributes: u32,
}

const LOOK: Way = Way {
    access: FILE_READ_ATTRIBUTES,
    disposition: FILE_OPEN,
    options: FILE_OPEN_REPARSE_POINT,
    attributes: 0,
};

impl Folder {
    /// Opens `path`, which is of plain names with a `\` between each two, and empty for the shared folder itself.
    /// Says too whether it was made. A link on the way fails, and so does one at the end, unless `way` is to open the
    /// link itself.
    fn open_as(&self, path: &[u16], way: Way) -> Result<(OwnedHandle, bool), Refused> {
        let length = u16::try_from(path.len() * 2).map_err(|_| Refused(errno::ENAMETOOLONG))?;
        let name = UNICODE_STRING { Length: length, MaximumLength: length, Buffer: path.as_ptr().cast_mut() };
        let object = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.root.as_raw_handle(),
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            SecurityDescriptor: null(),
            SecurityQualityOfService: null(),
        };
        // One that isn't waited for is only asked and told what the file is, for which it needs no right to wait.
        let waits = if way.access & SYNCHRONIZE != 0 { FILE_SYNCHRONOUS_IO_NONALERT } else { 0 };
        let mut handle: HANDLE = null_mut();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: every pointer is to a value that outlives the call, and the name is as long as said.
        nt(unsafe {
            NtCreateFile(
                &mut handle,
                way.access,
                &object,
                &mut status,
                null(),
                way.attributes,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                way.disposition,
                way.options | waits,
                null(),
                0,
            )
        })?;
        // SAFETY: the call succeeded, so the handle is open and ours.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        // `FILE_CREATED`.
        Ok((handle, status.Information == 2))
    }

    /// The same, for what has the last name of `path` as its own.
    fn open(&self, path: &[u16], way: Way) -> Result<(OwnedHandle, bool), Refused> {
        let (handle, made) = self.open_as(path, way)?;
        if !made && self.is_short(path)? {
            return Err(Refused(Errno::ENOENT));
        }
        Ok((handle, made))
    }

    /// Whether the last name of `path`, which is there, is the short one that Windows made for a file beside its own.
    /// Such a name has a `~`, and no more than eight letters, a dot and three.
    fn is_short(&self, path: &[u16]) -> Result<bool, Refused> {
        let (folder, name) = split(path);
        if name.len() > 12 || !name.contains(&u16::from(b'~')) {
            return Ok(false);
        }
        // Windows finds a file by either name, and says its own.
        let mut is_own = false;
        list(&self.open_folder(folder)?, Some(name), &mut |found| {
            is_own |= same(&found.name, name);
            Ok(())
        })?;
        Ok(!is_own)
    }

    fn open_folder(&self, path: &[u16]) -> Result<OwnedHandle, Refused> {
        let access = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let way = Way { access, options: FILE_DIRECTORY_FILE, ..LOOK };
        self.open_as(path, way).map(|(handle, _)| handle)
    }

    /// What is at `path`. A link is one, whatever is behind it.
    pub fn look(&self, path: &[u16]) -> Result<Seen, Refused> {
        self.open(path, LOOK).and_then(|(handle, _)| look(&handle))
    }

    /// Opens the file at `path`.
    pub fn file(&self, path: &[u16], read: bool, write: bool) -> Result<File, Refused> {
        let way = Way { access: rights(read, write), options: FILE_NON_DIRECTORY_FILE, ..LOOK };
        self.open(path, way).map(|(handle, _)| handle.into())
    }

    /// Makes the file at `path`, or opens it if it's there and `anew` doesn't say that it mustn't be.
    pub fn make_file(&self, path: &[u16], how: Make) -> Result<File, Refused> {
        let way = Way {
            access: rights(how.read, how.write),
            disposition: if how.anew { FILE_CREATE } else { FILE_OPEN_IF },
            options: FILE_NON_DIRECTORY_FILE,
            attributes: if how.read_only { FILE_ATTRIBUTE_READONLY } else { FILE_ATTRIBUTE_NORMAL },
        };
        self.open(path, way).map(|(handle, _)| handle.into())
    }

    pub fn make_folder(&self, path: &[u16]) -> Result<Seen, Refused> {
        let way = Way {
            access: FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            disposition: FILE_CREATE,
            options: FILE_DIRECTORY_FILE,
            attributes: FILE_ATTRIBUTE_NORMAL,
        };
        self.open(path, way).and_then(|(handle, _)| look(&handle))
    }

    /// Removes the file, the link or the empty folder at `path`. `folder` says which of them is meant.
    pub fn remove(&self, path: &[u16], folder: bool) -> Result<(), Refused> {
        let (handle, _) = self.open(path, Way { access: DELETE | FILE_READ_ATTRIBUTES, ..LOOK })?;
        match (look(&handle)?.is_dir(), folder) {
            (true, false) => Err(Refused(Errno::EISDIR)),
            (false, true) => Err(Refused(Errno::ENOTDIR)),
            _ => dispose(&handle),
        }
    }

    /// Gives what is at `from` the path `to`, in place of what is there.
    pub fn rename(&self, from: &[u16], to: &[u16]) -> Result<(), Refused> {
        let (moved, _) =
            self.open(from, Way { access: DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE, ..LOOK })?;
        let what = look(&moved)?;
        let (folder, name) = split(to);
        match self.look(to) {
            // The same one, as when only its letters change.
            Ok(there) if there.id == what.id => {}
            Ok(there) => match (what.is_dir(), there.is_dir()) {
                (false, true) => return Err(Refused(Errno::EISDIR)),
                (true, false) => return Err(Refused(Errno::ENOTDIR)),
                // Windows puts no folder in another's place, not even an empty one's.
                (true, true) => self.remove(to, true)?,
                (false, false) => {}
            },
            // A short name's owner isn't what the guest means to replace, and neither may it be.
            Err(Refused(Errno::ENOENT)) if self.open_as(to, LOOK).is_ok() => {
                return Err(Refused(Errno::EEXIST));
            }
            Err(Refused(Errno::ENOENT)) => {}
            Err(refused) => return Err(refused),
        }
        rename(&moved, &self.open_folder(folder)?, name)
    }

    /// Changes the size of the file at `path`.
    pub fn resize(&self, path: &[u16], size: u64) -> Result<(), Refused> {
        resize(&self.file(path, false, true)?, size)
    }

    /// Changes the times of what is at `path`, each if it's given, and whether it is read-only.
    pub fn change(
        &self,
        path: &[u16],
        accessed: i64,
        written: i64,
        read_only: Option<bool>,
    ) -> Result<(), Refused> {
        let access = FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE;
        let (handle, _) = self.open(path, Way { access, options: 0, ..LOOK })?;
        let seen = look(&handle)?;
        // The attribute says something else about a folder.
        let attributes = match read_only.filter(|_| !seen.is_dir()) {
            Some(true) => seen.attributes | FILE_ATTRIBUTE_READONLY,
            Some(false) => (seen.attributes & !FILE_ATTRIBUTE_READONLY).max(FILE_ATTRIBUTE_NORMAL),
            // As it is.
            None => 0,
        };
        // Neither is one that is zero changed.
        let info = FILE_BASIC_INFORMATION {
            CreationTime: 0,
            LastAccessTime: accessed,
            LastWriteTime: written,
            ChangeTime: 0,
            FileAttributes: attributes,
        };
        set(&handle, FileBasicInformation, &info)
    }

    /// What is in the folder at `path`, with `.` and `..` first. A name that the guest couldn't use is left out.
    /// `most` is how many bytes of names there may be.
    pub fn entries(&self, path: &[u16], most: usize) -> Result<Vec<Entry>, Refused> {
        let own = self.look(path)?;
        if !own.is_dir() {
            return Err(Refused(Errno::ENOTDIR));
        }
        // What the shared folder itself is in is nothing to the guest.
        let above = if path.is_empty() { own } else { self.look(split(path).0)? };
        let dir = |name: &str, seen: &Seen| Entry { qid: seen.qid(), ty: dt::DIR, name: name.to_owned() };
        let mut entries = vec![dir(".", &own), dir("..", &above)];
        let mut bytes = 0;
        list(&self.open_folder(path)?, None, &mut |found| {
            let Some(name) = String::from_utf16(&found.name).ok().filter(|name| names::plain(name).is_ok())
            else {
                return Ok(());
            };
            bytes += size_of::<Entry>() + name.len();
            if bytes > most {
                return Err(Refused(errno::ENOMEM));
            }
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

    pub fn room(&self) -> Result<Room, Refused> {
        let mut info = FullSize::default();
        let mut status = IO_STATUS_BLOCK::default();
        let folder = self.open_folder(&[])?;
        // SAFETY: the handle is open, and the structure is the class's and of the size given.
        nt(unsafe {
            NtQueryVolumeInformationFile(
                folder.as_raw_handle(),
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
}

/// How a file is made.
#[derive(Debug, Clone, Copy)]
pub struct Make {
    pub read: bool,
    pub write: bool,
    /// It mustn't be there yet.
    pub anew: bool,
    /// Nobody may write to it any more once it's closed.
    pub read_only: bool,
}

fn rights(read: bool, write: bool) -> u32 {
    let read = if read { FILE_READ_DATA } else { 0 };
    let write = if write { FILE_WRITE_DATA | FILE_APPEND_DATA } else { 0 };
    read | write | FILE_READ_ATTRIBUTES | SYNCHRONIZE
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

/// Whether a file system refused a class of information because it doesn't know it.
fn is_unknown(status: NTSTATUS) -> bool {
    [STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER, STATUS_NOT_SUPPORTED].contains(&status)
}

fn dispose(handle: &OwnedHandle) -> Result<(), Refused> {
    let info = FILE_DISPOSITION_INFORMATION_EX { Flags: DISPOSITION_DELETE };
    match set_raw(handle, FileDispositionInformationEx, &info, size_of_val(&info)) {
        status if is_unknown(status) => {
            set(handle, FileDispositionInformation, &FILE_DISPOSITION_INFORMATION { DeleteFile: true })
        }
        status => nt(status),
    }
}

/// Gives what `moved` has open the name `name` in the open folder `folder`.
fn rename(moved: &OwnedHandle, folder: &OwnedHandle, name: &[u16]) -> Result<(), Refused> {
    let name_at = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
    let bytes = name_at + size_of_val(name);
    // Words, so that the structure's handle is aligned. It's never shorter than the structure.
    let mut buffer = vec![0u64; bytes.max(size_of::<FILE_RENAME_INFORMATION>()).div_ceil(8)];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    // SAFETY: the buffer is zeroed, aligned, and long enough for the structure and the name in it.
    unsafe {
        (*info).Anonymous.Flags = RENAME_REPLACE;
        (*info).RootDirectory = folder.as_raw_handle();
        (*info).FileNameLength = size_of_val(name) as u32;
        let place = buffer.as_mut_ptr().cast::<u8>().add(name_at).cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), place, name.len());
    }
    let length = size_of_val(&buffer[..]);
    let status = set_raw(moved, FileRenameInformationEx, buffer.as_ptr(), length);
    if !is_unknown(status) {
        return nt(status);
    }
    // SAFETY: as above. The other class has a yes or no in the same place.
    unsafe {
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        (*info).Anonymous.Flags = 0;
        (*info).Anonymous.ReplaceIfExists = true;
    }
    nt(set_raw(moved, FileRenameInformation, buffer.as_ptr(), length))
}

/// One that a listing found.
struct Found {
    name: Vec<u16>,
    seen: Seen,
}

/// Gives `each` what is in the open folder `folder`, or what of it has the name `only`, its short one included.
fn list(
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

fn set<T>(handle: &impl AsRawHandle, class: i32, info: &T) -> Result<(), Refused> {
    nt(set_raw(handle, class, info, size_of::<T>()))
}

/// `info` is of `length` bytes, and what the class wants.
fn set_raw<T>(handle: &impl AsRawHandle, class: i32, info: *const T, length: usize) -> NTSTATUS {
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open, and every caller here passes the class's structure with its length.
    unsafe { NtSetInformationFile(handle.as_raw_handle(), &mut status, info.cast(), length as u32, class) }
}
