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
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use guesthouse_p9::Errno;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_BASIC_INFORMATION, FILE_CREATE, FILE_DIRECTORY_FILE, FILE_DISPOSITION_INFORMATION,
    FILE_DISPOSITION_INFORMATION_EX, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
    FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT, FileBasicInformation,
    FileDispositionInformation, FileDispositionInformationEx, FileRenameInformation, FileRenameInformationEx,
    NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, STATUS_INVALID_INFO_CLASS,
    STATUS_INVALID_PARAMETER, STATUS_NOT_SUPPORTED, UNICODE_STRING,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TRAVERSE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::errno::{self, Refused, nt};
use super::held::{Seen, has_room, list, look, set, set_raw};

/// Of the two `...InformationEx` classes, as in Windows' SDK: put away at once even while somebody has it open, and
/// whatever its read-only attribute says.
const DISPOSITION_DELETE: u32 = 0x1 | 0x2 | 0x10;
const RENAME_REPLACE: u32 = 0x1 | 0x2 | 0x40;

/// A folder that is shared, by its open handle.
pub struct Folder {
    pub name: String,
    pub read_only: bool,
    pub root: OwnedHandle,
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
pub fn split(path: &[u16]) -> (&[u16], &[u16]) {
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

    /// Opens the folder at `path`, to find what is in it.
    pub fn open_folder(&self, path: &[u16]) -> Result<OwnedHandle, Refused> {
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
        self.make_file_with(has_room(&self.root, 0), path, how)
    }

    /// The same with what `has_room` says of the volume. Without room, what is there can still be opened.
    pub fn make_file_with(
        &self,
        room: Result<(), Refused>,
        path: &[u16],
        how: Make,
    ) -> Result<File, Refused> {
        let disposition = match room {
            Err(refused) if how.anew => return Err(refused),
            Err(_) => FILE_OPEN,
            Ok(()) if how.anew => FILE_CREATE,
            Ok(()) => FILE_OPEN_IF,
        };
        let way = Way {
            access: rights(how.read, how.write),
            disposition,
            options: FILE_NON_DIRECTORY_FILE,
            attributes: if how.read_only { FILE_ATTRIBUTE_READONLY } else { FILE_ATTRIBUTE_NORMAL },
        };
        match (self.open(path, way), room) {
            // It would have been made.
            (Err(Refused(Errno::ENOENT)), Err(refused)) => Err(refused),
            (opened, _) => opened.map(|(handle, _)| handle.into()),
        }
    }

    pub fn make_folder(&self, path: &[u16]) -> Result<Seen, Refused> {
        self.make_folder_with(has_room(&self.root, 0), path)
    }

    /// The same with what `has_room` says of the volume.
    pub fn make_folder_with(&self, room: Result<(), Refused>, path: &[u16]) -> Result<Seen, Refused> {
        room?;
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
                (true, true) => return self.rename_over_empty(&moved, to),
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

    /// Gives the open folder `moved` the path of the empty one at `to`, which is there again if that fails.
    fn rename_over_empty(&self, moved: &OwnedHandle, to: &[u16]) -> Result<(), Refused> {
        let (folder, name) = split(to);
        let folder = self.open_folder(folder)?;
        self.remove(to, true)?;
        rename(moved, &folder, name).inspect_err(|_| {
            // Why it wasn't renamed is what the guest has to know. It was there before, so it needs no room.
            let _ = self.make_folder_with(Ok(()), to);
        })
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
            Some(false) => match seen.attributes & !FILE_ATTRIBUTE_READONLY {
                // None at all would mean that they stay as they are.
                0 => FILE_ATTRIBUTE_NORMAL,
                others => others,
            },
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

/// What a file is opened for.
pub fn rights(read: bool, write: bool) -> u32 {
    let read = if read { FILE_READ_DATA } else { 0 };
    let write = if write { FILE_WRITE_DATA | FILE_APPEND_DATA } else { 0 };
    read | write | FILE_READ_ATTRIBUTES | SYNCHRONIZE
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
