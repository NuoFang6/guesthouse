// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What of the user's files stays as it is, or comes back, when a guest asks for something out of the ordinary, and
//! what a guest may use up.

use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CASE_SENSITIVE_INFORMATION, FileCaseSensitiveInformation, NtSetInformationFile,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::*;

fn grown(guest: &mut Guest, fid: u32, size: u64) -> guesthouse_p9::Result<()> {
    guest.setattr(fid, &SetAttr { valid: setattr::SIZE, size, ..SetAttr::default() })
}

#[test]
fn a_change_of_the_mode_leaves_the_other_attributes() {
    let shared = Shared::new();
    let file = shared.inside.join("f");
    let its_own = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE;
    let made = fs::OpenOptions::new().write(true).create_new(true).attributes(its_own).open(&file);
    drop(made.unwrap());
    let attributes = || fs::metadata(&file).unwrap().file_attributes();
    assert_eq!(attributes(), its_own);
    let mut guest = shared.mounted("shared");
    let fid = walked(&mut guest, "f").unwrap();
    for (mode, expected) in [(0o444, its_own | FILE_ATTRIBUTE_READONLY), (0o644, its_own), (0o644, its_own)] {
        guest.setattr(fid, &SetAttr { valid: setattr::MODE, mode, ..SetAttr::default() }).unwrap();
        assert_eq!(attributes(), expected, "{mode:o}");
    }
}

/// Has the names in `folder` differ by their capitals alone, if this PC lets a user do that.
fn capitals_matter_in(folder: &Path) -> bool {
    let open = fs::OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .unwrap();
    let info = FILE_CASE_SENSITIVE_INFORMATION { Flags: 1 };
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the folder is open, and the structure is the class's and of the size given.
    let set = unsafe {
        let size = size_of_val(&info) as u32;
        let info = (&raw const info).cast();
        NtSetInformationFile(open.as_raw_handle(), &mut status, info, size, FileCaseSensitiveInformation)
    };
    set >= 0
}

#[test]
fn where_capitals_matter_a_rename_moves_only_the_one_that_is_meant() {
    let shared = Shared::new();
    if !capitals_matter_in(&shared.inside) {
        println!("this PC has no folders in which capitals matter, so there is none to try");
        return;
    }
    let mut guest = shared.mounted("shared");
    for (name, said) in [("a", "small"), ("A", "capital")] {
        write(&mut guest, "", name, said).unwrap();
    }
    let [small, capital] = ["a", "A"].map(|name| walked(&mut guest, name).unwrap());
    guest.renameat(0, "a", 0, "b").unwrap();
    for (fid, said) in [(small, "small"), (capital, "capital")] {
        guest.lopen(fid, open::O_RDONLY).unwrap();
        assert_eq!(guest.read(fid, 0, 100).unwrap(), said.as_bytes());
    }
}

#[test]
fn an_empty_folder_is_there_again_if_another_does_not_get_its_place() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    guest.mkdir(0, "from", 0o755, 0).unwrap();
    guest.mkdir(0, "to", 0o755, 0).unwrap();
    fs::write(shared.inside.join("from").join("f"), "f").unwrap();
    // Windows renames no folder while somebody has a file in it open.
    let in_use = fs::File::open(shared.inside.join("from").join("f")).unwrap();
    errno(guest.renameat(0, "from", 0, "to"));
    assert!(shared.inside.join("from").join("f").exists());
    assert_eq!(fs::read_dir(shared.inside.join("to")).unwrap().count(), 0);
    drop(in_use);
    guest.renameat(0, "from", 0, "to").unwrap();
    assert_eq!(read(&mut guest, "to/f").unwrap(), "f");
}

