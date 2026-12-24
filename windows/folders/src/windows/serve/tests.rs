// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The server, asked by the guests' own client for Windows, and by a guest that writes what it likes.

mod escapes;
mod hostile;
mod kept;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use guesthouse_p9::{Client, Error, SetAttr, dt, mode};

use super::super::start::open_folder;
use super::*;

/// The guest's end of a connection, without a VMM or any pipe between.
struct Wire {
    session: Session,
    replies: Vec<u8>,
}

impl Write for Wire {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let replies = &mut self.replies;
        self.session
            .take(data, |reply| {
                replies.extend_from_slice(reply);
                Ok(())
            })
            .map_err(|Broken| io::Error::from(io::ErrorKind::ConnectionReset))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Wire {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let count = into.len().min(self.replies.len());
        into[..count].copy_from_slice(&self.replies[..count]);
        self.replies.drain(..count);
        Ok(count)
    }
}

type Guest = Client<Wire>;

/// A folder that is shared both ways, `shared` to change and `look` only to read, and beside it one that isn't.
struct Shared {
    _all: tempfile::TempDir,
    inside: PathBuf,
    outside: PathBuf,
    folders: Arc<[Folder]>,
}

const SECRET: &str = "not the guest's";

impl Shared {
    fn new() -> Self {
        let all = tempfile::tempdir().unwrap();
        let [inside, outside] = ["inside", "outside"].map(|name| all.path().join(name));
        for folder in [&inside, &outside] {
            fs::create_dir(folder).unwrap();
        }
        fs::write(outside.join("secret"), SECRET).unwrap();
        let folder = |name: &str, read_only| Folder {
            name: name.to_owned(),
            read_only,
            root: open_folder(&inside).unwrap(),
        };
        let folders = [folder("shared", false), folder("look", true)].into();
        Shared { _all: all, inside, outside, folders }
    }

    fn opener(&self) -> Arc<Opener> {
        Arc::new(Opener::in_this_process(Arc::clone(&self.folders)).unwrap())
    }

    fn session(&self) -> Session {
        Session::new(self.opener(), Arc::default())
    }

    /// A guest that has mounted the folder by that name, as its fid 0.
    fn mounted(&self, name: &str) -> Guest {
        let mut guest = Client::new(Wire { session: self.session(), replies: Vec::new() });
        guest.version(65536).unwrap();
        let root = guest.new_fid();
        assert!(guest.attach(root, name, "nobody", 0).unwrap().is_dir());
        assert_eq!(root, 0);
        guest
    }

    /// Nothing that isn't shared was changed.
    fn outside_is_as_it_was(&self) {
        let names: Vec<_> =
            fs::read_dir(&self.outside).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, ["secret"]);
        assert_eq!(fs::read_to_string(self.outside.join("secret")).unwrap(), SECRET);
    }
}

fn errno<T: std::fmt::Debug>(result: guesthouse_p9::Result<T>) -> u32 {
    match result {
        Err(Error::Remote(errno)) => errno,
        other => panic!("it was to be refused: {other:?}"),
    }
}

/// A fid of what is at `path`, with a `/` between two names.
fn walked(guest: &mut Guest, path: &str) -> guesthouse_p9::Result<u32> {
    let names: Vec<&str> = path.split('/').filter(|name| !name.is_empty()).collect();
    let fid = guest.new_fid();
    let qids = guest.walk(0, fid, &names)?;
    if qids.len() < names.len() { Err(Error::Remote(Errno::ENOENT)) } else { Ok(fid) }
}

fn opened(guest: &mut Guest, path: &str, flags: u32) -> guesthouse_p9::Result<u32> {
    let fid = walked(guest, path)?;
    guest.lopen(fid, flags).map(|_| fid)
}

fn read(guest: &mut Guest, path: &str) -> guesthouse_p9::Result<String> {
    let fid = opened(guest, path, open::O_RDONLY)?;
    let data = guest.read(fid, 0, 1 << 20)?;
    guest.clunk(fid)?;
    Ok(String::from_utf8(data).unwrap())
}

/// Makes the file `name` in the folder at `path`.
fn write(guest: &mut Guest, path: &str, name: &str, data: &str) -> guesthouse_p9::Result<()> {
    let fid = walked(guest, path)?;
    guest.lcreate(fid, name, open::O_WRONLY | open::O_TRUNC, 0o644, 0)?;
    assert_eq!(guest.write(fid, 0, data.as_bytes())?, data.len());
    guest.clunk(fid)
}

