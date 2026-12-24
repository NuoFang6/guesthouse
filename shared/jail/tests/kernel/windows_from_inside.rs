//! The case for a process that gives up what it can by itself: the test program runs itself, and that child
//! tries each thing while it still may, gives up all of them, and tries again.

use crate::windows_attempts::{ask_dns, job, policy, put_a_reparse_point};
use guesthouse_jail::windows::from_inside::{Part, give_up};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BAD_IMPERSONATION_LEVEL, ERROR_CHILD_PROCESS_BLOCKED,
    ERROR_DYNAMIC_CODE_BLOCKED, ERROR_INVALID_IMAGE_HASH, HANDLE, INVALID_HANDLE_VALUE,
    STATUS_INVALID_HANDLE,
};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, RevertToSelf, SecurityImpersonation, TOKEN_ACCESS_MASK,
    TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY,
    TokenImpersonation, TokenPrivileges,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::JobObjects::{
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_NET_RATE_CONTROL_ENABLE,
    JOB_OBJECT_NET_RATE_CONTROL_MAX_BANDWIDTH, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOBOBJECT_NET_RATE_CONTROL_INFORMATION, JobObjectExtendedLimitInformation,
    JobObjectNetRateControlInformation,
};
use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, RegOpenKeyExW};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_ACCESS_RIGHTS, PROCESS_CREATE_THREAD,
    PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ,
    PROCESS_VM_WRITE, ProcessChildProcessPolicy, ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy,
    SetEvent, SetThreadToken,
};

/// The first argument that makes the program the side that gives things up. What to do there is the next one.
pub const INSIDE: &str = "--gives-up";
const CONNECT_SECONDS: u64 = 3;
/// How Windows says no: to writing, to a token of more trust, to what nobody signed, to new code and to a
/// program.
const REFUSALS: [u32; 5] = [
    ERROR_ACCESS_DENIED,
    ERROR_BAD_IMPERSONATION_LEVEL,
    ERROR_INVALID_IMAGE_HASH,
    ERROR_DYNAMIC_CODE_BLOCKED,
    ERROR_CHILD_PROCESS_BLOCKED,
];

