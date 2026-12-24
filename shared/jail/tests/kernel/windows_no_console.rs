//! A starter without a console, as a service is: Windows gives it no standard handles, and what the standard library
//! has for one is an empty handle, whose copy is empty too. A program that would get such a one starts without it.

use guesthouse_jail::windows::{Handles, Jail, own_stderr, start_unjailed};
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, SetStdHandle};

/// The first argument of the program that is started.
pub const INSIDE: &str = "--without-errors";
const SAID: &str = "its output is there";

pub fn main() {
    // SAFETY: no memory is passed.
    let usual = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    for none in [null_mut(), INVALID_HANDLE_VALUE] {
        for jailed in [true, false] {
            set_stderr(none);
            let own = own_stderr();
            let copy = io::stderr().as_handle().try_clone_to_owned().ok();
            set_stderr(usual);
            assert!(own.is_none(), "an empty handle isn't one to write to");
            start(copy, jailed);
            // SAFETY: nobody else has it, as there is nothing behind it.
            start(Some(unsafe { OwnedHandle::from_raw_handle(none) }), jailed);
        }
    }
    println!("windows jail from a program without a console ... ok");
}

fn set_stderr(handle: HANDLE) {
    // SAFETY: no memory is passed, and nothing else in this program runs meanwhile.
    assert_ne!(unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) }, 0);
}

fn start(stderr: Option<OwnedHandle>, jailed: bool) {
    let (mut output, stdout) = io::pipe().unwrap();
    let handles = Handles { stdin: None, stdout: Some(stdout.into()), stderr };
    let (program, arguments) = (std::env::current_exe().unwrap(), [OsStr::new(INSIDE)]);
    let mut said = String::new();
    if jailed {
        let id = u128::from(std::process::id()) << 64;
        let program = Jail::for_helper("tpm", id).spawn(&program, &arguments, handles).unwrap();
        output.read_to_string(&mut said).unwrap();
        assert_eq!(program.wait().unwrap(), 0);
    } else {
        start_unjailed(&program, &arguments, handles).unwrap();
        output.read_to_string(&mut said).unwrap();
    }
    assert_eq!(said.trim(), SAID, "jailed: {jailed}");
}

/// The program that is started. In a jail the use of a bad handle would end it.
pub fn inside() {
    eprintln!("nobody reads this");
    println!("{SAID}");
}
