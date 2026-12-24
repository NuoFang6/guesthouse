// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Starts the program for a machine, with the folders open and its ends of the pipes.

use std::ffi::OsStr;
use std::io::{self, PipeReader};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use std::sync::Arc;
use std::thread;

use guesthouse_jail::windows::{Handles, Jail, Jailed, User, take_named};
use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_TRAVERSE, SYNCHRONIZE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::ends::{Ends, MOST_ENDS, name_ends, pair, take_ends};
use super::serve;
use super::tree::Folder;

/// For all of a machine's connections together. What is kept for one is bounded, see [`serve`].
const MEMORY: usize = 1 << 30;
/// More connections than the machine shares folders, as one that has ended takes a moment to be given back.
const SPARE: usize = 2;
const FOLDER_RIGHTS: u32 = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const PIPES: &str = "--pipes";
const FOLDER: &str = "--folder";

/// The program, and the VMM's ends of its pipes. It ends when those are closed, and at once when `process` is
/// dropped.
#[derive(Debug)]
pub struct Started {
    pub process: Jailed,
    pub ends: Vec<Ends>,
    /// What it says to its user. A guest may have taken it over, and then these are the guest's words.
    pub log: PipeReader,
}

/// Starts `program` as `user`, to serve `folders`. Each has to be opened as that user, and so that nobody moves it
/// while it's open.
pub fn start(program: &Path, user: User<'_>, folders: Vec<Folder>) -> io::Result<Started> {
    let count = (folders.len() + SPARE).min(MOST_ENDS);
    let pairs = (0..count).map(|_| pair()).collect::<io::Result<Vec<_>>>()?;
    let (ends, theirs) = pairs.into_iter().unzip();
    let (pipes, mut more) = name_ends(theirs);
    let mut arguments = vec![PIPES.to_owned(), pipes];
    for mut folder in folders {
        folder.root = with_few_rights(&folder.root)?;
        let may = if folder.read_only { "ro" } else { "rw" };
        let handle = folder.root.as_raw_handle() as usize;
        arguments.extend([FOLDER.to_owned(), format!("{}:{may}:handle={handle}", folder.name)]);
        more.push(folder.root);
    }
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    let (log, stderr) = io::pipe()?;
    let handles = Handles { stderr: Some(stderr.into()), ..Handles::default() };
    let process = Jail::for_users_files(MEMORY)
        .spawn_as(user, program, &arguments, handles, more)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", program.display())))?;
    Ok(Started { process, ends, log })
}

/// The folder as the program has it: to find what is in it, whose own access lists say the rest. Whoever opened it
/// may have asked for more, such as to change who else may open it.
fn with_few_rights(folder: &OwnedHandle) -> io::Result<OwnedHandle> {
    let mut less: HANDLE = null_mut();
    // SAFETY: both processes are this one, the folder is open, and `less` is a place for a handle.
    let copied = unsafe {
        let this = GetCurrentProcess();
        DuplicateHandle(this, folder.as_raw_handle(), this, &mut less, FOLDER_RIGHTS, 0, 0)
    };
    if copied == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(less) })
}

/// The program itself, with its arguments. It ends when the VMM has closed all of the pipes.
///
/// # Safety
/// They have to be what [`start`] gave this process, and this may be done only once.
pub unsafe fn run(arguments: &[String]) -> io::Result<()> {
    let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidInput, why);
    let (mut ends, mut folders) = (Vec::new(), Vec::new());
    for option in arguments.chunks(2) {
        match option {
            [name, pipes] if name == PIPES && ends.is_empty() => {
                // SAFETY: the caller says so.
                ends = unsafe { take_ends(pipes) }?;
            }
            [name, folder] if name == FOLDER => {
                let mut parts = folder.splitn(3, ':');
                let (Some(name), Some(may @ ("ro" | "rw")), Some(handle)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    return Err(invalid(format!("{folder:?} is no folder")));
                };
                // SAFETY: the caller says so.
                let [root] = unsafe { take_named("shared folder", ["handle"], handle) }?;
                folders.push(Folder { name: name.to_owned(), read_only: may == "ro", root });
            }
            _ => return Err(invalid(format!("{option:?} is no option"))),
        }
    }
    if ends.is_empty() || folders.is_empty() {
        return Err(invalid("there is nothing to serve".to_owned()));
    }
    let folders: Arc<[Folder]> = folders.into();
    let serving: Vec<_> = ends
        .into_iter()
        .map(|ends| {
            let folders = Arc::clone(&folders);
            thread::spawn(move || serve::serve(ends, &folders))
        })
        .collect();
    let mut result = Ok(());
    for thread in serving {
        // One that has panicked has said so, and its pipes are closed. The others go on.
        if let Ok(Err(error)) = thread.join()
            && error.kind() != io::ErrorKind::BrokenPipe
        {
            result = Err(error);
        }
    }
    result
}

/// A folder of this process's own user, for one that shares it by itself. It stays where it is for as long as it's
/// open, and so do the folders that it is in.
pub fn open_folder(path: &Path) -> io::Result<OwnedHandle> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let folder = std::fs::OpenOptions::new()
        .access_mode(FOLDER_RIGHTS)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let seen = super::tree::look(&folder).map_err(|_| io::Error::other("it can't be looked at"))?;
    if !seen.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotADirectory, format!("{} is no folder", path.display())));
    }
    Ok(folder.into())
}
