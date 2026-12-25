//! A container's line in the access list of a file, which is what lets a container at a user's file at all.
//!
//! That one line is all that is made, changed or taken out here. The others stay as they are and where they
//! are. Windows' own calls for this work out what comes from the folder anew, which changes who may open a
//! file that was moved.

use super::{check, wide};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::slice;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_SYNCHRONOUS_IO_NONALERT, FileFsDeviceInformation, NtCreateFile,
    NtQueryVolumeInformationFile,
};
use windows_sys::Wdk::System::SystemServices::{FILE_FS_DEVICE_INFORMATION, FILE_REMOTE_DEVICE};
use windows_sys::Win32::Foundation::{
    HANDLE, LocalFree, NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError,
    STATUS_FILE_IS_A_DIRECTORY, STATUS_REPARSE_POINT_ENCOUNTERED, UNICODE_STRING, WAIT_ABANDONED,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, InitializeSecurityDescriptor, SE_DACL_AUTO_INHERIT_REQ,
    SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SetKernelObjectSecurity, SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, GetFileInformationByHandle,
    GetVolumeInformationByHandleW, READ_CONTROL, SYNCHRONIZE, WRITE_DAC,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexExW, MUTEX_MODIFY_STATE, ReleaseMutex, WaitForSingleObject,
};

/// Who changes a list waits for this first, in whichever session and as whichever user it runs. It isn't a
/// lock on the file, as a machine may read its base disk, and so could hold one there for good.
const TURN: &str = r"Global\guesthouse-access-lists";
/// Windows itself, administrators and every user who signed in may wait for it and let it go again. A program
/// in a container may not, nor one that has given up changing things.
const TURN_IS_FOR: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x100001;;;AU)S:(ML;;NWNRNX;;;ME)";
/// One change takes a few milliseconds.
const PATIENCE_MILLISECONDS: u32 = 10_000;
/// How often a list is written again when a program that doesn't wait for its turn writes it too.
const TRIES: usize = 5;

/// From Windows' SDK: the length of a list's own header, the two kinds of entry that matter here, what the
/// entry of a folder is marked with in a file, and what a volume that keeps lists says of itself.
const HEADER: usize = 8;
const ALLOWED: u8 = 0;
const DENIED: u8 = 1;
const INHERITED: u8 = 0x10;
const FILE_PERSISTENT_ACLS: u32 = 8;
/// Access in Windows' general words, which stand for others that depend on the object.
const ANY_GENERIC: u32 = 0xf000_0000;
/// What comes before the SID in both kinds of entry: a header of four bytes and the access.
const BEFORE_SID: usize = 8;
/// A list is at most 64 KiB long, and little comes before it.
const LONGEST: usize = (64 << 10) + 64;

/// What becomes of the containers' lines in a list. Each container goes by its SID.
#[derive(Debug, Clone, Copy)]
pub(super) enum Line<'a> {
    /// This one has just this access, or none, and the others stay.
    Of(&'a [u8], Option<u32>),
    /// This one has just this access, and no other container has any.
    OnlyOf(&'a [u8], u32),
    /// No container has any.
    OfNone,
    /// A group that isn't ours has at least this access, and whatever the list says of it stays.
    AlsoOf(&'a [u8], u32),
}

impl Line<'_> {
    /// The SID and the access of the line that is to be there.
    fn wanted(&self) -> Option<(&[u8], u32)> {
        match self {
            Self::Of(container, access) => Some((container, (*access)?)),
            Self::OnlyOf(container, access) | Self::AlsoOf(container, access) => Some((container, *access)),
            Self::OfNone => None,
        }
    }

    /// Whether an entry for `sid` makes way for that.
    fn replaces(&self, sid: &[u8]) -> bool {
        match self {
            Self::Of(container, _) => sid == *container,
            Self::OnlyOf(container, _) => sid == *container || is_one_container(sid),
            Self::OfNone => is_one_container(sid),
            Self::AlsoOf(..) => false,
        }
    }
}

/// Whether `sid` is a single container's, and not that of all of them: eight numbers, the first a 2, from the
/// authority 15.
fn is_one_container(sid: &[u8]) -> bool {
    sid.len() == 8 + 8 * 4 && sid.starts_with(&[1, 8, 0, 0, 0, 0, 0, 15, 2, 0, 0, 0])
}

/// Lets a container do with the file `path` what `line` says from now on. What it has open stays open.
pub(super) fn set(path: &Path, line: Line) -> io::Result<()> {
    let file = open(path)?;
    let access = line.wanted();
    if access.is_some() && names(&file)? > 1 {
        return Err(io::Error::other("it is another file too, by a hard link, and so isn't shared"));
    }
    if is_remote(&file)? {
        // So there is nothing to take away there either.
        let why = "it is on a network share, where Windows lets no container without a network";
        return access.map_or(Ok(()), |_| Err(io::Error::new(ErrorKind::Unsupported, why)));
    }
    set_line(&file, line, keeps_lists(&file)?)
}

/// The same for a program of ours, wherever the links on the way to it lead. Windows starts it by them too,
/// and a program just built has a second name.
pub(super) fn set_for_program(path: &Path, line: Line) -> io::Result<()> {
    let file = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC).open(path)?;
    set_line(&file, line, keeps_lists(&file)?)
}

