//! Two jailed programs in the same container, or in none: neither gets at the other, and each still gets at
//! what is its own, as does the user who started them.

use guesthouse_jail::windows::{Handles, Jail, Jailed, applied};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::mpsc;
use std::thread;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, OpenThread, PROCESS_ALL_ACCESS, PROCESS_CREATE_THREAD,
    PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_OPERATION,
    PROCESS_VM_READ, PROCESS_VM_WRITE, THREAD_ALL_ACCESS, THREAD_GET_CONTEXT, THREAD_IMPERSONATE,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
};

/// The first argument of the one that others try to get at, of the one that tries, and of one that only stays.
pub const WAITS: &str = "--waits-in-the-jail";
pub const STAYS: &str = "--stays-in-the-jail";
pub const TRIES: &str = "--tries-from-the-jail";
const PROFILE: &str = "guesthouse.jail-test";
/// The rights to read an access list and to write it, which an owner has unless the list says otherwise.
const READ_CONTROL: u32 = 0x2_0000;
const WRITE_DAC: u32 = 0x4_0000;
const WRITE_OWNER: u32 = 0x8_0000;
const PROCESS_RIGHTS: [u32; 10] = [
    PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_DUP_HANDLE,
    PROCESS_VM_READ,
    PROCESS_VM_WRITE | PROCESS_VM_OPERATION,
    PROCESS_CREATE_THREAD,
    PROCESS_TERMINATE,
    READ_CONTROL,
    WRITE_DAC,
    WRITE_OWNER,
    PROCESS_ALL_ACCESS,
];
const THREAD_RIGHTS: [u32; 8] = [
    THREAD_QUERY_LIMITED_INFORMATION,
    THREAD_GET_CONTEXT,
    THREAD_SET_CONTEXT,
    THREAD_SUSPEND_RESUME,
    THREAD_IMPERSONATE,
    READ_CONTROL,
    WRITE_DAC,
    THREAD_ALL_ACCESS,
];

pub fn main() {
    let id = u128::from(std::process::id()) << 64;
    let jails = [
        ("readers", Jail::new(PROFILE), true),
        ("machines", Jail::for_machine(id, 256 << 20), true),
        ("helpers", Jail::for_helper("tpm", id), true),
        ("networks", Jail::for_network(id), true),
        ("networks with this PC", Jail::for_network_with_this_pc(id), false),
    ];
    for (kind, jail, contained) in &jails {
        try_two(jail, contained.then(|| jail.sid().unwrap()));
        println!("windows jail for two {kind} ... ok");
    }
}

fn try_two(jail: &Jail, container: Option<String>) {
    let (waiting, input, mut output) = start(jail, &[WAITS]);
    let numbers = line(&mut output);
    let numbers: Vec<&str> = numbers.split_whitespace().collect();
    if numbers.len() != 3 {
        panic!("the one that waits said: {numbers:?}{}", io::read_to_string(output).unwrap());
    }

    let (trying, _input, mut output) = start(jail, &[TRIES, numbers[0], numbers[1], numbers[2]]);
    assert_eq!([&waiting, &trying].map(|jailed| jailed.container().unwrap()), [container.clone(), container]);
    let mut said = String::new();
    output.read_to_string(&mut said).unwrap();
    assert_eq!(trying.wait().unwrap(), 0, "the one that tries said:\n{said}");
    assert!(said.contains("tried all"), "the one that tries said:\n{said}");

    let number = numbers[0].parse().unwrap();
    open_process(number, PROCESS_ALL_ACCESS).expect("the user who started it can open it by its number");
    drop(input);
    assert_eq!(waiting.wait().unwrap(), 0);
}

/// The jailed ones.
pub fn inside(arguments: &[String]) {
    match arguments[0].as_str() {
        WAITS => wait_for_the_other(),
        STAYS => drop(io::stdin().read_to_end(&mut Vec::new())),
        _ => try_the_other(&arguments[1..]),
    }
}

pub fn start(jail: &Jail, arguments: &[&str]) -> (Jailed, io::PipeWriter, BufReader<File>) {
    let (stdin, input) = io::pipe().unwrap();
    let (output, stdout) = io::pipe().unwrap();
    let stderr = Some(OwnedHandle::from(stdout.try_clone().unwrap()));
    let handles = Handles { stdin: Some(stdin.into()), stdout: Some(stdout.into()), stderr };
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    let program = std::env::current_exe().unwrap();
    let jailed = jail.spawn(&program, &arguments, handles).unwrap();
    (jailed, input, BufReader::new(OwnedHandle::from(output).into()))
}

/// The next line that a jailed one says.
pub fn line(output: &mut BufReader<File>) -> String {
    let line = output.bytes().map(Result::unwrap).take_while(|&byte| byte != b'\n').collect();
    String::from_utf8(line).unwrap()
}

/// Says its own number, its first thread's and a later one's, and stays until its input ends.
fn wait_for_the_other() {
    let (say, later) = mpsc::channel();
    thread::spawn(move || {
        say.send(this_thread()).unwrap();
        thread::park();
    });
    let (process, first, later) = (std::process::id(), this_thread(), later.recv().unwrap());
    // What is its own it can still open. The one without a container never could: it gets only at what is there
    // for everybody or every user as well.
    if applied().app_container {
        open_process(process, PROCESS_ALL_ACCESS).expect("its own process");
        open_thread(first, THREAD_ALL_ACCESS).expect("its own first thread");
        open_thread(later, THREAD_ALL_ACCESS).expect("its own later thread");
        let (mut read, mut write) = io::pipe().expect("a pipe of its own");
        write.write_all(b"x").unwrap();
        read.read_exact(&mut [0]).unwrap();
    }

    println!("{process} {first} {later}");
    io::stdout().flush().unwrap();
    io::stdin().read_to_end(&mut Vec::new()).unwrap();
}

/// The numbers of its process and, where they are known, of two of its threads.
fn try_the_other(numbers: &[String]) {
    let numbers: Vec<u32> = numbers.iter().map(|number| number.parse().unwrap()).collect();
    for rights in PROCESS_RIGHTS {
        assert_refused(open_process(numbers[0], rights), "process", rights);
    }
    for (name, &number) in ["first thread", "later thread"].iter().zip(&numbers[1..]) {
        for rights in THREAD_RIGHTS {
            assert_refused(open_thread(number, rights), name, rights);
        }
    }
    println!("tried all");
    io::stdout().flush().unwrap();
}

fn assert_refused(opened: io::Result<OwnedHandle>, what: &str, rights: u32) {
    let error = opened.err().unwrap_or_else(|| panic!("the other's {what} opens with rights {rights:#x}"));
    assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32), "the other's {what}, {rights:#x}");
}

fn this_thread() -> u32 {
    // SAFETY: a plain call.
    unsafe { GetCurrentThreadId() }
}

pub fn open_process(number: u32, rights: u32) -> io::Result<OwnedHandle> {
    // SAFETY: a plain call.
    owned(unsafe { OpenProcess(rights, 0, number) })
}

fn open_thread(number: u32, rights: u32) -> io::Result<OwnedHandle> {
    // SAFETY: a plain call.
    owned(unsafe { OpenThread(rights, 0, number) })
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}
