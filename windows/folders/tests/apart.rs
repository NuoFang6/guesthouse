// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The programs themselves, started as the service starts them, with this process in the place of the VMM.
#![cfg(windows)]

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null_mut, slice_from_raw_parts};
use std::time::{Duration, Instant};

use guesthouse_folders::link::{self, Kind};
use guesthouse_folders::windows::Ends;
use guesthouse_folders::windows::start::{Programs, Started, open_folder, start};
use guesthouse_folders::windows::tree::Folder;
use guesthouse_jail::windows::{Jailed, User};
use guesthouse_p9::{Client, getattr, open};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetFileSecurityW, ImpersonateLoggedOnUser, SetFileSecurityW, TOKEN_DUPLICATE,
    TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{
    GetProcessMitigationPolicy, OpenProcess, OpenProcessToken, PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE,
    PROCESS_VM_WRITE, ProcessChildProcessPolicy, ProcessDynamicCodePolicy, ProcessSignaturePolicy,
    ProcessSystemCallDisablePolicy,
};

const PROGRAM: &str = env!("CARGO_BIN_EXE_guesthouse-folders");
/// Any that no machine of this PC has.
const MACHINE: u128 = 0x7e57_f01d_e200;

/// A guest's connection, through the pipes as the VMM has them.
struct Connection {
    ends: Ends,
    number: u32,
    come: Vec<u8>,
}

impl Write for Connection {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let part = &data[..data.len().min(link::MOST)];
        link::write(&self.ends.to, Kind::Data, self.number, part).map(|()| part.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Connection {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        while self.come.is_empty() {
            let mut data = Vec::new();
            let frame = link::read(&self.ends.from, &mut data)?.ok_or(io::ErrorKind::UnexpectedEof)?;
            assert_eq!((frame.kind, frame.connection), (Kind::Data, self.number));
            self.come = data;
        }
        let count = into.len().min(self.come.len());
        into[..count].copy_from_slice(&self.come[..count]);
        self.come.drain(..count);
        Ok(count)
    }
}

fn connect(ends: Ends, number: u32) -> Client<Connection> {
    link::write(&ends.to, Kind::Open, number, &[]).unwrap();
    let mut guest = Client::new(Connection { ends, number, come: Vec::new() });
    guest.version(65536).unwrap();
    guest
}

fn started(folders: &[(&str, &Path, bool)]) -> Started {
    let open = |&(name, path, read_only): &(&str, &Path, bool)| Folder {
        name: name.to_owned(),
        read_only,
        root: open_folder(path).unwrap(),
    };
    start(Path::new(PROGRAM), User::Own, MACHINE, folders.iter().map(open).collect()).unwrap()
}

fn ends_soon(process: &Jailed) -> u32 {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if let Some(code) = process.try_wait().unwrap() {
            return code;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("it goes on");
}

#[test]
fn it_serves_several_folders_at_once_and_ends_with_the_vmm() {
    let folder = tempfile::tempdir().unwrap();
    let [first, second] = ["first", "second"].map(|name| folder.path().join(name));
    for path in [&first, &second] {
        fs::create_dir(path).unwrap();
        fs::write(path.join("f"), path.file_name().unwrap().to_str().unwrap()).unwrap();
    }
    let mut started = started(&[("shared", &first, false), ("shared2", &second, true)]);
    assert_eq!(started.ends.len(), 4);

    let mut guests: Vec<_> =
        started.ends.drain(..2).zip(1..).map(|(ends, number)| connect(ends, number)).collect();
    for (guest, name) in guests.iter_mut().zip(["shared", "shared2"]) {
        guest.attach(0, name, "nobody", 0).unwrap();
        guest.walk(0, 1, &["f"]).unwrap();
        guest.lopen(1, open::O_RDONLY).unwrap();
    }
    assert_eq!(guests[1].read(1, 0, 99).unwrap(), b"second");
    assert_eq!(guests[0].read(1, 0, 99).unwrap(), b"first");
    guests[0].lcreate(0, "new", open::O_WRONLY, 0o644, 0).unwrap();
    assert_eq!(guests[0].write(0, 0, b"from a guest").unwrap(), 12);
    assert_eq!(
        guests[1].lcreate(0, "new", open::O_WRONLY, 0o644, 0).unwrap_err().errno().map(|e| format!("{e:?}")),
        Some("ReadOnly".into())
    );
    assert_eq!(fs::read(first.join("new")).unwrap(), b"from a guest");
    assert!(!second.join("new").exists());

    // The user can still work in it, but not put another in its place.
    fs::write(first.join("mine"), "x").unwrap();
    assert!(fs::rename(&first, folder.path().join("third")).is_err());

    drop(guests);
    let Programs { server, opener } = &started.programs;
    assert_eq!([server, opener].map(|one| one.try_wait().unwrap()), [None; 2], "two may still come");
    started.ends.clear();
    assert_eq!([server, opener].map(ends_soon), [0; 2]);
    let mut said = String::new();
    started.log.read_to_string(&mut said).unwrap();
    assert_eq!(said, "");
    fs::rename(&first, folder.path().join("third")).unwrap();
}

/// What the server does in its container by handles alone, where Windows forbids more than it does outside.
#[test]
fn files_are_made_emptied_and_grown_through_the_container() {
    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("old"), "longer than what comes").unwrap();
    let mut started = started(&[("shared", folder.path(), false)]);
    let mut guest = connect(started.ends.remove(0), 1);
    guest.attach(0, "shared", "nobody", 0).unwrap();
    for (fid, name, far) in [(1, "old", 0), (2, "new", 64 << 20)] {
        guest.walk(0, fid, &[]).unwrap();
        guest.lcreate(fid, name, open::O_RDWR | open::O_TRUNC, 0o644, 0).unwrap();
        assert_eq!(guest.write(fid, far, b"short").unwrap(), 5);
        guest.fsync(fid).unwrap();
        let seen = guest.getattr(fid, getattr::ALL).unwrap();
        assert_eq!(seen.size, far + 5);
        assert_eq!(guest.read(fid, far, 9).unwrap(), b"short");
    }
    assert_eq!(fs::read(folder.path().join("old")).unwrap(), b"short");
    guest.walk(0, 3, &[]).unwrap();
    guest.lopen(3, open::O_DIRECTORY).unwrap();
    assert_eq!(guest.readdir(3, 0, 4096).unwrap().len(), 4);
    assert!(guest.statfs(0).unwrap().blocks > 0);
    guest.renameat(0, "old", 0, "older").unwrap();
    guest.unlinkat(0, "new", 0).unwrap();
    assert!(folder.path().join("older").exists() && !folder.path().join("new").exists());
}

/// Who may open what is at `path`, in Windows' own words.
fn access_list(path: &Path) -> String {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = [0u64; 512];
    let (mut needed, mut text, mut length) = (0, null_mut(), 0);
    // SAFETY: the path ends in a zero, the buffer is as long as said, there are places for the answers, and the text
    // is of that length and freed as Windows says.
    unsafe {
        let place = descriptor.as_mut_ptr().cast();
        let size = size_of_val(&descriptor) as u32;
        assert!(GetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, place, size, &mut needed) != 0);
        let which = DACL_SECURITY_INFORMATION;
        let (into, long) = (&mut text, &mut length);
        let said =
            ConvertSecurityDescriptorToStringSecurityDescriptorW(place, SDDL_REVISION_1, which, into, long);
        assert!(said != 0, "{}", io::Error::last_os_error());
        let words = String::from_utf16_lossy(&*slice_from_raw_parts(text, length as usize));
        LocalFree(text.cast());
        words.trim_end_matches('\0').to_owned()
    }
}

