//! The case for the jail of a machine's helper: it gets the file it was handed and no other, and no more
//! handles than it was given.

use crate::windows_attempts::groups;
use guesthouse_jail::windows::{Handles, Jail, applied};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process;
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Security::TokenCapabilities;

/// The first argument that makes the program the jailed side.
pub const INSIDE: &str = "--helps-a-machine";

pub fn main() {
    let folder = std::env::temp_dir().join(format!("gh-helper-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    let path = |name: &str| folder.join(name);
    let alone = |name: &str| {
        fs::write(path(name), "before").unwrap();
        OpenOptions::new().read(true).write(true).share_mode(0).open(path(name)).unwrap()
    };
    let (given, not_given) = (alone("given"), alone("not given"));
    // As another thread might have made one for a program of its own.
    // SAFETY: the file is open.
    let set =
        unsafe { SetHandleInformation(not_given.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    assert_ne!(set, 0);

    let (wait, mut go) = io::pipe().unwrap();
    let (mut said, output) = io::pipe().unwrap();
    let handles = Handles {
        stdin: Some(wait.into()),
        stdout: Some(output.try_clone().unwrap().into()),
        stderr: Some(output.into()),
    };
    let number = (given.as_raw_handle() as usize).to_string();
    let arguments = [OsStr::new(INSIDE), OsStr::new(&number), folder.as_os_str()];
    let jailed = Jail::for_helper("jail-test", 7)
        .spawn_with(&std::env::current_exe().unwrap(), &arguments, handles, vec![given.into()])
        .unwrap();
    // The one has it now, and the other nobody.
    let held = OpenOptions::new().read(true).open(path("given")).is_err();
    drop(not_given);
    let left_alone = OpenOptions::new().write(true).share_mode(0).open(path("not given")).is_ok();
    go.write_all(b"go").unwrap();
    drop(go);
    let mut heard = String::new();
    said.read_to_string(&mut heard).unwrap();
    let code = jailed.wait().unwrap();
    let after = fs::read(path("given")).unwrap();
    let _ = fs::remove_dir_all(&folder);

    let passed = code == 0 && held && left_alone && after == b"after!";
    println!("windows helper ... {}", if passed { "ok" } else { "FAILED" });
    assert!(passed, "{code}, {held}, {left_alone}, {after:?}, and it said:\n{heard}");
}

pub fn inside(arguments: &[String]) {
    assert!(applied().whole(), "{:?}", applied());
    assert!(groups(TokenCapabilities).is_empty(), "not one capability");
    assert_eq!(io::read_to_string(io::stdin()).unwrap(), "go");
    let number: usize = arguments[0].parse().unwrap();
    // SAFETY: whoever started this gave it the handle.
    let mut file = File::from(unsafe { OwnedHandle::from_raw_handle(number as _) });
    let mut before = String::new();
    file.read_to_string(&mut before).unwrap();
    assert_eq!(before, "before");
    io::Seek::rewind(&mut file).unwrap();
    file.write_all(b"after!").unwrap();
    file.sync_all().unwrap();
    let by_name = File::open(std::path::Path::new(&arguments[1]).join("not given"));
    assert_eq!(by_name.unwrap_err().kind(), ErrorKind::PermissionDenied);
}
