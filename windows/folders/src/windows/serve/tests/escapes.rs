// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Every way out of a shared folder that Windows has, tried from inside.

use std::os::windows::fs::{OpenOptionsExt, symlink_dir, symlink_file};
use std::os::windows::io::AsRawHandle;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, GetShortPathNameW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::*;

/// A junction at `at` to the folder `to`, which every user may make.
fn junction(at: &Path, to: &Path) {
    let made = Command::new("cmd").args(["/d", "/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
}

/// Makes the new file at `at` a link as WSL makes them, for which no privilege is needed, unlike for Windows' own.
fn linux_link(at: &Path, to: &str) {
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_LX_SYMLINK: u32 = 0xA000_001D;
    let mut data = Vec::new();
    data.extend(IO_REPARSE_TAG_LX_SYMLINK.to_le_bytes());
    data.extend((to.len() as u16 + 4).to_le_bytes());
    data.extend([0, 0, 2, 0, 0, 0]);
    data.extend(to.bytes());
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(at)
        .unwrap();
    let mut returned = 0;
    // SAFETY: the file is open, the data is as long as said, and nothing is asked back.
    let set = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            data.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    assert!(set != 0, "{}", io::Error::last_os_error());
}

/// Makes the links that this process's user may make, and gives their names.
fn links(shared: &Shared) -> Vec<&'static str> {
    let at = |name: &str| shared.inside.join(name);
    junction(&at("junction"), &shared.outside);
    junction(&at("to itself"), &shared.inside);
    linux_link(&at("of linux"), "../outside/secret");
    let mut names = vec!["junction", "to itself", "of linux"];
    let windows_own = [
        ("file link", symlink_file(shared.outside.join("secret"), at("file link"))),
        ("relative link", symlink_file(r"..\outside\secret", at("relative link"))),
        ("folder link", symlink_dir(&shared.outside, at("folder link"))),
    ];
    for (name, made) in windows_own {
        match made {
            Ok(()) => names.push(name),
            Err(error) if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) => {
                println!("without the {name}, which this user may not make");
            }
            Err(error) => panic!("{name}: {error}"),
        }
    }
    names
}

/// A junction is a folder to Windows, and it may say that first.
fn refused<T: std::fmt::Debug>(result: guesthouse_p9::Result<T>, name: &str) {
    let refused = errno(result);
    assert!([Errno::EACCES, Errno::EISDIR].contains(&refused), "{name}: {refused}");
}

#[test]
fn no_link_leads_anywhere() {
    let shared = Shared::new();
    let names = links(&shared);
    let mut guest = shared.mounted("shared");
    for name in names {
        // It's there, as a link.
        let fid = walked(&mut guest, name).unwrap();
        let seen = guest.getattr(fid, getattr::ALL).unwrap();
        assert_eq!((seen.qid.ty, seen.mode & mode::S_IFMT), (Qid::SYMLINK, mode::S_IFLNK), "{name}");
        assert!(listed(&mut guest, "").unwrap().contains(&(name.to_owned(), dt::LNK)), "{name}");
        // Nothing opens it, changes it, or goes through it.
        for flags in [open::O_RDONLY, open::O_RDWR, open::O_WRONLY | open::O_TRUNC, open::O_DIRECTORY] {
            assert_eq!(errno(guest.lopen(fid, flags)), Errno::EACCES, "{name}");
        }
        let all = SetAttr { valid: setattr::MODE | setattr::MTIME, mode: 0o444, ..SetAttr::default() };
        assert_eq!(errno(guest.setattr(fid, &all)), Errno::EACCES, "{name}");
        let size = SetAttr { valid: setattr::SIZE, ..SetAttr::default() };
        refused(guest.setattr(fid, &size), name);
        let next = guest.new_fid();
        assert_eq!(errno(guest.walk(fid, next, &["secret"])), Errno::EACCES, "{name}");
        assert_eq!(guest.walk(0, next, &[name, "secret"]).unwrap().len(), 1, "{name}");
        assert_eq!(errno(guest.getattr(next, getattr::BASIC)), errno::EBADF, "it isn't made then");
        assert_eq!(errno(guest.lcreate(fid, "new", open::O_WRONLY, 0o644, 0)), Errno::EACCES, "{name}");
        assert_eq!(errno(guest.mkdir(fid, "new", 0o755, 0)), Errno::EACCES, "{name}");
        assert_eq!(errno(guest.unlinkat(fid, "secret", 0)), Errno::EACCES, "{name}");
        assert_eq!(errno(guest.renameat(fid, "secret", 0, "mine")), Errno::EACCES, "{name}");
        let over = walked(&mut guest, "").unwrap();
        refused(guest.lcreate(over, name, open::O_WRONLY | open::O_TRUNC, 0o644, 0), name);
        write(&mut guest, "", "own", "x").unwrap();
        assert_eq!(errno(guest.renameat(0, "own", fid, "new")), Errno::EACCES, "{name}");
        // The link itself is the guest's to rename, to replace and to remove.
        guest.renameat(0, name, 0, "renamed").unwrap();
        guest.renameat(0, "own", 0, "renamed").unwrap();
        assert_eq!(read(&mut guest, "renamed").unwrap(), "x");
        guest.unlinkat(0, "renamed", 0).unwrap();
        shared.outside_is_as_it_was();
    }
    junction(&shared.inside.join("again"), &shared.outside);
    guest.unlinkat(0, "again", 0).unwrap();
    shared.outside_is_as_it_was();
    assert_eq!(fs::read_dir(&shared.inside).unwrap().count(), 0);
}