/// Gives what is at `path` this list in place of the one that it has, whatever that says.
fn give_list(path: &Path, list: &str) {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let list: Vec<u16> = list.encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: both texts end in a zero, there is a place for the descriptor, and it's freed as Windows says.
    unsafe {
        let (into, text) = (&mut descriptor, list.as_ptr());
        let made =
            ConvertStringSecurityDescriptorToSecurityDescriptorW(text, SDDL_REVISION_1, into, null_mut());
        assert!(made != 0, "{}", io::Error::last_os_error());
        let given = SetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, descriptor);
        assert!(given != 0, "{}", io::Error::last_os_error());
        LocalFree(descriptor);
    }
}

fn run(program: &str, arguments: &[&OsStr]) -> String {
    let program = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32").join(program);
    let done = std::process::Command::new(program).args(arguments).output().unwrap();
    assert!(done.status.success(), "{done:?}");
    String::from_utf8_lossy(&done.stdout).into_owned()
}

/// The opener's own things are for whoever started it, and what it makes in the folder isn't one of them.
#[test]
fn what_a_guest_makes_is_the_users_as_if_the_user_had_made_it() {
    let folder = tempfile::tempdir().unwrap();
    // The user by number, as an administrator's files may be the group's, which the opener isn't in.
    let user = run("whoami.exe", &["/user", "/fo", "csv", "/nh"].map(OsStr::new));
    let user = user.trim().trim_matches('"').rsplit('"').next().unwrap();
    let mut lists = Vec::new();
    for name in ["as it's made", "marked", "hands nothing down"] {
        let path = &folder.path().join(name);
        fs::create_dir(path).unwrap();
        match name {
            // With each entry marked as one from the folder that it is in, as in a user's own folders.
            "marked" => drop(run("icacls.exe", &[path.as_os_str(), "/inheritance:e".as_ref()])),
            // For the user alone, and for this folder alone, wherever it is.
            "hands nothing down" => {
                give_list(path, &format!("D:P(A;;FA;;;{user})"));
                let has = access_list(path);
                assert!(has.starts_with("D:P(A;;FA;;;") && has.matches('(').count() == 1, "{has}");
            }
            _ => {}
        }
        fs::write(path.join("the user's"), "").unwrap();
        fs::create_dir(path.join("the user's too")).unwrap();
        let mut started = started(&[("shared", path, false)]);
        let mut guest = connect(started.ends.remove(0), 1);
        guest.attach(0, "shared", "nobody", 0).unwrap();
        guest.mkdir(0, "made too", 0o755, 0).unwrap();
        guest.lcreate(0, "made", open::O_WRONLY, 0o644, 0).unwrap();
        for (users, made) in [("the user's", "made"), ("the user's too", "made too")] {
            let [users, made] = [users, made].map(|name| access_list(&path.join(name)));
            assert_eq!(made, users, "{name}");
            lists.push(users);
        }
    }
    let [_, _, marked, _, nothing, _] = &lists[..] else { panic!("{lists:?}") };
    assert!(marked.contains(";ID;") && !nothing.contains(";ID;"), "{lists:?}");
}