#[test]
fn a_write_may_lie_only_so_far_behind_the_end() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    write(&mut guest, "", "f", "start").unwrap();
    let fid = opened(&mut guest, "f", open::O_RDWR).unwrap();
    assert_eq!(errno(guest.write(fid, 5 + MOST_GAP + 1, b"x")), errno::EFBIG);
    for offset in [u64::MAX, i64::MAX as u64] {
        assert_eq!(errno(guest.write(fid, offset, b"x")), Errno::EINVAL);
    }
    assert_eq!(guest.getattr(fid, getattr::BASIC).unwrap().size, 5);
    assert_eq!(guest.write(fid, 1 << 20, b"end").unwrap(), 3);
    assert_eq!(guest.read(fid, 0, 8).unwrap(), b"start\0\0\0");
    assert_eq!(guest.read(fid, (1 << 20) - 2, 9).unwrap(), b"\0\0end");
    // As programs do that copy a large file: its size first. What comes next isn't behind the end then.
    grown(&mut guest, fid, 1 << 30).unwrap();
    assert_eq!(guest.write(fid, 1 << 20, b"END").unwrap(), 3);
    assert_eq!(guest.read(fid, (1 << 30) - 1, 9).unwrap(), b"\0");
    // More than there is room for.
    assert_eq!(errno(grown(&mut guest, fid, 1 << 60)), Errno::ENOSPC);
    assert_eq!(guest.getattr(fid, getattr::BASIC).unwrap().size, 1 << 30);
}

#[test]
fn some_of_the_volume_is_left_to_its_user() {
    let shared = Shared::new();
    let file = fs::File::create(shared.inside.join("f")).unwrap();
    let room = held::room(&file).unwrap();
    let free = room.available * u64::from(room.unit);
    held::has_room(&file, 1).unwrap();
    // Others use the volume meanwhile, so not to the byte.
    assert_eq!(held::has_room(&file, free - (1 << 20)).unwrap_err(), Refused(Errno::ENOSPC));
    assert_eq!(held::has_room(&file, u64::MAX).unwrap_err(), Refused(Errno::ENOSPC));
}

#[test]
fn without_room_nothing_new_is_made_and_what_is_there_still_opens() {
    let shared = Shared::new();
    fs::write(shared.inside.join("f"), "there").unwrap();
    let folder = &shared.folders[0];
    let name = |name: &str| name.encode_utf16().collect::<Vec<_>>();
    let (none, how) =
        (Refused(Errno::ENOSPC), Make { read: true, write: true, anew: false, read_only: false });
    let make = |path: &str, anew| {
        folder
            .make_file_with(Err(none), &name(path), Make { anew, ..how })
            .map(|file| held::look(&file).unwrap().size)
    };
    assert_eq!(make("f", false), Ok(5));
    for (path, anew) in [("f", true), ("new", false), ("new", true)] {
        assert_eq!(make(path, anew), Err(none), "{path} {anew}");
    }
    assert_eq!(folder.make_folder_with(Err(none), &name("d")).unwrap_err(), none);
    assert_eq!(fs::read_dir(&shared.inside).unwrap().count(), 1);
}

/// A guest of its own, whose connection shares `memory` with the test.
fn with_memory(shared: &Shared, memory: &Arc<Memory>) -> Guest {
    let session = Session::new(shared.opener(), Arc::clone(memory));
    let mut guest = Guest::new(Wire { session, replies: Vec::new() });
    guest.version(65536).unwrap();
    let root = guest.new_fid();
    guest.attach(root, "shared", "nobody", 0).unwrap();
    guest
}

type Does = fn(&mut Guest, u32);

/// Has `does` done while `held` is held, and says whether it waited for that, which it is to do if it `waits`. One
/// that isn't to has as long as a busy PC may take.
fn waited<T>(held: T, waits: bool, does: impl FnOnce() + Send) -> bool {
    let limit = Duration::from_millis(if waits { 200 } else { 20_000 });
    std::thread::scope(|scope| {
        let (since, other) = (Instant::now(), scope.spawn(does));
        while !other.is_finished() && since.elapsed() < limit {
            std::thread::sleep(Duration::from_millis(5));
        }
        let waited = !other.is_finished();
        drop(held);
        other.join().unwrap();
        waited
    })
}

