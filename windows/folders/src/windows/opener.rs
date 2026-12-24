// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The two sides between the server, which the guest talks to, and the opener, which has the rights of the user who
//! shares the folders.
//!
//! The opener looks at each path itself, and keeps a folder read-only that is shared so, whatever the server thinks
//! of either. The server gets files and folders open, each only for what it asked for. It can't take the handles by
//! itself: the opener puts them into it.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::null_mut;
use std::sync::Arc;
use std::thread;

use guesthouse_p9::Errno;
use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, SYNCHRONIZE};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::ends::{Ends, pair};
use super::errno::Refused;
use super::held::{self, Entry, Room, Seen};
use super::tree::{Folder, Make, rights, split};
use crate::asks::{Answer, Ask, What, flag};

/// What the server may do with a folder that it has open. It can open nothing below it, as that is asked anew.
const TO_LIST: u32 = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

/// What the server knows of a shared folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    pub name: String,
    pub read_only: bool,
}

/// The server's side.
#[derive(Debug)]
pub struct Opener {
    ends: Ends,
    pub shares: Arc<[Share]>,
}

/// One of the shared folders, as the server has it.
#[derive(Clone, Copy)]
pub struct Shared<'a> {
    opener: &'a Opener,
    share: u16,
}

impl Opener {
    pub fn new(ends: Ends, shares: Arc<[Share]>) -> Self {
        Opener { ends, shares }
    }

    /// One in this process, with a thread of its own, for a server that is no program by itself.
    pub fn in_this_process(folders: Arc<[Folder]>) -> io::Result<Self> {
        let shares =
            folders.iter().map(|folder| Share { name: folder.name.clone(), read_only: folder.read_only });
        let shares = shares.collect();
        let (ends, theirs) = pair()?;
        thread::spawn(move || {
            // SAFETY: it's this process's own, which needs no closing.
            let this = unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) };
            answer(&theirs, &folders, this)
        });
        Ok(Self::new(ends, shares))
    }

    /// The folder at that place among the shared ones.
    pub fn shared(&self, share: usize) -> Shared<'_> {
        Shared { opener: self, share: share as u16 }
    }

    fn ask(&self, ask: &Ask) -> Result<Answer, Refused> {
        let gone = |_| Refused(Errno::EIO);
        ask.write(&self.ends.to).map_err(gone)?;
        let answer = Answer::read(&self.ends.from).map_err(gone)?;
        if answer.0[0] == 0 { Ok(answer) } else { Err(Refused(answer.0[0] as u32)) }
    }

    /// The same for what is open then.
    fn ask_open(&self, ask: &Ask) -> Result<OwnedHandle, Refused> {
        let handle = self.ask(ask)?.0[1] as usize as RawHandle;
        // SAFETY: the opener has put it into this process for this answer, and nothing else knows of it.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

impl Shared<'_> {
    pub fn read_only(&self) -> bool {
        self.opener.shares[usize::from(self.share)].read_only
    }

    /// What is at `path`. A link is one, whatever is behind it.
    pub fn look(&self, path: &[u16]) -> Result<Seen, Refused> {
        self.opener.ask(&Ask::new(What::Look, self.share, path)).map(|answer| seen_in(&answer))
    }

    pub fn file(&self, path: &[u16], read: bool, write: bool) -> Result<File, Refused> {
        let flags = when(read, flag::READ) | when(write, flag::WRITE);
        let ask = Ask { flags, ..Ask::new(What::File, self.share, path) };
        self.opener.ask_open(&ask).map(File::from)
    }

    pub fn make_file(&self, path: &[u16], how: Make) -> Result<File, Refused> {
        let flags = when(how.read, flag::READ)
            | when(how.write, flag::WRITE)
            | when(how.anew, flag::ANEW)
            | when(how.read_only, flag::READ_ONLY);
        let ask = Ask { flags, ..Ask::new(What::MakeFile, self.share, path) };
        self.opener.ask_open(&ask).map(File::from)
    }

    pub fn make_folder(&self, path: &[u16]) -> Result<Seen, Refused> {
        self.opener.ask(&Ask::new(What::MakeFolder, self.share, path)).map(|answer| seen_in(&answer))
    }

    pub fn remove(&self, path: &[u16], folder: bool) -> Result<(), Refused> {
        let flags = when(folder, flag::FOLDER);
        self.opener.ask(&Ask { flags, ..Ask::new(What::Remove, self.share, path) }).map(|_| ())
    }

    pub fn rename(&self, from: &[u16], to: &[u16]) -> Result<(), Refused> {
        self.opener.ask(&Ask { to: to.to_vec(), ..Ask::new(What::Rename, self.share, from) }).map(|_| ())
    }

    pub fn change(
        &self,
        path: &[u16],
        accessed: i64,
        written: i64,
        read_only: Option<bool>,
    ) -> Result<(), Refused> {
        let flags = when(read_only.is_some(), flag::CHANGES_READ_ONLY)
            | when(read_only == Some(true), flag::READ_ONLY);
        let ask = Ask { flags, accessed, written, ..Ask::new(What::Change, self.share, path) };
        self.opener.ask(&ask).map(|_| ())
    }

    pub fn let_have_holes(&self, path: &[u16]) -> Result<(), Refused> {
        self.opener.ask(&Ask::new(What::Holes, self.share, path)).map(|_| ())
    }

    /// What is in the folder at `path`, see [`held::entries`].
    pub fn entries(
        &self,
        path: &[u16],
        room: &mut dyn FnMut(usize) -> Result<(), Refused>,
    ) -> Result<Vec<Entry>, Refused> {
        let own = self.look(path)?;
        if !own.is_dir() {
            return Err(Refused(Errno::ENOTDIR));
        }
        // What the shared folder itself is in is nothing to the guest.
        let above = if path.is_empty() { own } else { self.look(split(path).0)? };
        held::entries(&self.folder(path)?, &own, &above, room)
    }

    pub fn room(&self) -> Result<Room, Refused> {
        held::room(&self.folder(&[])?)
    }

    fn folder(&self, path: &[u16]) -> Result<OwnedHandle, Refused> {
        self.opener.ask_open(&Ask::new(What::Folder, self.share, path))
    }
}