/// The names in the folder at `path` and what each is, by name.
fn listed(guest: &mut Guest, path: &str) -> guesthouse_p9::Result<Vec<(String, u8)>> {
    let fid = opened(guest, path, open::O_RDONLY | open::O_DIRECTORY)?;
    let mut all: Vec<(String, u8)> = Vec::new();
    let mut offset = 0;
    loop {
        // Few at once, so that it takes more than one.
        let some = guest.readdir(fid, offset, 300)?;
        let Some(last) = some.last() else { break };
        offset = last.offset;
        all.extend(some.into_iter().map(|entry| (entry.name, entry.ty)));
    }
    guest.clunk(fid)?;
    all.sort();
    Ok(all)
}

#[test]
fn files_go_both_ways() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    fs::write(shared.inside.join("from the PC.txt"), "hello").unwrap();
    assert_eq!(read(&mut guest, "from the PC.txt").unwrap(), "hello");
    // Windows doesn't tell capitals from small letters.
    assert_eq!(read(&mut guest, "FROM the pc.TXT").unwrap(), "hello");

    write(&mut guest, "", "vom Gast ü 日本.txt", "hallo").unwrap();
    assert_eq!(fs::read_to_string(shared.inside.join("vom Gast ü 日本.txt")).unwrap(), "hallo");
    // Shorter than before, and nothing of that is left.
    write(&mut guest, "", "vom Gast ü 日本.txt", "ha").unwrap();
    assert_eq!(fs::read_to_string(shared.inside.join("vom Gast ü 日本.txt")).unwrap(), "ha");

    // More than one message holds.
    let much = "0123456789abcdef".repeat(20_000);
    write(&mut guest, "", "much", &much).unwrap();
    assert!(fs::read_to_string(shared.inside.join("much")).unwrap() == much);
    assert!(read(&mut guest, "much").unwrap() == much);

    let fid = opened(&mut guest, "much", open::O_RDWR).unwrap();
    assert_eq!(guest.write(fid, 16, b"XX").unwrap(), 2);
    assert_eq!(guest.read(fid, 15, 4).unwrap(), b"fXX2");
    assert_eq!(guest.read(fid, much.len() as u64, 10).unwrap(), b"");
    assert_eq!(guest.read(fid, 1 << 60, 10).unwrap(), b"");
    guest.fsync(fid).unwrap();
}

#[test]
fn what_is_appended_goes_to_the_end_wherever_that_is() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    fs::write(shared.inside.join("log"), "one").unwrap();
    let fid = opened(&mut guest, "log", open::O_WRONLY | open::O_APPEND).unwrap();
    fs::write(shared.inside.join("log"), "one two").unwrap();
    assert_eq!(guest.write(fid, 3, b" three").unwrap(), 6);
    assert_eq!(fs::read_to_string(shared.inside.join("log")).unwrap(), "one two three");
    assert_eq!(errno(guest.read(fid, 0, 1)), errno::EBADF, "it's open only to be written");
}

#[test]
fn folders_are_made_listed_renamed_and_removed() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    assert!(guest.mkdir(0, "a", 0o755, 0).unwrap().is_dir());
    assert_eq!(errno(guest.mkdir(0, "A", 0o755, 0)), Errno::EEXIST);
    for n in 0..40 {
        write(&mut guest, "a", &format!("file {n:02}"), "x").unwrap();
    }
    let a = walked(&mut guest, "a").unwrap();
    guest.mkdir(a, "b", 0o755, 0).unwrap();
    let found = listed(&mut guest, "a").unwrap();
    assert_eq!(found.len(), 43, "{found:?}");
    assert_eq!(found[..2], [(".".to_owned(), dt::DIR), ("..".to_owned(), dt::DIR)]);
    assert_eq!(found[2], ("b".to_owned(), dt::DIR));
    assert_eq!(found[42], ("file 39".to_owned(), dt::REG));

    // A file takes another's place, and a folder an empty one's.
    guest.renameat(a, "file 00", a, "file 01").unwrap();
    assert_eq!(errno(guest.renameat(a, "file 02", a, "b")), Errno::EISDIR);
    guest.mkdir(0, "c", 0o755, 0).unwrap();
    assert_eq!(errno(guest.renameat(0, "c", a, "file 03")), Errno::ENOTDIR);
    assert_eq!(errno(guest.renameat(0, "c", 0, "a")), Errno::ENOTEMPTY);
    guest.renameat(0, "c", a, "b").unwrap();
    // Only the letters change.
    guest.renameat(a, "file 05", a, "FILE 05").unwrap();
    assert!(listed(&mut guest, "a").unwrap().iter().any(|(name, _)| name == "FILE 05"));

    assert_eq!(errno(guest.unlinkat(0, "a", AT_REMOVEDIR)), Errno::ENOTEMPTY);
    assert_eq!(errno(guest.unlinkat(0, "a", 0)), Errno::EISDIR);
    assert_eq!(errno(guest.unlinkat(a, "file 07", AT_REMOVEDIR)), Errno::ENOTDIR);
    for (name, ty) in listed(&mut guest, "a").unwrap() {
        if ty == dt::REG {
            guest.unlinkat(a, &name, 0).unwrap();
        }
    }
    guest.unlinkat(a, "b", AT_REMOVEDIR).unwrap();
    guest.unlinkat(0, "a", AT_REMOVEDIR).unwrap();
    assert_eq!(fs::read_dir(&shared.inside).unwrap().count(), 0);
    assert_eq!(errno(guest.getattr(a, getattr::BASIC)), Errno::ENOENT);
}