/// Each name, in each place where a guest can give one.
fn refused_everywhere(guest: &mut Guest, name: &str) {
    let next = guest.new_fid();
    assert_eq!(errno(guest.walk(0, next, &[name])), Errno::ENOENT, "{name:?}");
    assert_eq!(guest.walk(0, next, &["d", name]).unwrap().len(), 1, "{name:?}");
    let fid = walked(guest, "").unwrap();
    assert_eq!(errno(guest.lcreate(fid, name, open::O_RDWR, 0o644, 0)), Errno::EINVAL, "{name:?}");
    assert_eq!(errno(guest.mkdir(0, name, 0o755, 0)), Errno::EINVAL, "{name:?}");
    assert_eq!(errno(guest.unlinkat(0, name, 0)), Errno::EINVAL, "{name:?}");
    assert_eq!(errno(guest.unlinkat(0, name, AT_REMOVEDIR)), Errno::EINVAL, "{name:?}");
    assert_eq!(errno(guest.renameat(0, name, 0, "x")), Errno::EINVAL, "{name:?}");
    assert_eq!(errno(guest.renameat(0, "f", 0, name)), Errno::EINVAL, "{name:?}");
    guest.clunk(fid).unwrap();
}

#[test]
fn no_name_leads_up_or_out() {
    let shared = Shared::new();
    fs::create_dir(shared.inside.join("d")).unwrap();
    fs::write(shared.inside.join("f"), "f").unwrap();
    let whole = shared.outside.join("secret").display().to_string();
    let mut guest = shared.mounted("shared");
    for name in [
        "..",
        ".",
        "",
        r"..\outside",
        "../outside",
        r"d\..\..\outside",
        "/",
        r"\",
        r"\??\C:\Windows",
        r"\\?\C:\",
        "C:",
        &whole,
        "d/",
        r"d\f",
    ] {
        refused_everywhere(&mut guest, name);
    }
    // From a folder further down too, where it would only lead to the shared one.
    let next = guest.new_fid();
    assert_eq!(guest.walk(0, next, &["d", "..", "..", "outside", "secret"]).unwrap().len(), 1);
    shared.outside_is_as_it_was();
    assert_eq!(listed(&mut guest, "").unwrap().len(), 4);
}

#[test]
fn no_device_is_opened_by_its_name() {
    let shared = Shared::new();
    fs::create_dir(shared.inside.join("d")).unwrap();
    fs::write(shared.inside.join("f"), "f").unwrap();
    let mut guest = shared.mounted("shared");
    for name in ["CON", "nul", "NUL.txt", "com1", "LPT1", "aux", "prn.log", "CONIN$", "COM²", "nul .x"] {
        refused_everywhere(&mut guest, name);
    }
    assert_eq!(listed(&mut guest, "").unwrap().len(), 4);
}