/// Opens the file `path` to change its list, by the thread's own rights and in one go. It is refused if any
/// part of the way there is a link, as whoever may change a folder on it could lead this to any file.
fn open(path: &Path) -> io::Result<File> {
    let path = std::path::absolute(path)?;
    let mut parts = path.components();
    let mut root = match parts.next() {
        Some(Component::Prefix(prefix))
            if matches!(
                prefix.kind(),
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(..) | Prefix::VerbatimUNC(..)
            ) =>
        {
            prefix.as_os_str().to_owned()
        }
        _ => return Err(io::Error::new(ErrorKind::InvalidInput, "it isn't on a disk")),
    };
    root.push(r"\");
    let rest: PathBuf = parts.filter(|part| *part != Component::RootDir).collect();
    // Windows follows the drive's letter, which is a link of its own, and nothing after this.
    let root =
        OpenOptions::new().access_mode(FILE_TRAVERSE).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(root)?;

    let mut rest: Vec<u16> = rest.as_os_str().encode_wide().collect();
    let length = u16::try_from(size_of::<u16>() * rest.len())
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "its path is too long"))?;
    let name = UNICODE_STRING { Length: length, MaximumLength: length, Buffer: rest.as_mut_ptr() };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        ..OBJECT_ATTRIBUTES::default()
    };
    let mut handle: HANDLE = null_mut();
    // SAFETY: the name and the folder outlive the call, and the first and fourth are places for its answers.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attributes,
            &mut zeroed(),
            null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    match status {
        // SAFETY: NtCreateFile gave the handle to this process, to own.
        0.. => Ok(unsafe { File::from_raw_handle(handle) }),
        STATUS_REPARSE_POINT_ENCOUNTERED => {
            Err(io::Error::other("there is a link on the way to it, which isn't followed"))
        }
        STATUS_FILE_IS_A_DIRECTORY => Err(ErrorKind::IsADirectory.into()),
        _ => Err(refused(status)),
    }
}

/// How many names the file has.
fn names(file: &File) -> io::Result<u32> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file is open, and `information` is a place for the answer.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) })?;
    Ok(information.nNumberOfLinks)
}

/// Whether Windows gets at the file over its network, be it from this PC. The file's list may let a container
/// in there, and Windows still doesn't.
fn is_remote(file: &File) -> io::Result<bool> {
    let mut device = FILE_FS_DEVICE_INFORMATION::default();
    // SAFETY: the file is open, the rest are places for the answers, and the class goes with the structure.
    let status = unsafe {
        NtQueryVolumeInformationFile(
            file.as_raw_handle(),
            &mut zeroed(),
            (&raw mut device).cast(),
            size_of::<FILE_FS_DEVICE_INFORMATION>() as u32,
            FileFsDeviceInformation,
        )
    };
    if status < 0 { Err(refused(status)) } else { Ok(device.Characteristics & FILE_REMOTE_DEVICE != 0) }
}

/// What Windows' kernel said no with, as the rest of Windows says it.
fn refused(status: NTSTATUS) -> io::Error {
    // SAFETY: the call takes a number and gives one.
    io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32)
}