/// As a guest does that has a folder's file in use while another program there renames the folder.
#[test]
fn what_is_renamed_stays_what_the_guest_has_it_as() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    guest.mkdir(0, "old", 0o755, 0).unwrap();
    guest.mkdir(0, "older", 0o755, 0).unwrap();
    write(&mut guest, "old", "f", "in old").unwrap();
    write(&mut guest, "older", "f", "in older").unwrap();
    let [file, other] = ["OLD/f", "older/f"].map(|path| walked(&mut guest, path).unwrap());
    guest.renameat(0, "old", 0, "new").unwrap();
    for (fid, said) in [(file, "in old"), (other, "in older")] {
        guest.lopen(fid, open::O_RDONLY).unwrap();
        assert_eq!(guest.read(fid, 0, 100).unwrap(), said.as_bytes());
    }
}

/// A temporary file is often removed as soon as it's open.
#[test]
fn an_open_file_goes_on_without_its_name() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    let file = guest.new_fid();
    guest.walk(0, file, &[]).unwrap();
    guest.lcreate(file, "tmp", open::O_RDWR | open::O_EXCL, 0o600, 0).unwrap();
    guest.unlinkat(0, "tmp", 0).unwrap();
    assert_eq!(fs::read_dir(&shared.inside).unwrap().count(), 0);
    assert_eq!(guest.write(file, 0, b"still").unwrap(), 5);
    assert_eq!(guest.read(file, 0, 9).unwrap(), b"still");
    assert_eq!(guest.getattr(file, getattr::BASIC).unwrap().size, 5);
    guest.setattr(file, &SetAttr { valid: setattr::SIZE, size: 2, ..SetAttr::default() }).unwrap();
    assert_eq!(guest.read(file, 0, 9).unwrap(), b"st");
}

