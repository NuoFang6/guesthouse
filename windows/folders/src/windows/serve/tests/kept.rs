// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What of the user's files stays as it is, or comes back, when a guest asks for something out of the ordinary, and
//! what a guest may use up.

use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CASE_SENSITIVE_INFORMATION, FileCaseSensitiveInformation, NtSetInformationFile,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SPARSE_FILE,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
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
fn a_file_that_grows_by_much_gets_a_hole_and_not_zeros() {
    const FAR: u64 = 64 << 30;
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    for name in ["written", "resized"] {
        write(&mut guest, "", name, "start").unwrap();
        let fid = opened(&mut guest, name, open::O_RDWR).unwrap();
        if name == "resized" {
            grown(&mut guest, fid, FAR).unwrap();
        }
        assert_eq!(guest.write(fid, FAR, b"end").unwrap(), 3);
        let seen = guest.getattr(fid, getattr::ALL).unwrap();
        assert_eq!(seen.size, FAR + 3);
        assert!(seen.blocks * 512 < 16 << 20, "{name} takes {} blocks", seen.blocks);
        assert_eq!(guest.read(fid, 0, 8).unwrap(), b"start\0\0\0");
        assert_eq!(guest.read(fid, FAR - 2, 9).unwrap(), b"\0\0end");
        guest.clunk(fid).unwrap();
        guest.unlinkat(0, name, 0).unwrap();
    }
    // A small gap is filled, and the file is as any other.
    write(&mut guest, "", "w", "start").unwrap();
    let fid = opened(&mut guest, "w", open::O_RDWR).unwrap();
    assert_eq!(guest.write(fid, 70_000, b"end").unwrap(), 3);
    grown(&mut guest, fid, 100_000).unwrap();
    assert_eq!(
        (guest.read(fid, 69_999, 4).unwrap(), guest.read(fid, 99_999, 9).unwrap().len()),
        (b"\0end".to_vec(), 1)
    );
    let attributes = fs::metadata(shared.inside.join("w")).unwrap().file_attributes();
    assert_eq!(attributes & FILE_ATTRIBUTE_SPARSE_FILE, 0);
    for (offset, refused) in [(u64::MAX, Errno::EINVAL), (i64::MAX as u64, Errno::EINVAL)] {
        assert_eq!(errno(guest.write(fid, offset, b"x")), refused);
    }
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