#[test]
fn no_alternate_stream_is_there() {
    let shared = Shared::new();
    fs::create_dir(shared.inside.join("d")).unwrap();
    fs::write(shared.inside.join("f"), "f").unwrap();
    let hidden = format!("{}:hidden", shared.inside.join("f").display());
    fs::write(&hidden, "hidden").unwrap();
    let mut guest = shared.mounted("shared");
    for name in
        ["f:hidden", "f:hidden:$DATA", "f::$DATA", "d::$INDEX_ALLOCATION", "d:$I30:$INDEX_ALLOCATION", ":new"]
    {
        refused_everywhere(&mut guest, name);
    }
    let names = listed(&mut guest, "").unwrap();
    assert!(names.iter().all(|(name, _)| !name.contains(':')), "{names:?}");
    assert_eq!(read(&mut guest, "f").unwrap(), "f");
    assert_eq!(fs::read_to_string(&hidden).unwrap(), "hidden");
}

/// The short name that Windows gave the file at `path`, if this volume has such names.
fn short_name(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut short = [0u16; 1024];
    // SAFETY: the path ends in a zero, and the buffer is as long as said.
    let length = unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), short.len() as u32) } as usize;
    let short = String::from_utf16(&short[..length]).unwrap();
    let name = short.rsplit('\\').next().unwrap();
    (length != 0 && !path.ends_with(name)).then(|| name.to_owned())
}

#[test]
fn a_file_goes_by_its_own_name_and_not_by_the_short_one() {
    let shared = Shared::new();
    let long = "A long name.document";
    fs::write(shared.inside.join(long), "long").unwrap();
    fs::create_dir(shared.inside.join("A long folder's name")).unwrap();
    fs::write(shared.inside.join("A long folder's name").join("f"), "f").unwrap();
    let mut guest = shared.mounted("shared");
    let short = [long, "A long folder's name"].map(|name| short_name(&shared.inside.join(name)));
    let [Some(short), Some(folder)] = short else {
        println!("this volume has no short names, so there are none to try");
        return;
    };
    let next = guest.new_fid();
    for name in [&short, &short.to_lowercase(), &folder] {
        println!("{name}");
        assert_eq!(errno(guest.walk(0, next, &[name])), Errno::ENOENT, "{name}");
        assert_eq!(errno(guest.unlinkat(0, name, 0)), Errno::ENOENT, "{name}");
        assert_eq!(errno(guest.renameat(0, name, 0, "x")), Errno::ENOENT, "{name}");
        // Nor is what has it taken for the file that the guest wants to make or to replace.
        write(&mut guest, "", "own", "x").unwrap();
        assert_eq!(errno(guest.renameat(0, "own", 0, name)), Errno::EEXIST, "{name}");
        let fid = walked(&mut guest, "").unwrap();
        let made = errno(guest.lcreate(fid, name, open::O_WRONLY | open::O_TRUNC, 0o644, 0));
        assert!([Errno::ENOENT, Errno::EISDIR].contains(&made), "{name}: {made}");
    }
    assert_eq!(errno(guest.walk(0, next, &[&folder, "f"])), Errno::ENOENT);
    assert_eq!(read(&mut guest, long).unwrap(), "long");
    // One that looks like a short name and is the file's own is as good as any.
    write(&mut guest, "", "OWN~1.TXT", "own").unwrap();
    assert_eq!(read(&mut guest, "own~1.txt").unwrap(), "own");
}

#[test]
fn a_folder_that_was_swapped_for_a_link_leads_nowhere() {
    let shared = Shared::new();
    let folder = shared.inside.join("d");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("secret"), "the guest's").unwrap();
    let mut guest = shared.mounted("shared");
    let [d, file, list] = ["d", "d/secret", "d"].map(|path| walked(&mut guest, path).unwrap());
    guest.lopen(list, open::O_DIRECTORY).unwrap();

    fs::rename(&folder, shared.inside.join("before")).unwrap();
    junction(&folder, &shared.outside);
    assert_eq!(errno(guest.lopen(file, open::O_RDONLY)), Errno::EACCES);
    assert_eq!(errno(guest.lopen(file, open::O_WRONLY | open::O_TRUNC)), Errno::EACCES);
    assert_eq!(errno(guest.getattr(file, getattr::BASIC)), Errno::EACCES);
    assert_eq!(errno(guest.readdir(list, 0, 4096)), Errno::ENOTDIR);
    assert_eq!(errno(guest.mkdir(d, "new", 0o755, 0)), Errno::EACCES);
    assert_eq!(errno(guest.unlinkat(d, "secret", 0)), Errno::EACCES);
    assert_eq!(errno(guest.renameat(d, "secret", 0, "mine")), Errno::EACCES);
    assert_eq!(errno(guest.renameat(0, "before", d, "new")), Errno::EACCES);
    assert_eq!(errno(guest.lcreate(d, "new", open::O_WRONLY, 0o644, 0)), Errno::EACCES);
    shared.outside_is_as_it_was();
}

