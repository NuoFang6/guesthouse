// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the opener does for a server that asks for what it shouldn't.

use std::fs;
use std::path::PathBuf;

use super::super::start::open_folder;
use super::*;

/// A folder that is shared both ways, as 0 to change and as 1 only to read, and the server's end of the pipes.
struct Asking {
    _all: tempfile::TempDir,
    inside: PathBuf,
    ends: Ends,
    answering: Option<thread::JoinHandle<io::Result<()>>>,
}

impl Asking {
    fn new() -> Self {
        let all = tempfile::tempdir().unwrap();
        let inside = all.path().join("inside");
        fs::create_dir(&inside).unwrap();
        fs::create_dir(inside.join("d")).unwrap();
        fs::write(inside.join("f"), "as it was").unwrap();
        let folder =
            |read_only| Folder { name: "shared".into(), read_only, root: open_folder(&inside).unwrap() };
        let folders = [folder(false), folder(true)];
        let (ends, theirs) = pair().unwrap();
        let answering = thread::spawn(move || {
            // SAFETY: it's this process's own, which needs no closing.
            let this = unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) };
            answer(&theirs, &folders, this)
        });
        Asking { _all: all, inside, ends, answering: Some(answering) }
    }

    /// The error, or zero, and the number behind it.
    fn ask(&self, ask: &Ask) -> (u32, u64) {
        ask.write(&self.ends.to).unwrap();
        let answer = Answer::read(&self.ends.from).unwrap();
        (answer.0[0] as u32, answer.0[1])
    }

    fn opened(&self, ask: &Ask) -> OwnedHandle {
        let (error, handle) = self.ask(ask);
        assert_eq!(error, 0, "{ask:?}");
        // SAFETY: it was put into this process for this.
        unsafe { OwnedHandle::from_raw_handle(handle as usize as RawHandle) }
    }
}

fn ask(what: What, share: u16, path: &str) -> Ask {
    Ask::new(what, share, &path.encode_utf16().collect::<Vec<_>>())
}

#[test]
fn a_folder_to_be_read_is_changed_by_no_ask() {
    let asking = Asking::new();
    let to = "g".encode_utf16().collect();
    for ask in [
        Ask { flags: flag::WRITE, ..ask(What::File, 1, "f") },
        Ask { flags: flag::READ | flag::WRITE, ..ask(What::File, 1, "f") },
        Ask { flags: flag::READ, ..ask(What::MakeFile, 1, "f") },
        Ask { flags: flag::WRITE | flag::ANEW, ..ask(What::MakeFile, 1, "new") },
        ask(What::MakeFolder, 1, "new"),
        ask(What::Remove, 1, "f"),
        Ask { flags: flag::FOLDER, ..ask(What::Remove, 1, "d") },
        Ask { to, ..ask(What::Rename, 1, "f") },
        Ask { written: 1, ..ask(What::Change, 1, "f") },
        Ask { flags: flag::READ_ONLY | flag::CHANGES_READ_ONLY, ..ask(What::Change, 1, "f") },
        ask(What::Holes, 1, "f"),
    ] {
        assert_eq!(asking.ask(&ask).0, Errno::EROFS, "{ask:?}");
    }
    assert_eq!(asking.ask(&ask(What::Look, 2, "")).0, Errno::ENOENT, "there are only two");
    assert_eq!(fs::read_dir(&asking.inside).unwrap().count(), 2);
    assert_eq!(fs::read_to_string(asking.inside.join("f")).unwrap(), "as it was");
}

#[test]
fn what_is_opened_is_good_for_what_was_asked_and_nothing_else() {
    let asking = Asking::new();
    let flags = flag::READ;
    let file = asking.opened(&Ask { flags, ..ask(What::File, 1, "f") });
    let file = File::from(file);
    let mut data = [0; 20];
    assert_eq!(held::read(&file, 0, &mut data).unwrap(), 9);
    assert_eq!(held::write(&file, Some(0), b"x").unwrap_err(), Refused(Errno::EACCES));
    assert_eq!(held::resize(&file, 0).unwrap_err(), Refused(Errno::EACCES));
    let flags = flag::WRITE;
    let file = File::from(asking.opened(&Ask { flags, ..ask(What::File, 0, "f") }));
    assert_eq!(held::read(&file, 0, &mut data).unwrap_err(), Refused(Errno::EACCES));
    assert_eq!(held::write(&file, Some(0), b"A").unwrap(), 1);
    assert_eq!(fs::read_to_string(asking.inside.join("f")).unwrap(), "As it was");
    // Nor can a folder be renamed or removed by what it's listed with.
    let folder = asking.opened(&ask(What::Folder, 0, "d"));
    let seen = held::look(&folder).unwrap();
    assert_eq!(held::entries(&folder, &seen, &seen, &mut |_| Ok(())).unwrap().len(), 2);
    let delete = windows_sys::Wdk::Storage::FileSystem::FILE_DISPOSITION_INFORMATION { DeleteFile: true };
    let class = windows_sys::Wdk::Storage::FileSystem::FileDispositionInformation;
    assert_eq!(held::set(&folder, class, &delete).unwrap_err(), Refused(Errno::EACCES));
}

#[test]
fn a_server_that_asks_for_what_is_no_ask_is_answered_no_more() {
    use std::io::Write;
    for wrong in [vec![0xff; 100], {
        let mut look = Vec::new();
        ask(What::Look, 0, "ab").write(&mut look).unwrap();
        // `..`, where there was a name.
        look[24..].copy_from_slice(&[b'.', 0, b'.', 0]);
        look
    }] {
        let mut asking = Asking::new();
        assert_eq!(asking.ask(&ask(What::Look, 0, "f")).0, 0);
        asking.ends.to.write_all(&wrong).unwrap();
        let ended = asking.answering.take().unwrap().join().unwrap();
        assert_eq!(ended.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(Answer::read(&asking.ends.from).is_err());
    }
}

/// The server's own view of an opener that has gone.
#[test]
fn a_server_without_its_opener_opens_nothing() {
    let (ends, theirs) = pair().unwrap();
    drop(theirs);
    let opener = Opener::new(ends, [Share { name: "shared".into(), read_only: false }].into());
    assert_eq!(opener.shared(0).look(&[]).unwrap_err(), Refused(Errno::EIO));
    assert_eq!(opener.shared(0).file(&[1], true, false).unwrap_err(), Refused(Errno::EIO));
    // Never even asked.
    let up = [b'.', b'.'].map(u16::from);
    assert_eq!(opener.shared(0).look(&up).unwrap_err(), Refused(Errno::EIO));
}
