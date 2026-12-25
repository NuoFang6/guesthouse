// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the jail of a guest's program keeps out of its reach: other programs' processes and the screen. This test
//! program is one in the same jail, which tries, and the one that starts it, as only one in the starter's jail can
//! do that.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Read;
use std::os::windows::io::AsHandle;
use std::ptr::null_mut;

use guesthouse_jail::windows::{Handles, Jail, Jailed};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, TOKEN_APPCONTAINER_INFORMATION, TOKEN_QUERY, TokenAppContainerSid,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_ALL_ACCESS, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

use windows_sys::w;

use super::*;

/// With this argument the test program is the one that tries, and what it is to try comes after it: the number of
/// a process, or this.
const TAKEN_OVER: &str = "--guesthouse-taken-over";
/// With this one it starts that, as the program that comes after it.
const STARTS: &str = "--guesthouse-starts-the-one-taken-over";
const TEST: &str = "devices::gpupv_windows::tests::taken_over::one_that_was_taken_over";
const SCREEN: &str = "screen";
/// The rights to another process that it tries for.
const RIGHTS: [u32; 6] = [
    PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_DUP_HANDLE,
    PROCESS_VM_READ,
    PROCESS_VM_WRITE,
    PROCESS_TERMINATE,
    PROCESS_ALL_ACCESS,
];

#[test]
fn one_that_was_taken_over() {
    let given = |name| {
        let mut arguments = std::env::args().skip_while(move |argument| argument != name).skip(1);
        arguments.next().map(|first| (first, arguments.next()))
    };
    if let Some((id, what)) = given(STARTS) {
        println!();
        let own = |handle: std::io::Result<OwnedHandle>| Some(handle.unwrap());
        let handles = Handles {
            stdin: own(std::io::stdin().as_handle().try_clone_to_owned()),
            stdout: own(std::io::stdout().as_handle().try_clone_to_owned()),
            stderr: own(std::io::stderr().as_handle().try_clone_to_owned()),
        };
        let jailed =
            start(&Jail::for_gpu_program(id.parse().unwrap()), &[TAKEN_OVER, &what.unwrap()], handles);
        std::process::exit(jailed.wait().unwrap() as i32);
    }
    if let Some((what, _)) = given(TAKEN_OVER) {
        println!();
        if what == SCREEN {
            try_for_the_screen()
        } else {
            try_for_process(what.parse().unwrap())
        }
        println!("tried all");
        std::process::exit(0);
    }
}

fn start(jail: &Jail, arguments: &[&str], handles: Handles) -> Jailed {
    let arguments = [&["--exact", TEST, "--nocapture", "--test-threads=1", "--"], arguments].concat();
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    jail.spawn(&std::env::current_exe().unwrap(), &arguments, handles).unwrap()
}

/// Has the program `id` of this machine try it.
fn try_as(machine: u128, id: u32, what: &str) {
    let (mut from, output) = std::io::pipe().unwrap();
    let (input, _to) = std::io::pipe().unwrap();
    let handles = Handles {
        stdin: Some(input.into()),
        stderr: Some(output.try_clone().unwrap().into()),
        stdout: Some(output.into()),
    };
    let jail = Jail::for_gpu_starter(machine, 1).memory_limit(1 << 30);
    let jailed = start(&jail, &[STARTS, &id.to_string(), what], handles);
    let mut said = String::new();
    from.read_to_string(&mut said).unwrap();
    assert_eq!(jailed.wait().unwrap(), 0, "it said: {said}");
    assert!(said.contains("tried all"), "it said: {said}");
}

fn try_for_process(number: u32) {
    for rights in RIGHTS {
        // SAFETY: a plain call.
        let process = unsafe { OpenProcess(rights, 0, number) };
        let error = std::io::Error::last_os_error();
        assert!(process.is_null(), "the process opens with rights {rights:#x}");
        assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32), "{rights:#x}");
    }
}

/// Looks for the desktop that is shown. The jail's own test looks for more.
fn try_for_the_screen() {
    type OpenInputDesktop = unsafe extern "system" fn(u32, i32, u32) -> HANDLE;
    const DESKTOP_READOBJECTS: u32 = 1;
    // SAFETY: the names end in a zero, and by Windows' header the function has these arguments and this result.
    let desktop = unsafe {
        let user32 = LoadLibraryExW(w!("user32.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        assert!(!user32.is_null(), "it can make no win32k calls: {}", std::io::Error::last_os_error());
        let found = GetProcAddress(user32, c"OpenInputDesktop".as_ptr().cast()).unwrap();
        std::mem::transmute::<unsafe extern "system" fn() -> isize, OpenInputDesktop>(found)(
            0,
            0,
            DESKTOP_READOBJECTS,
        )
    };
    assert!(desktop.is_null(), "it opens the desktop that is shown");
}

/// The SID of the container that a process is in.
fn container_of(number: u32) -> Vec<u8> {
    let (mut token, mut size, mut found): (HANDLE, _, _) = (null_mut(), 0, [0u64; 32]);
    let (into, length) = (found.as_mut_ptr().cast(), size_of_val(&found) as u32);
    // SAFETY: the token and the size have their places, the buffer is as long as said and aligned for the answer,
    // the SID that the answer names is in it too, and what was opened is closed once.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, number);
        assert_ne!(OpenProcessToken(process, TOKEN_QUERY, &mut token), 0);
        assert_ne!(GetTokenInformation(token, TokenAppContainerSid, into, length, &mut size), 0);
        CloseHandle(token);
        CloseHandle(process);
        let sid = (*found.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer;
        assert!(!sid.is_null(), "it is in none");
        std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec()
    }
}

#[test]
fn a_program_gets_at_no_other_ones_process() {
    let (guest, another) = (Guest::new(Vendor::Amd), Guest::new(Vendor::Amd));
    let (one, two) = (guest.program(), guest.program());
    guest.device(one);
    guest.device(two);
    let anothers = another.program();
    another.device(anothers);
    // By the same number, but in another machine.
    assert_eq!(one, anothers);
    let first = guest.windows_number(one);
    let numbers = [first, guest.windows_number(two), another.windows_number(anothers)];
    let containers: BTreeSet<_> = numbers.map(container_of).into();
    assert_eq!(containers.len(), numbers.len(), "each has its own");

    // From the same machine and from another, and the starter and the VMM are out of reach too.
    let machine = |guest: &Guest| *guest.card.programs.common().starter.machine.get().unwrap();
    for number in [first, guest.starters_number(), std::process::id()] {
        try_as(machine(&guest), 1, &number.to_string());
        try_as(machine(&another), 1, &number.to_string());
    }
    guest.end(one);
    guest.end(two);
    another.end(anothers);
}

#[test]
fn a_program_sees_nothing_of_the_screen() {
    try_as(u128::from(std::process::id()) << 64, 1, SCREEN);
}