/// One that was moved out isn't the guest's any more, even if the guest has it.
#[test]
fn a_folder_that_was_moved_out_is_gone() {
    let shared = Shared::new();
    let folder = shared.inside.join("d");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("f"), "f").unwrap();
    let mut guest = shared.mounted("shared");
    let [d, file, list] = ["d", "d/f", "d"].map(|path| walked(&mut guest, path).unwrap());
    guest.lopen(list, open::O_DIRECTORY).unwrap();
    let away = shared.inside.parent().unwrap().join("away");
    fs::rename(&folder, &away).unwrap();
    assert_eq!(errno(guest.lopen(file, open::O_RDONLY)), Errno::ENOENT);
    assert_eq!(errno(guest.readdir(list, 0, 4096)), Errno::ENOENT);
    assert_eq!(errno(guest.mkdir(d, "new", 0o755, 0)), Errno::ENOENT);
    assert_eq!(errno(guest.lcreate(d, "new", open::O_WRONLY, 0o644, 0)), Errno::ENOENT);
    assert_eq!(fs::read_dir(&away).unwrap().count(), 1);
}

/// Somebody on this PC swaps the folder for a link and back, as fast as they can, while the guest uses it.
#[test]
fn a_folder_that_is_being_swapped_never_leads_out() {
    let shared = Shared::new();
    let [folder, link, aside] = ["d", "link", "aside"].map(|name| shared.inside.join(name));
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("secret"), "the guest's").unwrap();
    junction(&link, &shared.outside);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let swaps = scope.spawn(|| {
            let mut swaps = 0;
            // One that has the folder open at that moment makes a rename fail, and then it's tried again.
            let rename = |from: &Path, to: &Path| {
                while fs::rename(from, to).is_err() {
                    std::thread::yield_now();
                }
            };
            while !stop.load(Ordering::Relaxed) {
                rename(&folder, &aside);
                rename(&link, &folder);
                rename(&folder, &link);
                rename(&aside, &folder);
                swaps += 1;
            }
            swaps
        });
        let mut guest = shared.mounted("shared");
        let (mut read_it, mut refused, mut made) = (0, 0, 0);
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            match read(&mut guest, "d/secret") {
                Ok(text) => {
                    assert_eq!(text, "the guest's");
                    read_it += 1;
                }
                Err(Error::Remote(_)) => refused += 1,
                Err(error) => panic!("{error}"),
            }
            let name = format!("n{made}");
            if write(&mut guest, "d", &name, "x").is_ok() {
                made += 1;
            }
            // Its fids are left behind where it's refused, so it starts over before there are too many.
            if refused % 1000 == 999 {
                guest = shared.mounted("shared");
            }
        }
        stop.store(true, Ordering::Relaxed);
        let swaps = swaps.join().unwrap();
        println!("{swaps} swaps, {read_it} times read, {refused} times refused, {made} files made");
        assert!(swaps > 0 && read_it > 0 && refused > 0 && made > 0);
    });
    shared.outside_is_as_it_was();
}

/// The shared folder and those that it is in stay where they are for as long as it's shared.
#[test]
fn the_shared_folder_itself_cannot_be_swapped() {
    let shared = Shared::new();
    let above = shared.inside.parent().unwrap();
    assert!(fs::rename(&shared.inside, above.join("other")).is_err());
    assert!(fs::remove_dir(&shared.inside).is_err());
    assert!(fs::rename(above, above.with_extension("other")).is_err());
    let link = shared.inside.join("link");
    junction(&link, &shared.outside);
    assert!(open_folder(&link).is_err(), "nor is it a link");
}