fn when(yes: bool, flag: u8) -> u8 {
    if yes { flag } else { 0 }
}

fn seen_in(answer: &Answer) -> Seen {
    let [_, kind, id, size, allocated, links, accessed, written, changed, created] = answer.0;
    Seen {
        attributes: kind as u32,
        link: kind >> 32 != 0,
        id,
        size,
        allocated,
        links: links as u32,
        accessed: accessed as i64,
        written: written as i64,
        changed: changed as i64,
        created: created as i64,
    }
}

fn as_answer(seen: &Seen) -> Answer {
    Answer([
        0,
        u64::from(seen.attributes) | u64::from(seen.link) << 32,
        seen.id,
        seen.size,
        seen.allocated,
        u64::from(seen.links),
        seen.accessed as u64,
        seen.written as u64,
        seen.changed as u64,
        seen.created as u64,
    ])
}

/// The opener's side: answers what comes through one pair of pipes until the server closes it, or asks for what is
/// no ask. `server` is the process that gets what is opened.
pub fn answer(ends: &Ends, folders: &[Folder], server: BorrowedHandle<'_>) -> io::Result<()> {
    while let Some(ask) = Ask::read(&ends.from)? {
        let answer = done(&ask, folders, server).unwrap_or_else(|Refused(error)| {
            let mut answer = Answer::default();
            answer.0[0] = u64::from(error);
            answer
        });
        answer.write(&ends.to)?;
    }
    Ok(())
}

fn done(ask: &Ask, folders: &[Folder], server: BorrowedHandle<'_>) -> Result<Answer, Refused> {
    let folder = folders.get(usize::from(ask.share)).ok_or(Refused(Errno::ENOENT))?;
    let changes = match ask.what {
        What::Look | What::Folder => false,
        What::File => ask.has(flag::WRITE),
        What::MakeFile | What::MakeFolder | What::Remove | What::Rename | What::Change | What::Holes => true,
    };
    if changes && folder.read_only {
        return Err(Refused(Errno::EROFS));
    }
    let (read, write) = (ask.has(flag::READ), ask.has(flag::WRITE));
    let given = |handle: &OwnedHandle, rights: u32| -> Result<Answer, Refused> {
        let mut answer = Answer::default();
        answer.0[1] = give(handle, rights, server)? as usize as u64;
        Ok(answer)
    };
    match ask.what {
        What::Look => folder.look(&ask.path).map(|seen| as_answer(&seen)),
        What::MakeFolder => folder.make_folder(&ask.path).map(|seen| as_answer(&seen)),
        What::Folder => given(&folder.open_folder(&ask.path)?, TO_LIST),
        What::File => given(&folder.file(&ask.path, read, write)?.into(), rights(read, write)),
        What::MakeFile => {
            let (anew, read_only) = (ask.has(flag::ANEW), ask.has(flag::READ_ONLY));
            let file = folder.make_file(&ask.path, Make { read, write, anew, read_only })?;
            given(&file.into(), rights(read, write))
        }
        What::Remove => folder.remove(&ask.path, ask.has(flag::FOLDER)).map(|()| Answer::default()),
        What::Rename => folder.rename(&ask.path, &ask.to).map(|()| Answer::default()),
        What::Change => {
            let read_only = ask.has(flag::CHANGES_READ_ONLY).then(|| ask.has(flag::READ_ONLY));
            folder.change(&ask.path, ask.accessed, ask.written, read_only).map(|()| Answer::default())
        }
        What::Holes => folder.let_have_holes(&ask.path).map(|()| Answer::default()),
    }
}

/// Puts what `handle` has open into the server, for `rights` and no more, and gives its number there.
fn give(handle: &OwnedHandle, rights: u32, server: BorrowedHandle<'_>) -> io::Result<RawHandle> {
    let mut there: HANDLE = null_mut();
    // SAFETY: the handle is open, both processes are, and `there` is a place for a number.
    let copied = unsafe {
        let (this, server) = (GetCurrentProcess(), server.as_raw_handle());
        DuplicateHandle(this, handle.as_raw_handle(), server, &mut there, rights, 0, 0)
    };
    if copied == 0 { Err(io::Error::last_os_error()) } else { Ok(there) }
}

/// A copy of `handle` in this process that is good for `rights` and no more.
pub fn with_only(handle: &impl AsHandle, rights: u32) -> io::Result<OwnedHandle> {
    let mut less: HANDLE = null_mut();
    // SAFETY: both processes are this one, the handle is open, and `less` is a place for one.
    let copied = unsafe {
        let this = GetCurrentProcess();
        DuplicateHandle(this, handle.as_handle().as_raw_handle(), this, &mut less, rights, 0, 0)
    };
    if copied == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(less) })
}

#[cfg(test)]
mod tests;