#[test]
fn neither_can_do_much_else() {
    let folder = tempfile::tempdir().unwrap();
    let started = started(&[("shared", folder.path(), false)]);
    let flags = |process: &Jailed, policies: [i32; 3]| {
        policies.map(|policy| {
            let mut flags = 0u32;
            // SAFETY: the process is open, and each of these policies is one 32-bit word of flags.
            let read = unsafe {
                let process = process.as_handle().as_raw_handle();
                GetProcessMitigationPolicy(process, policy, (&raw mut flags).cast(), size_of::<u32>())
            };
            assert!(read != 0 && flags & 1 != 0, "{policy}: {flags:#b}");
            flags
        })
    };
    let Programs { server, opener } = &started.programs;
    // To the first Windows adds others by itself, not in a container alone.
    let both = [ProcessSystemCallDisablePolicy, ProcessDynamicCodePolicy, ProcessChildProcessPolicy];
    let has = flags(server, both);
    assert_eq!(has, flags(opener, both));
    // `DisallowFsctlSystemCalls`.
    assert!(has[0] & 4 != 0, "{has:?}");
    flags(opener, [ProcessSignaturePolicy; 3]);
}

/// Runs `does` with the rights of `process`, as far as Windows looks at those of a thread.
fn with_the_rights_of<T: Send>(process: &Jailed, does: impl FnOnce() -> T + Send) -> T {
    let mut token = null_mut();
    // SAFETY: the process is open, and there is a place for the token.
    let opened = unsafe {
        OpenProcessToken(process.as_handle().as_raw_handle(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut token)
    };
    assert!(opened != 0, "{}", io::Error::last_os_error());
    // SAFETY: a new handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let as_it = || {
        // SAFETY: the token is open. Only this thread has its rights, and it ends with this.
        assert!(unsafe { ImpersonateLoggedOnUser(token.as_raw_handle()) } != 0);
        does()
    };
    std::thread::scope(|scope| scope.spawn(as_it).join().unwrap())
}

/// The server is what a guest may take over. It can open neither the user's files, those that are shared among them,
/// nor any of the user's other programs, such as this one.
#[test]
fn the_server_has_nothing_of_the_users() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("f");
    fs::write(&file, "the user's").unwrap();
    let started = started(&[("shared", folder.path(), false)]);
    let this = std::process::id();
    // What Windows says to each, or nothing where it lets them.
    let tries = || {
        let program = |rights: u32| {
            // SAFETY: this passes no memory.
            let process = unsafe { OpenProcess(rights, 0, this) };
            if process.is_null() {
                return io::Error::last_os_error().raw_os_error();
            }
            // SAFETY: a new handle that nothing else owns.
            drop(unsafe { OwnedHandle::from_raw_handle(process) });
            None
        };
        let [write, copy, thread] =
            [PROCESS_VM_WRITE, PROCESS_DUP_HANDLE, PROCESS_CREATE_THREAD].map(program);
        let refused = |done: io::Result<()>| done.err().and_then(|error| error.raw_os_error());
        let read = refused(fs::read(&file).map(drop));
        [read, refused(fs::write(folder.path().join("new"), "x")), write, copy, thread]
    };
    assert_eq!(tries(), [None; 5], "this process can");
    fs::remove_file(folder.path().join("new")).unwrap();
    let denied = Some(ERROR_ACCESS_DENIED as i32);
    assert_eq!(with_the_rights_of(&started.programs.server, tries), [denied; 5]);
    // The opener is there for the user's files.
    assert_eq!(with_the_rights_of(&started.programs.opener, tries)[..2], [None; 2]);
}

#[test]
fn it_ends_with_a_word_where_it_has_nothing_to_do() {
    let told = |arguments: &[&str]| {
        let ended = std::process::Command::new(PROGRAM).args(arguments).output().unwrap();
        assert!(!ended.status.success());
        String::from_utf8(ended.stderr).unwrap()
    };
    assert!(told(&[]).contains("nothing to serve"));
    assert!(told(&["--pipes", "from=4"]).contains("to is missing"));
    assert!(told(&["--folder", "shared:rx:handle=4"]).contains("is no folder"));
    assert!(told(&["--other", "x"]).contains("is no option"));
    assert!(told(&["--share"]).contains("is no option"));
    assert!(told(&["--share", "shared:ro"]).contains("nothing to serve"));
}