/// Whether the file's volume keeps access lists. FAT and exFAT don't. Windows says there that a file has
/// none, and that it has set one when it hasn't.
fn keeps_lists(file: &File) -> io::Result<bool> {
    let mut flags = 0;
    // SAFETY: the file is open, `flags` is a place for the answer, and nothing else is asked for.
    check(unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    })?;
    Ok(flags & FILE_PERSISTENT_ACLS != 0)
}

/// Where the volume keeps no lists, there is nothing to set, and nobody is kept out either.
fn set_line(file: &File, line: Line, keeps_lists: bool) -> io::Result<()> {
    if !keeps_lists {
        return Ok(());
    }
    // All that a machine's second start does, so that it waits for nobody and needs no turn.
    if change(file, line)?.is_none() {
        return Ok(());
    }
    let _turn = Turn::wait()?;
    for _ in 0..TRIES {
        // Nothing to change is what Windows says of a list that was written, too.
        let Some((wanted, control)) = change(file, line)? else { return Ok(()) };
        write(file, &wanted, control)?;
    }
    Err(io::Error::other("its access list isn't what was written to it"))
}

/// The list that is to be written, with how it goes with its folder's, unless the file has it already.
fn change(file: &File, line: Line) -> io::Result<Option<(Vec<u8>, u16)>> {
    let Some((list, control)) = read(file)? else {
        // Everybody may open it, but for programs in a container. A list with only that in it would keep out
        // everybody else.
        return match line.wanted() {
            None => Ok(None),
            Some(_) => Err(io::Error::other("it has no access list to let a container in by")),
        };
    };
    let wanted = with_line(&list, line)?;
    Ok((wanted != list).then_some((wanted, control)))
}

/// `list` with the one entry that `line` wants, if any, and without those that it replaces.
fn with_line(list: &[u8], line: Line) -> io::Result<Vec<u8>> {
    let mut entries =
        entries(list).ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "its access list is broken"))?;
    let inherited = |entry: &[u8]| entry[1] & INHERITED != 0;
    if let Line::AlsoOf(group, access) = line {
        // What this kind of entry says of the group, as far as it matters here.
        let has = |entry: &&[u8], kind| {
            let sid = entry.get(BEFORE_SID..).is_some_and(|sid| sid.starts_with(group));
            let mask = entry.get(4..8).map_or(0, |mask| u32::from_le_bytes(mask.try_into().unwrap()));
            if entry[0] == kind && sid { mask } else { 0 }
        };
        // Ours would come before what the folder denies, and so undo that too.
        if entries.iter().any(|entry| has(entry, DENIED) & (access | ANY_GENERIC) != 0) {
            return Err(io::Error::other("its access list denies it to programs in a container"));
        }
        if entries.iter().any(|entry| has(entry, ALLOWED) & access == access) {
            return Ok(list.to_vec());
        }
    }
    entries.retain(|entry| {
        inherited(entry)
            || !matches!(entry[0], ALLOWED | DENIED)
            || !entry.get(BEFORE_SID..).is_some_and(|sid| line.replaces(sid))
    });
    let line = line.wanted().map(|(sid, access)| {
        let size = (BEFORE_SID + sid.len()) as u16;
        [&[ALLOWED, 0], &size.to_le_bytes()[..], &access.to_le_bytes(), sid].concat()
    });
    if let Some(line) = &line {
        // Windows wants what is denied first, and what comes from the folder last.
        let place = entries.iter().position(|entry| inherited(entry) || entry[0] == ALLOWED);
        entries.insert(place.unwrap_or(entries.len()), line);
    }
    let mut new = [&list[..HEADER], &entries.concat()].concat();
    let length = u16::try_from(new.len()).map_err(|_| io::Error::other("its access list is full"))?;
    new[2..4].copy_from_slice(&length.to_le_bytes());
    new[4..6].copy_from_slice(&(entries.len() as u16).to_le_bytes());
    Ok(new)
}

/// The entries of `list`, as Windows keeps them: a kind, flags, a length in two bytes, and the rest.
fn entries(list: &[u8]) -> Option<Vec<&[u8]>> {
    let count = u16::from_le_bytes([*list.get(4)?, *list.get(5)?]);
    let mut rest = list.get(HEADER..)?;
    (0..count)
        .map(|_| {
            let size = u16::from_le_bytes([*rest.get(2)?, *rest.get(3)?]);
            let (entry, others) = rest.split_at_checked(size.into())?;
            rest = others;
            (entry.len() >= 4).then_some(entry)
        })
        .collect()
}