/// Each of two that look at the room at once would take what is there for one.
#[test]
fn room_is_promised_to_one_only() {
    let shared = Shared::new();
    let memory = Memory::default();
    let file = fs::File::create(shared.inside.join("f")).unwrap();
    let room = held::room(&file).unwrap();
    let free = room.available * u64::from(room.unit);
    let most = free / 4 * 3;
    let promise = memory.room(&file, free / 2).unwrap();
    assert_eq!(memory.room(&file, most).unwrap_err(), Refused(Errno::ENOSPC));
    assert_eq!(memory.takes(&file, most).unwrap_err(), Refused(Errno::ENOSPC));
    memory.room(&file, 1).unwrap();
    drop(promise);
    memory.room(&file, most).unwrap();
    // What is taken at once isn't promised too.
    assert_eq!(*memory.takes(&file, most).unwrap(), 0);
}

#[test]
fn only_what_takes_room_waits_for_a_look_at_it() {
    let shared = Shared::new();
    let memory = Arc::new(Memory::default());
    let mut guest = with_memory(&shared, &memory);
    write(&mut guest, "", "f", &"x".repeat(5000)).unwrap();
    let fid = opened(&mut guest, "f", open::O_RDWR).unwrap();
    let all: [(&str, bool, Does); 6] = [
        ("what is written over", false, |guest, fid| assert_eq!(guest.write(fid, 0, b"y").unwrap(), 1)),
        ("a smaller size", false, |guest, fid| grown(guest, fid, 4500).unwrap()),
        ("a write", true, |guest, fid| assert_eq!(guest.write(fid, 1 << 20, b"x").unwrap(), 1)),
        ("a size", true, |guest, fid| grown(guest, fid, 4 << 20).unwrap()),
        ("a file", true, |guest, _| write(guest, "", "new", "").unwrap()),
        ("a folder", true, |guest, _| guest.mkdir(0, "d", 0o755, 0).map(drop).unwrap()),
    ];
    for (what, waits, does) in all {
        assert_eq!(waited(memory.makes(), waits, || does(&mut guest, fid)), waits, "{what}");
    }
    assert!(shared.inside.join("new").exists() && shared.inside.join("d").exists());
}

/// However long Windows takes with one file, the guest's others are made, grown and emptied.
#[test]
fn a_long_write_holds_up_its_own_file_only() {
    let shared = Shared::new();
    let memory = Arc::new(Memory::default());
    let mut guest = with_memory(&shared, &memory);
    let file = |name: &str| fs::File::open(shared.inside.join(name)).unwrap();
    let id = |name: &str| held::look(&file(name)).unwrap().id;
    write(&mut guest, "", "f", "there").unwrap();
    let (long, own) = (id("f"), opened(&mut guest, "f", open::O_RDWR).unwrap());
    // One with a lock of its own.
    let name = (0..9).map(|n| format!("other {n}")).find(|name| {
        write(&mut guest, "", name, "there").unwrap();
        !std::ptr::eq(memory.length(id(name)), memory.length(long))
    });
    let name = name.unwrap();
    let other = opened(&mut guest, &name, open::O_RDWR).unwrap();
    let written: Does = |guest, fid| assert_eq!(guest.write(fid, 1 << 20, b"x").unwrap(), 1);
    let sized: Does = |guest, fid| grown(guest, fid, 2 << 20).unwrap();
    let made: Does = |guest, _| {
        let fid = walked(guest, "").unwrap();
        guest.lcreate(fid, "new", open::O_WRONLY, 0o644, 0).map(drop).unwrap();
        guest.mkdir(0, "d", 0o755, 0).map(drop).unwrap();
    };
    for (what, fid, waits, does) in [
        ("another's write", other, false, written),
        ("another's size", other, false, sized),
        ("new ones", other, false, made),
        // Writes to one file go side by side.
        ("its own write", own, false, written),
        ("its own size", own, true, sized),
    ] {
        // What a write holds that Windows has much to do for.
        let writes = (memory.writes(long), memory.room(&file("f"), MOST_GAP).unwrap());
        assert_eq!(waited(writes, waits, || does(&mut guest, fid)), waits, "{what}");
    }
    for (name, waits) in [(&name[..], false), ("f", true)] {
        let emptied = || opened(&mut guest, name, open::O_WRONLY | open::O_TRUNC).map(drop).unwrap();
        assert_eq!(waited(memory.writes(long), waits, emptied), waits, "{name}");
        assert_eq!(file(name).metadata().unwrap().len(), 0);
    }
}

