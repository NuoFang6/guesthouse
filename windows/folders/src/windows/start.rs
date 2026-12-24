// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Starts the two programs for a machine, with the folders open and all of the pipes. They're one file, which is
//! told by its command line which of the two it is.
//!
//! The server is what the guest talks to. It's in a container of the machine's, without a network, any file, or
//! anything of the user's. The opener has the user's rights and the folders, and hears nothing but what the server
//! asks it ([`crate::asks`]).

use std::ffi::OsStr;
use std::io::{self, PipeReader};
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Arc;
use std::thread;

use guesthouse_jail::windows::{Handles, Jail, Jailed, User, make_files_with, take_named, token_for_files};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_TRAVERSE, SYNCHRONIZE,
};
use windows_sys::Win32::System::Threading::PROCESS_DUP_HANDLE;

use super::ends::{Ends, MOST_ENDS, name_ends, pair, take_ends};
use super::opener::{self, Opener, Share, with_only};
use super::serve::{self, Memory};
use super::tree::Folder;

/// For all of a machine's connections together. What is kept for them is bounded, see [`serve`].
const SERVER_MEMORY: usize = 512 << 20;
/// It keeps nothing from one ask to the next.
const OPENER_MEMORY: usize = 128 << 20;
/// More connections than the machine shares folders, as one that has ended takes a moment to be given back.
const SPARE: usize = 2;
const FOLDER_RIGHTS: u32 = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
/// The server's: its pipes to the VMM, those to the opener, and the name of each folder.
const PIPES: &str = "--pipes";
const OPENER: &str = "--opener";
const SHARE: &str = "--share";
/// The opener's: its pipes to the server, the server's process, the token that it opens and makes files with, and
/// each folder.
const ASKS: &str = "--asks";
const SERVER: &str = "--server";
const TOKEN: &str = "--token";
const FOLDER: &str = "--folder";

/// The programs, and the VMM's ends of the server's pipes. They end when those are closed.
#[derive(Debug)]
pub struct Started {
    pub programs: Programs,
    pub ends: Vec<Ends>,
    /// What they say to their user. A guest may have taken the server over, and then these are the guest's words.
    pub log: PipeReader,
}

/// Both end at once when this is dropped.
#[derive(Debug)]
pub struct Programs {
    pub server: Jailed,
    pub opener: Jailed,
}

/// Starts `program` twice to serve `folders` to the guest of the machine `machine`, which has the ID of
/// [`Jail::for_machine`]. `user` is the opener's. Each folder has to be opened as that user, and so that nobody moves
/// it while it's open.
pub fn start(program: &Path, user: User<'_>, machine: u128, folders: Vec<Folder>) -> io::Result<Started> {
    let failed = |error: io::Error| io::Error::new(error.kind(), format!("{}: {error}", program.display()));
    let count = (folders.len() + SPARE).min(MOST_ENDS);
    let pairs = || (0..count).map(|_| pair()).collect::<io::Result<Vec<_>>>();
    let (ends, servers): (Vec<_>, Vec<_>) = pairs()?.into_iter().unzip();
    let (asks, openers): (Vec<_>, Vec<_>) = pairs()?.into_iter().unzip();
    let (log, stderr) = io::pipe()?;
    let says = |to: OwnedHandle| Handles { stderr: Some(to), ..Handles::default() };

    let (pipes, mut more) = name_ends(servers);
    let (to_opener, handles) = name_ends(asks);
    more.extend(handles);
    let mut arguments = vec![PIPES.to_owned(), pipes, OPENER.to_owned(), to_opener];
    for Folder { name, read_only, .. } in &folders {
        arguments.extend([SHARE.to_owned(), format!("{name}:{}", may(*read_only))]);
    }
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    let server = Jail::for_helper("folders", machine)
        .memory_limit(SERVER_MEMORY)
        .spawn_with(program, &arguments, says(stderr.try_clone()?.into()), more)
        .map_err(failed)?;

    let (asks, mut more) = name_ends(openers);
    // To put into it what was opened. The server has nothing of the opener but the pipes.
    let process = with_only(&server, PROCESS_DUP_HANDLE)?;
    let number = |handle: &OwnedHandle| format!("handle={}", handle.as_raw_handle() as usize);
    let mut arguments = vec![ASKS.to_owned(), asks, SERVER.to_owned(), number(&process)];
    more.push(process);
    let token = token_for_files(user)?;
    arguments.extend([TOKEN.to_owned(), number(&token)]);
    more.push(token);
    for Folder { name, read_only, root } in folders {
        // To find what is in it, whose own access lists say the rest. Whoever opened it may have asked for more,
        // such as to change who else may open it.
        let root = with_only(&root, FOLDER_RIGHTS)?;
        arguments.extend([FOLDER.to_owned(), format!("{name}:{}:{}", may(read_only), number(&root))]);
        more.push(root);
    }
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    let opener = Jail::for_users_files(OPENER_MEMORY)
        .spawn_as(user, program, &arguments, says(stderr.into()), more)
        .map_err(failed)?;
    Ok(Started { programs: Programs { server, opener }, ends, log })
}