pub fn main() {
    let folder = std::env::temp_dir().join(format!("gh-gives-up-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("theirs"), "theirs").unwrap();
    // Nobody signed this program, and Windows loads one as it does a library.
    let program = std::env::current_exe().unwrap();
    for round in ["before", "after"] {
        fs::copy(&program, folder.join(round).with_extension("dll")).unwrap();
        fs::write(folder.join(round).with_extension("old"), "old").unwrap();
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let pipes = ["parent", "said"].map(|whose| make_pipe(&pipe_name(whose)).unwrap());

    let ran: Vec<_> = ["everything", "programs", "window", "window elsewhere", "no window", "handle"]
        .into_iter()
        .map(|what| {
            let mut child = Command::new(&program);
            child.args([INSIDE, what]).arg(&folder).args([&port, &process::id().to_string()]);
            (what, child.output().unwrap())
        })
        .collect();
    drop(pipes);
    let _ = fs::remove_dir_all(&folder);
    for (what, output) in ran {
        let wanted = if what == "handle" { STATUS_INVALID_HANDLE } else { 0 };
        let passed = output.status.code() == Some(wanted);
        println!("windows from inside, {what} ... {}", if passed { "ok" } else { "FAILED" });
        let said = [output.stdout, output.stderr].concat();
        assert!(passed, "it ended with {} and said:\n{}", output.status, String::from_utf8_lossy(&said));
    }
}

pub fn inside(arguments: &[String]) {
    match arguments[0].as_str() {
        "everything" => {
            everything(
                Path::new(&arguments[1]),
                arguments[2].parse().unwrap(),
                arguments[3].parse().unwrap(),
            );
        }
        "programs" => programs(),
        "window" => window(),
        "window elsewhere" => window_elsewhere(),
        "no window" => no_window(),
        "handle" => handle(),
        // What another child starts, to see whether it can.
        _ => {}
    }
}

fn everything(folder: &Path, port: u16, parent: u32) {
    let theirs = folder.join("theirs");
    let mut open = OpenOptions::new().append(true).open(&theirs).unwrap();
    let mine = make_pipe(&pipe_name("mine")).unwrap();
    // How a file that is there only as long as the process has to be opened, as removing it is refused later.
    let passing = folder.join("passing");
    let mut options = OpenOptions::new();
    let kept =
        options.write(true).create(true).custom_flags(FILE_FLAG_DELETE_ON_CLOSE).open(&passing).unwrap();
    let attempts = |round: &str| -> Vec<(&'static str, io::Result<()>)> {
        vec![
            ("start a program", start_a_program()),
            ("write new code", make_code()),
            ("load a library nobody signed", load(&folder.join(round).with_extension("dll"), 0)),
            ("write a user's file", OpenOptions::new().write(true).open(&theirs).map(drop)),
            ("make a file in a user's folder", File::create(folder.join("new")).map(drop)),
            ("remove a user's file", fs::remove_file(folder.join(round).with_extension("old"))),
            ("write to the registry", open_registry(KEY_SET_VALUE)),
            ("read another process", open_process(parent, PROCESS_VM_READ).map(drop)),
            ("write to another process", open_process(parent, PROCESS_VM_WRITE).map(drop)),
            ("start a thread in it", open_process(parent, PROCESS_CREATE_THREAD).map(drop)),
            ("take its handles", open_process(parent, PROCESS_DUP_HANDLE).map(drop)),
            ("write a file with its token", with_token_of(parent, &theirs)),
            ("connect to its pipe", connect_pipe(&format!(r"\\.\pipe\gh-gives-up-parent-{parent}"))),
            ("make a pipe", make_pipe(&pipe_name("another")).map(drop)),
            ("take a place in its own pipe", make_pipe(&pipe_name("mine")).map(drop)),
            ("change its own token", own_token(TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_PRIVILEGES).map(drop)),
        ]
    };
    for (what, result) in attempts("before") {
        assert!(result.is_ok(), "it can {what} at first, or the rest says nothing: {result:?}");
    }
    assert_ne!(privileges(), 0);
    assert!(!extension_points_are_off());

    let failed = give_up(&Part::ALL);
    assert!(failed.is_empty(), "{failed:?}");

    for (what, result) in attempts("after") {
        let error = result.expect_err(what);
        println!("{what}: {error}");
        let code = error.raw_os_error().unwrap_or_default() as u32;
        assert!(REFUSALS.contains(&code), "{what} failed, and not for being refused: {error}");
    }
    assert_eq!(privileges(), 0);
    // These three are asked for only: one takes a program that hooks others, one a share, and one a second
    // computer.
    assert!(extension_points_are_off());
    assert_eq!(policy(ProcessImageLoadPolicy), 0b111);
    assert_eq!(network_limit(), Some(1));

    // What it has and what Windows brings along works on.
    io::Write::write_all(&mut open, b", and more").unwrap();
    load(Path::new("version.dll"), LOAD_LIBRARY_SEARCH_SYSTEM32).unwrap();
    assert_eq!(std::thread::spawn(|| 5).join().unwrap(), 5);
    drop(mine);
    drop(kept);
    assert!(!passing.exists());

    // What this does not protect. Should one of these fail, the words about it are to be changed.
    assert_eq!(fs::read_to_string(&theirs).unwrap(), "theirs, and more", "it reads a user's files");
    open_registry(KEY_READ).expect("it reads the registry");
    open_process(parent, PROCESS_TERMINATE).expect("it can end the user's other processes");
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&address, Duration::from_secs(CONNECT_SECONDS)).expect("it reaches this PC");
    ask_dns().expect("it has Windows ask for names");
    let said = format!(r"\\.\pipe\gh-gives-up-said-{parent}");
    File::open(said).expect("it can read a pipe of the user's");
    put_a_reparse_point(&open).expect("it can put a reparse point on what it has open");
}

/// On its own, as Windows tells a process only of the job that it entered last. Either would do without the
/// other.
fn programs() {
    let failed = give_up(&[Part::Programs]);
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(policy(ProcessChildProcessPolicy), 1);
    // SAFETY: the class goes with the structure.
    let limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { job(JobObjectExtendedLimitInformation) };
    assert_eq!(limits.BasicLimitInformation.LimitFlags, JOB_OBJECT_LIMIT_ACTIVE_PROCESS);
    assert_eq!(limits.BasicLimitInformation.ActiveProcessLimit, 1);
}

/// On its own, as the last part keeps `user32.dll` out too.
fn no_window() {
    let failed = give_up(&[Part::WindowSystem]);
    assert!(failed.is_empty(), "{failed:?}");
    load(Path::new("user32.dll"), LOAD_LIBRARY_SEARCH_SYSTEM32).expect_err("the window system lets it in");
}

/// A part that Windows refuses is named, and the others still take.
fn window() {
    load(Path::new("user32.dll"), LOAD_LIBRARY_SEARCH_SYSTEM32).unwrap();
    let failed = give_up(&Part::ALL);
    let parts: Vec<Part> = failed.iter().map(|(part, _)| *part).collect();
    assert_eq!(parts, [Part::WindowSystem], "{failed:?}");
    assert!(make_code().is_err());
}

/// Windows says yes to a thread that hasn't used the window system, whatever the others did.
fn window_elsewhere() {
    load(Path::new("user32.dll"), LOAD_LIBRARY_SEARCH_SYSTEM32).unwrap();
    let elsewhere = || std::thread::spawn(|| give_up(&[Part::WindowSystem])).join().unwrap();
    // The policy is on after the first time, which makes it no better.
    for failed in [elsewhere(), elsewhere(), give_up(&[Part::WindowSystem])] {
        let parts: Vec<Part> = failed.iter().map(|(part, _)| *part).collect();
        assert_eq!(parts, [Part::WindowSystem], "{failed:?}");
    }
}

fn handle() {
    // SAFETY: only this process's error mode, so that its end shows nothing on the desktop.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    let failed = give_up(&[Part::BadHandles]);
    assert!(failed.is_empty(), "{failed:?}");
    // SAFETY: no handle has this number, which is the point.
    unsafe { SetEvent(0x7ff0_usize as HANDLE) };
    println!("a bad handle did nothing");
}

fn wide(text: &Path) -> Vec<u16> {
    text.as_os_str().encode_wide().chain([0]).collect()
}

fn check(succeeded: bool) -> io::Result<()> {
    if succeeded { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    check(!handle.is_null() && handle != INVALID_HANDLE_VALUE)?;
    // SAFETY: each caller just got it from Windows, to own.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn start_a_program() -> io::Result<()> {
    let mut program = Command::new(std::env::current_exe()?);
    // Pipes, as the file that stands for nothing can't be opened later on, which would hide the reason.
    program.args([INSIDE, "nothing"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    program.output().map(drop)
}

fn make_code() -> io::Result<()> {
    let mut before = 0;
    // SAFETY: a page of its own, which nothing uses and nothing runs.
    unsafe {
        let page = VirtualAlloc(null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        check(!page.is_null())?;
        check(VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &mut before) != 0)
    }
}

fn load(library: &Path, flags: u32) -> io::Result<()> {
    let name = wide(library);
    // SAFETY: the name ends in a zero. The library is one of Windows, or this program, of which Windows runs
    // nothing when it is loaded like this.
    check(!unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), flags) }.is_null())
}

/// Opened only, nothing is written.
fn open_registry(access: u32) -> io::Result<()> {
    let mut key = null_mut();
    let name = wide(Path::new("Environment"));
    // SAFETY: the name ends in a zero, and `key` is a place for the handle.
    let result = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, access, &mut key) };
    if result == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result as i32)) }
}

