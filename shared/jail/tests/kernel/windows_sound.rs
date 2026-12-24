//! The case for the jail of what plays a machine's sound: as whoever it runs, it has the capabilities that are
//! written down and nothing else of its user's.

use crate::windows_attempts::{capabilities, job};
use guesthouse_jail::windows::from_inside::limit_itself;
use guesthouse_jail::windows::{Handles, Jail, applied};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::net::TcpStream;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::process::{self, Command};
use std::ptr::null_mut;
use std::sync::Arc;
use windows_sys::Win32::Security::{TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY};
use windows_sys::Win32::System::JobObjects::{
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS, JobObjectBasicUIRestrictions,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// The first argument that makes the program the jailed side.
pub const INSIDE: &str = "--plays-a-machines-sound";

fn own_token() -> Arc<OwnedHandle> {
    let mut token = null_mut();
    let rights = TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY;
    // SAFETY: the pseudo-handle needs no closing, and the token is owned once it's known to be there.
    unsafe {
        assert_ne!(OpenProcessToken(GetCurrentProcess(), rights, &mut token), 0);
        Arc::new(OwnedHandle::from_raw_handle(token))
    }
}

pub fn main() {
    let folder = std::env::temp_dir().join(format!("gh-sound-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("theirs"), "theirs").unwrap();
    // As this process's own user, and as the one of a token, as a service starts it.
    for user in [None, Some(own_token())] {
        let (mut said, output) = io::pipe().unwrap();
        let handles = Handles { stderr: Some(output.into()), ..Handles::default() };
        let arguments = [OsStr::new(INSIDE), folder.as_os_str()];
        let program = std::env::current_exe().unwrap();
        let jailed = Jail::for_sound(7, user.clone()).spawn(&program, &arguments, handles).unwrap();
        let mut heard = String::new();
        said.read_to_string(&mut heard).unwrap();
        let code = jailed.wait().unwrap();
        println!("windows sound ... {}", if code == 0 { "ok" } else { "FAILED" });
        assert_eq!(code, 0, "with a token: {}, it said:\n{heard}", user.is_some());
    }
    let _ = fs::remove_dir_all(&folder);
}

#[allow(clippy::disallowed_methods)] // what it tries to start is itself
pub fn inside(arguments: &[String]) {
    let got = applied();
    assert!(got.contained() && got.no_dynamic_code && got.no_child_processes, "{got:?}");
    // COM and the registry.
    assert_eq!(capabilities().len(), 2, "{:?}", capabilities());

    let theirs = std::path::Path::new(&arguments[0]).join("theirs");
    let refused =
        |tried: io::Result<File>| assert_eq!(tried.unwrap_err().kind(), ErrorKind::PermissionDenied);
    refused(File::open(&theirs));
    refused(OpenOptions::new().write(true).open(&theirs));
    refused(File::create(theirs.with_file_name("new")));
    assert!(Command::new(std::env::current_exe().unwrap()).spawn().is_err(), "nothing can be started");
    // Windows' sockets don't start at all there, which std takes as a panic.
    std::panic::set_hook(Box::new(|_| {}));
    let connected = std::panic::catch_unwind(|| TcpStream::connect("127.0.0.1:445").is_ok());
    drop(std::panic::take_hook());
    assert!(!connected.unwrap_or(false), "there is no network");

    // Its starter's session may be another, and so may a job's be. The program does this by itself.
    limit_itself(64 << 20).unwrap();
    // SAFETY: the structure is the one of this class.
    let limits: JOBOBJECT_BASIC_UI_RESTRICTIONS = unsafe { job(JobObjectBasicUIRestrictions) };
    let least = JOB_OBJECT_UILIMIT_HANDLES
        | JOB_OBJECT_UILIMIT_READCLIPBOARD
        | JOB_OBJECT_UILIMIT_WRITECLIPBOARD
        | JOB_OBJECT_UILIMIT_GLOBALATOMS;
    assert_eq!(limits.UIRestrictionsClass & least, least, "it's kept from the user's windows and clipboard");
}