fn may(read_only: bool) -> &'static str {
    if read_only { "ro" } else { "rw" }
}

fn invalid(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

/// What the command line gives one of the two.
#[derive(Default)]
struct Given {
    pipes: Vec<Ends>,
    opener: Vec<Ends>,
    shares: Vec<Share>,
    asks: Vec<Ends>,
    server: Option<OwnedHandle>,
    token: Option<OwnedHandle>,
    folders: Vec<Folder>,
}

impl Given {
    /// # Safety
    /// As for [`run`].
    unsafe fn take(arguments: &[String]) -> io::Result<Self> {
        let mut given = Given::default();
        for option in arguments.chunks(2) {
            let [name, value] = option else { return Err(invalid(format!("{option:?} is no option"))) };
            // SAFETY: the caller says that all of these handles are for this, and each option is taken once.
            unsafe {
                match name.as_str() {
                    PIPES if given.pipes.is_empty() => given.pipes = take_ends(value)?,
                    OPENER if given.opener.is_empty() => given.opener = take_ends(value)?,
                    ASKS if given.asks.is_empty() => given.asks = take_ends(value)?,
                    SERVER if given.server.is_none() => {
                        let [server] = take_named("folder server", ["handle"], value)?;
                        given.server = Some(server);
                    }
                    TOKEN if given.token.is_none() => {
                        let [token] = take_named("token", ["handle"], value)?;
                        given.token = Some(token);
                    }
                    SHARE => {
                        let (name, read_only) = name_of(value)?;
                        given.shares.push(Share { name, read_only });
                    }
                    FOLDER => {
                        let (share, handle) = value.rsplit_once(':').unwrap_or((value, ""));
                        let (name, read_only) = name_of(share)?;
                        let [root] = take_named("shared folder", ["handle"], handle)?;
                        given.folders.push(Folder { name, read_only, root });
                    }
                    _ => return Err(invalid(format!("{option:?} is no option"))),
                }
            }
        }
        Ok(given)
    }
}

/// A folder's name, and whether it's only to be read.
fn name_of(share: &str) -> io::Result<(String, bool)> {
    match share.split_once(':') {
        Some((name, may @ ("ro" | "rw"))) => Ok((name.to_owned(), may == "ro")),
        _ => Err(invalid(format!("{share:?} is no folder"))),
    }
}

/// The program itself, with its arguments. The server ends when the VMM has closed all of the pipes, and the opener
/// when the server has.
///
/// # Safety
/// They have to be what [`start`] gave this process, and this may be done only once.
pub unsafe fn run(arguments: &[String]) -> io::Result<()> {
    // SAFETY: the caller says so.
    match unsafe { Given::take(arguments) }? {
        Given { pipes, opener, shares, asks, server: None, token: None, folders }
            if !pipes.is_empty()
                && pipes.len() == opener.len()
                && !shares.is_empty()
                && asks.is_empty()
                && folders.is_empty() =>
        {
            let (shares, memory) = (Arc::<[Share]>::from(shares), Arc::<Memory>::default());
            all_of(pipes.into_iter().zip(opener).map(|(ends, opener)| {
                let (opener, memory) = (Opener::new(opener, Arc::clone(&shares)), Arc::clone(&memory));
                move || serve::serve(ends, opener, &memory)
            }))
        }
        Given { pipes, opener, shares, asks, server: Some(server), token: Some(token), folders }
            if !asks.is_empty()
                && !folders.is_empty()
                && pipes.is_empty()
                && opener.is_empty()
                && shares.is_empty() =>
        {
            let (server, token) = (Arc::new(server), Arc::new(token));
            let folders = Arc::<[Folder]>::from(folders);
            all_of(asks.into_iter().map(|ends| {
                let (server, token) = (Arc::clone(&server), Arc::clone(&token));
                let folders = Arc::clone(&folders);
                move || {
                    make_files_with(&token)?;
                    opener::answer(&ends, &folders, server.as_handle())
                }
            }))
        }
        _ => Err(invalid("there is nothing to serve".to_owned())),
    }
}

/// Does all of them at once, and waits for the last to end.
fn all_of<T: FnOnce() -> io::Result<()> + Send + 'static>(parts: impl Iterator<Item = T>) -> io::Result<()> {
    let threads: Vec<_> = parts.map(thread::spawn).collect();
    let mut result = Ok(());
    for thread in threads {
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
    let seen = super::held::look(&folder).map_err(|_| io::Error::other("it can't be looked at"))?;
    if !seen.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotADirectory, format!("{} is no folder", path.display())));
    }
    Ok(folder.into())
}