/// The file's access list, and how it goes with its folder's. Nothing for a file that has none.
fn read(file: &File) -> io::Result<Option<(Vec<u8>, u16)>> {
    let mut descriptor = vec![0u64; LONGEST / size_of::<u64>()];
    let descriptor = descriptor.as_mut_ptr().cast();
    let (mut present, mut list, mut other) = (0, null_mut(), 0);
    let (mut control, mut revision, mut size) = (0, 0, 0);
    // SAFETY: the file is open, the buffer is as long as said, and the rest are places for the answers.
    unsafe {
        let (raw, length) = (file.as_raw_handle(), LONGEST as u32);
        check(GetKernelObjectSecurity(raw, DACL_SECURITY_INFORMATION, descriptor, length, &mut size))?;
        check(GetSecurityDescriptorDacl(descriptor, &mut present, &mut list, &mut other))?;
        check(GetSecurityDescriptorControl(descriptor, &mut control, &mut revision))?;
    }
    if present == 0 || list.is_null() {
        return Ok(None);
    }
    // SAFETY: the list lies in the buffer, which is still there, and says itself how long it is.
    let bytes = unsafe { slice::from_raw_parts(list.cast::<u8>(), (*list).AclSize.into()) };
    Ok(Some((bytes.to_vec(), control)))
}

fn write(file: &File, list: &[u8], control: u16) -> io::Result<()> {
    // In words, as Windows wants a list aligned.
    let words: Vec<u32> = list.as_chunks().0.iter().map(|word| u32::from_le_bytes(*word)).collect();
    // Windows drops the mark that some of it came from the folder unless it is asked for.
    let asked = if control & SE_DACL_AUTO_INHERITED != 0 { SE_DACL_AUTO_INHERIT_REQ } else { 0 };
    let kept = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED;
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let descriptor = (&raw mut descriptor).cast();
    // SAFETY: the descriptor is a place for one, and names a list that outlives the last call.
    unsafe {
        check(InitializeSecurityDescriptor(descriptor, 1))?;
        check(SetSecurityDescriptorDacl(descriptor, 1, words.as_ptr().cast(), 0))?;
        let (which, bits) = (kept | SE_DACL_AUTO_INHERIT_REQ, control & kept | asked);
        check(SetSecurityDescriptorControl(descriptor, which, bits))?;
        check(SetKernelObjectSecurity(file.as_raw_handle(), DACL_SECURITY_INFORMATION, descriptor))
    }
}

/// This thread's turn to change a list, until it is dropped.
struct Turn(OwnedHandle);

impl Turn {
    fn wait() -> io::Result<Self> {
        let failed =
            |error: io::Error| io::Error::new(error.kind(), format!("its access list is locked: {error}"));
        let mut descriptor = null_mut();
        let (name, for_whom) = (wide(OsStr::new(TURN))?, wide(OsStr::new(TURN_IS_FOR))?);
        // SAFETY: the text ends in a zero, and `descriptor` is a place for what Windows makes of it.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                for_whom.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let access = MUTEX_MODIFY_STATE | SYNCHRONIZE;
        // SAFETY: the name ends in a zero, and the descriptor is the one that was just made.
        let mutex = unsafe { CreateMutexExW(&attributes, name.as_ptr(), 0, access) };
        let error = io::Error::last_os_error();
        // SAFETY: Windows made the descriptor with LocalAlloc for the caller to free, and nobody uses it now.
        unsafe { LocalFree(descriptor) };
        if mutex.is_null() {
            return Err(failed(error));
        }
        // SAFETY: CreateMutexExW gave the handle to this process, to own.
        let mutex = unsafe { OwnedHandle::from_raw_handle(mutex) };
        // SAFETY: the mutex is open.
        match unsafe { WaitForSingleObject(mutex.as_raw_handle(), PATIENCE_MILLISECONDS) } {
            // Whoever had it ended without letting it go. A list is written in one go, so it is whole.
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Turn(mutex)),
            WAIT_TIMEOUT => Err(failed(ErrorKind::TimedOut.into())),
            _ => Err(failed(io::Error::last_os_error())),
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // SAFETY: the mutex is open, and this thread has it.
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}

#[cfg(test)]
mod tests;
