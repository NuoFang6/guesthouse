// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The program itself, started as the service starts it, with this process in the place of the VMM.
#![cfg(windows)]

use std::fs;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::path::Path;
use std::time::{Duration, Instant};

use guesthouse_folders::link::{self, Kind};
use guesthouse_folders::windows::Ends;
use guesthouse_folders::windows::start::{Started, open_folder, start};
use guesthouse_folders::windows::tree::Folder;
use guesthouse_jail::windows::User;
use guesthouse_p9::{Client, open};
use windows_sys::Win32::System::Threading::{
    GetProcessMitigationPolicy, ProcessChildProcessPolicy, ProcessDynamicCodePolicy,
    ProcessSystemCallDisablePolicy,
};

const PROGRAM: &str = env!("CARGO_BIN_EXE_guesthouse-folders");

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
    start(Path::new(PROGRAM), User::Own, folders.iter().map(open).collect()).unwrap()
}

fn ends_soon(started: &Started) -> u32 {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if let Some(code) = started.process.try_wait().unwrap() {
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
    assert_eq!(started.process.try_wait().unwrap(), None, "two may still come");
    started.ends.clear();
    assert_eq!(ends_soon(&started), 0);
    let mut said = String::new();
    started.log.read_to_string(&mut said).unwrap();
    assert_eq!(said, "");
    fs::rename(&first, folder.path().join("third")).unwrap();
}

#[test]
fn it_can_do_little_else() {
    let folder = tempfile::tempdir().unwrap();
    let started = started(&[("shared", folder.path(), false)]);
    for policy in [ProcessSystemCallDisablePolicy, ProcessDynamicCodePolicy, ProcessChildProcessPolicy] {
        let mut flags = 0u32;
        // SAFETY: the process is open, and each of these policies is one 32-bit word of flags.
        let read = unsafe {
            let process = started.process.as_handle().as_raw_handle();
            GetProcessMitigationPolicy(process, policy, (&raw mut flags).cast(), size_of::<u32>())
        };
        assert!(read != 0 && flags & 1 != 0, "{policy}");
    }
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
}