/// What a write waited for may have made the file shorter.
#[test]
fn a_write_that_waited_looks_at_the_file_anew() {
    let shared = Shared::new();
    let memory = Arc::new(Memory::default());
    let mut guest = with_memory(&shared, &memory);
    write(&mut guest, "", "f", "").unwrap();
    let fid = opened(&mut guest, "f", open::O_RDWR).unwrap();
    let file = fs::OpenOptions::new().write(true).open(shared.inside.join("f")).unwrap();
    let id = held::look(&file).unwrap().id;
    let long = MOST_GAP + (1 << 20);
    // At the end, where it takes more, and before it, where it takes none as long as the file is that long.
    for offset in [long, long - 1] {
        grown(&mut guest, fid, long).unwrap();
        let alone = memory.resizes(id);
        std::thread::scope(|scope| {
            let other = scope.spawn(|| guest.write(fid, offset, b"x"));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!other.is_finished());
            file.set_len(0).unwrap();
            drop(alone);
            assert_eq!(errno(other.join().unwrap()), errno::EFBIG, "{offset}");
        });
        assert_eq!(file.metadata().unwrap().len(), 0);
    }
}

#[test]
fn no_rename_makes_a_path_that_is_too_long() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    let name = "n".repeat(255);
    guest.mkdir(0, "a", 0o755, 0).unwrap();
    let mut at = walked(&mut guest, "a").unwrap();
    // The last one's path is as long as there may be one.
    for name in [&name[..]; 15].into_iter().chain([&name[..254]]) {
        guest.mkdir(at, name, 0o755, 0).unwrap();
        let next = guest.new_fid();
        guest.walk(at, next, &[name]).unwrap();
        at = next;
    }
    assert_eq!(errno(guest.renameat(0, "a", 0, "bb")), errno::ENAMETOOLONG);
    assert!(shared.inside.join("a").exists() && !shared.inside.join("bb").exists(), "nothing was renamed");
    guest.renameat(0, "a", 0, "b").unwrap();
    assert!(guest.getattr(at, getattr::BASIC).unwrap().qid.is_dir());
}

#[test]
fn all_connections_have_one_memory() {
    let shared = Shared::new();
    for n in 0..200 {
        fs::write(shared.inside.join(format!("file {n:03}")), "").unwrap();
    }
    let memory = Arc::new(Memory::of(40_000));
    let opener = shared.opener();
    let mounted = || {
        let mut guest = Guest::new(Wire {
            session: Session::new(Arc::clone(&opener), Arc::clone(&memory)),
            replies: Vec::new(),
        });
        guest.version(65536).unwrap();
        guest.attach(0, "shared", "nobody", 0).unwrap();
        guest.new_fid();
        guest
    };
    let (mut one, mut other) = (mounted(), mounted());
    let empty = memory.used();
    let fid = opened(&mut one, "", open::O_DIRECTORY).unwrap();
    let before = memory.used();
    assert!(before > empty);
    one.readdir(fid, 0, 65536).unwrap();
    // The same listing again takes the place of the one before, and another one has no room beside it.
    let with_one = memory.used();
    one.readdir(fid, 0, 65536).unwrap();
    assert_eq!(memory.used(), with_one);
    let another = opened(&mut other, "", open::O_DIRECTORY).unwrap();
    assert_eq!(errno(other.readdir(another, 0, 65536)), errno::EMFILE);
    let mut fids = 0;
    let refused = loop {
        match walked(&mut other, "file 001") {
            Ok(_) => fids += 1,
            refused => break errno(refused),
        }
    };
    assert!(refused == errno::EMFILE && fids > 0 && fids < 200, "{refused} {fids}");
    // What one gives back the other can have.
    one.clunk(fid).unwrap();
    other.readdir(another, 0, 65536).unwrap();
    drop((one, other));
    assert_eq!(memory.used(), 0);
}
