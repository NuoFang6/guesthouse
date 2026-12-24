// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Starts a machine's TPM in a process of its own (`windows/tpm`).
//!
//! A VMM that is in no container does it itself. One that is in one can start nothing, so whoever starts it does
//! this before, and hands it what it needs of [`Started`], see [`Started::for_vmm`].

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, PipeReader, PipeWriter};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;

use guesthouse_jail::windows::{Handles, Jail, Jailed};
use windows_sys::Win32::Foundation::DuplicateHandle;
use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_DATA, SYNCHRONIZE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::state::{self, Kind};

/// A TPM's process and the other ends of its pipes. It ends when `requests` is closed, and at once when `process`
/// is dropped.
#[derive(Debug)]
pub struct Started {
    pub process: Jailed,
    pub requests: PipeWriter,
    pub replies: PipeReader,
    /// For [`crate::log::pass_on`].
    pub log: PipeReader,
}

/// Starts `program` with the state in `file`, which has to be open for this process alone, see
/// [`super::keep_for_us`]. From here on the TPM's process is the only one that has it, and it can't open it, or any
/// other file, again.
///
/// An error of the kind [`io::ErrorKind::Other`] is about the program and names it, any other is about the state.
pub fn start(program: &Path, file: File) -> io::Result<Started> {
    // Nothing starts with a file that is something else.
    state::id(&file, Kind::Full)?;
    start_with(program, file).map_err(|error| io::Error::other(format!("{}: {error}", program.display())))
}

fn start_with(program: &Path, file: File) -> io::Result<Started> {
    let file = only_its_bytes(file)?;
    let (stdin, requests) = io::pipe()?;
    let (replies, stdout) = io::pipe()?;
    let (log, stderr) = io::pipe()?;
    let handles =
        Handles { stdin: Some(stdin.into()), stdout: Some(stdout.into()), stderr: Some(stderr.into()) };
    let number = (file.as_raw_handle() as usize).to_string();
    let process = Jail::for_helper("tpm", new_id()?).spawn_with(
        program,
        &[OsStr::new(&number)],
        handles,
        vec![file],
    )?;
    Ok(Started { process, requests, replies, log })
}

/// An id for the container of one start, so that no two TPMs share one. The jail keeps the processes in one container
/// from opening each other, but what is opened to a container is open to all in it. The state's own id won't do, as a
/// copied machine's state has the same.
fn new_id() -> io::Result<u128> {
    let mut id = [0; 16];
    // SAFETY: `id` can be written for the length given.
    let status = unsafe {
        BCryptGenRandom(null_mut(), id.as_mut_ptr(), id.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
    };
    if status != 0 {
        return Err(io::Error::other(format!("BCryptGenRandom failed: 0x{status:08x}")));
    }
    Ok(u128::from_le_bytes(id))
}

/// The same open file, to read and to write and for nothing else: not to delete, not to rename, and not to say who
/// else may open it.
fn only_its_bytes(file: File) -> io::Result<OwnedHandle> {
    with_rights(file.as_handle(), FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
}

/// Another handle of this process for the same thing, with only the rights given.
pub(super) fn with_rights(handle: BorrowedHandle<'_>, rights: u32) -> io::Result<OwnedHandle> {
    let mut less = null_mut();
    // SAFETY: the pseudo-handle for this process needs no closing, the handle is open, and `less` is a place for
    // another.
    let made = unsafe {
        let us = GetCurrentProcess();
        DuplicateHandle(us, handle.as_raw_handle(), us, &raw mut less, rights, 0, 0)
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: DuplicateHandle gave it to this process, to own.
    Ok(unsafe { OwnedHandle::from_raw_handle(less) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

    #[test]
    fn what_the_tpm_gets_can_read_and_write_and_no_more() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("state");
        let all = super::super::create_secret(&path).unwrap();
        let mut less = File::from(only_its_bytes(all).unwrap());
        less.write_all(b"state").unwrap();
        less.sync_all().unwrap();
        less.rewind().unwrap();
        let mut read = String::new();
        less.read_to_string(&mut read).unwrap();
        assert_eq!((read.as_str(), less.metadata().unwrap().len()), ("state", 5));

        let refused = |result: io::Result<()>| result.unwrap_err().kind() == io::ErrorKind::PermissionDenied;
        assert!(refused(super::super::keep_for_us(&less, &path)), "not even who may open it");
        let mut read_only = less.metadata().unwrap().permissions();
        read_only.set_readonly(true);
        assert!(refused(less.set_permissions(read_only)));
        // It still is the one that nobody else can open.
        let again = File::options().read(true).share_mode(7).open(&path);
        assert_eq!(again.unwrap_err().raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        drop(less);
        File::open(&path).unwrap();
    }
}