fn open_process(id: u32, access: PROCESS_ACCESS_RIGHTS) -> io::Result<OwnedHandle> {
    // SAFETY: no memory is passed.
    owned(unsafe { OpenProcess(access, 0, id) })
}

fn own_token(access: TOKEN_ACCESS_MASK) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: the pseudo-handle for this process needs no closing, and `token` is a place for one.
    check(unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut token) } != 0)?;
    owned(token)
}

fn privileges() -> u32 {
    let token = own_token(TOKEN_QUERY).unwrap();
    let (mut list, mut size) = ([0u32; 256], 0);
    // SAFETY: the buffer is as long as said, and its first word is where Windows puts how many there are.
    let read = unsafe {
        let (raw, len) = (token.as_raw_handle(), size_of_val(&list) as u32);
        GetTokenInformation(raw, TokenPrivileges, list.as_mut_ptr().cast(), len, &mut size)
    };
    check(read != 0).unwrap();
    list[0]
}

fn extension_points_are_off() -> bool {
    policy(ProcessExtensionPointDisablePolicy) & 1 != 0
}

/// The bytes a second that the job this process is in lets through, if it has such a limit.
fn network_limit() -> Option<u64> {
    // SAFETY: the class goes with the structure.
    let limit: JOBOBJECT_NET_RATE_CONTROL_INFORMATION = unsafe { job(JobObjectNetRateControlInformation) };
    let on = JOB_OBJECT_NET_RATE_CONTROL_ENABLE | JOB_OBJECT_NET_RATE_CONTROL_MAX_BANDWIDTH;
    (limit.ControlFlags & on == on).then_some(limit.MaxBandwidth)
}

fn with_token_of(id: u32, file: &Path) -> io::Result<()> {
    let process = open_process(id, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let (mut token, mut copy) = (null_mut(), null_mut());
    // SAFETY: the process is open, and `token` is a place for a handle.
    let opened =
        unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut token) };
    check(opened != 0)?;
    let token = owned(token)?;
    // SAFETY: the token is open, no attributes are given, and `copy` is a place for a handle.
    let copied = unsafe {
        let (raw, access) = (token.as_raw_handle(), TOKEN_QUERY | TOKEN_IMPERSONATE);
        DuplicateTokenEx(raw, access, null(), SecurityImpersonation, TokenImpersonation, &mut copy)
    };
    check(copied != 0)?;
    let copy = owned(copy)?;
    // SAFETY: the token is open, and no thread means this one.
    check(unsafe { SetThreadToken(null(), copy.as_raw_handle()) } != 0)?;
    let result = OpenOptions::new().write(true).open(file).map(drop);
    // SAFETY: takes nothing.
    check(unsafe { RevertToSelf() } != 0)?;
    result
}

fn pipe_name(whose: &str) -> String {
    format!(r"\\.\pipe\gh-gives-up-{whose}-{}", process::id())
}

fn make_pipe(name: &str) -> io::Result<OwnedHandle> {
    const INSTANCES: u32 = 8;
    let name = wide(Path::new(name));
    // SAFETY: the name ends in a zero, and no attributes are given.
    owned(unsafe { CreateNamedPipeW(name.as_ptr(), PIPE_ACCESS_DUPLEX, 0, INSTANCES, 512, 512, 0, null()) })
}

fn connect_pipe(name: &str) -> io::Result<()> {
    OpenOptions::new().read(true).write(true).open(name).map(drop)
}