#[test]
fn attributes_are_what_a_guest_expects() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    write(&mut guest, "", "f", "12345").unwrap();
    let fid = walked(&mut guest, "f").unwrap();
    let time = Timespec { sec: 1_000_000_000, nsec: 123_456_700 };
    let times = setattr::MTIME | setattr::MTIME_SET;
    guest.setattr(fid, &SetAttr { valid: times, mtime: time, ..SetAttr::default() }).unwrap();
    let seen = guest.getattr(fid, getattr::ALL).unwrap();
    assert_eq!((seen.size, seen.mtime, seen.mode, seen.nlink), (5, time, mode::S_IFREG | 0o777, 1));
    let modified = fs::metadata(shared.inside.join("f")).unwrap().modified().unwrap();
    let since = modified.duration_since(std::time::SystemTime::UNIX_EPOCH).unwrap();
    assert_eq!((since.as_secs(), since.subsec_nanos()), (1_000_000_000, 123_456_700));
    // One before 1970 comes back as it was, and one that Windows has no number for is refused.
    let early = Timespec { sec: (-5i64) as u64, nsec: 100 };
    guest.setattr(fid, &SetAttr { valid: times, mtime: early, ..SetAttr::default() }).unwrap();
    assert_eq!(guest.getattr(fid, getattr::ALL).unwrap().mtime, early);
    for (sec, nsec) in
        [(i64::MIN as u64, 0), (i64::MAX as u64, 0), ((-11_644_473_600i64) as u64, 0), (0, 1 << 40)]
    {
        let mtime = Timespec { sec, nsec };
        let refused = guest.setattr(fid, &SetAttr { valid: times, mtime, ..SetAttr::default() });
        assert_eq!(errno(refused), Errno::EINVAL, "{mtime:?}");
    }

    // Read-only, which keeps nobody from removing it, as in Linux.
    guest.setattr(fid, &SetAttr { valid: setattr::MODE, mode: 0o444, ..SetAttr::default() }).unwrap();
    assert!(fs::metadata(shared.inside.join("f")).unwrap().permissions().readonly());
    assert_eq!(guest.getattr(fid, getattr::ALL).unwrap().mode, mode::S_IFREG | 0o555);
    assert_eq!(errno(opened(&mut guest, "f", open::O_WRONLY)), Errno::EACCES);
    guest
        .setattr(fid, &SetAttr { valid: setattr::UID | setattr::GID, uid: 7, ..SetAttr::default() })
        .unwrap();
    guest.unlinkat(0, "f", 0).unwrap();
    let made = guest.new_fid();
    guest.walk(0, made, &[]).unwrap();
    guest.lcreate(made, "object", open::O_WRONLY, 0o444, 0).unwrap();
    assert_eq!(guest.write(made, 0, b"x").unwrap(), 1, "whoever makes it may write it");
    assert!(fs::metadata(shared.inside.join("object")).unwrap().permissions().readonly());
    guest.clunk(made).unwrap();
    write(&mut guest, "", "g", "").unwrap();
    guest.renameat(0, "g", 0, "object").unwrap();

    let root = guest.getattr(0, getattr::ALL).unwrap();
    assert!(root.qid.is_dir() && root.mode == mode::S_IFDIR | 0o777);
    let room = guest.statfs(0).unwrap();
    assert!(room.blocks > room.bfree && room.bfree >= room.bavail && room.bsize >= 512, "{room:?}");
    assert_eq!((room.fs_type, room.namelen), (FILE_SYSTEM, 255));
}

#[test]
fn a_folder_that_is_only_to_be_read_is_changed_by_nothing() {
    let shared = Shared::new();
    fs::create_dir(shared.inside.join("d")).unwrap();
    fs::write(shared.inside.join("f"), "as it was").unwrap();
    let before = fs::metadata(shared.inside.join("f")).unwrap().modified().unwrap();
    let mut guest = shared.mounted("look");
    assert_eq!(read(&mut guest, "f").unwrap(), "as it was");
    assert_eq!(listed(&mut guest, "").unwrap().len(), 4);

    let fid = walked(&mut guest, "f").unwrap();
    for flags in
        [open::O_WRONLY, open::O_RDWR, open::O_RDONLY | open::O_TRUNC, open::O_WRONLY | open::O_APPEND]
    {
        assert_eq!(errno(guest.lopen(fid, flags)), Errno::EROFS, "{flags:o}");
    }
    for valid in
        [setattr::MODE, setattr::SIZE, setattr::MTIME, setattr::ATIME | setattr::ATIME_SET, setattr::UID]
    {
        let change = SetAttr { valid, mode: 0o444, ..SetAttr::default() };
        assert_eq!(errno(guest.setattr(fid, &change)), Errno::EROFS, "{valid:x}");
    }
    guest.lopen(fid, open::O_RDONLY).unwrap();
    assert_eq!(errno(guest.write(fid, 0, b"x")), errno::EBADF);
    assert_eq!(errno(guest.lcreate(0, "new", open::O_RDONLY, 0o644, 0)), Errno::EROFS);
    assert_eq!(errno(guest.mkdir(0, "new", 0o755, 0)), Errno::EROFS);
    assert_eq!(errno(guest.unlinkat(0, "f", 0)), Errno::EROFS);
    assert_eq!(errno(guest.unlinkat(0, "d", AT_REMOVEDIR)), Errno::EROFS);
    assert_eq!(errno(guest.renameat(0, "f", 0, "g")), Errno::EROFS);
    // Not by the other mount's folder either.
    let writable = guest.new_fid();
    guest.attach(writable, "shared", "nobody", 0).unwrap();
    assert_eq!(errno(guest.renameat(0, "f", writable, "g")), errno::EXDEV);
    assert_eq!(errno(guest.renameat(writable, "f", 0, "g")), errno::EXDEV);

    assert_eq!(fs::read_dir(&shared.inside).unwrap().count(), 2);
    let after = fs::metadata(shared.inside.join("f")).unwrap();
    assert!(after.modified().unwrap() == before && !after.permissions().readonly());
}
