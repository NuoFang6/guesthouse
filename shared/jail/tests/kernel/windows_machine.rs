//! The case for the jail of a machine's program: whoever starts it tries a list of things that all work, and
//! the same list is refused on the inside, where only what the machine was let at works.

use crate::windows_attempts::{ask_dns, groups, job, policy, put_a_reparse_point};
use guesthouse_jail::windows::{Handles, Jail, applied};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{ERROR_NETWORK_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenCapabilities, TokenGroups, TokenPrivileges,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, WRITE_DAC,
};
use windows_sys::Win32::System::JobObjects::{
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_BASIC_UI_RESTRICTIONS,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
};
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    ProcessChildProcessPolicy, ProcessDynamicCodePolicy, ProcessExtensionPointDisablePolicy,
    ProcessFontDisablePolicy, ProcessImageLoadPolicy, ProcessStrictHandleCheckPolicy,
    ProcessSystemCallDisablePolicy,
};

/// The first argument that makes the program the jailed side.
pub const INSIDE: &str = "--runs-the-machine";
const MACHINE: &[u8; 12] = b"gh_jail_test";
const ANOTHER: &[u8; 12] = b"gh_jail_next";
const MEMORY: usize = 256 << 20;
/// More than a jail has when nothing is said of its memory.
const MUCH: usize = 128 << 20;
const PIPE: &str = "control";
/// Variables in the environment of who starts the machine, and in the machine's own.
const SECRET: &str = "GH_JAIL_TEST_SECRET";
const GIVEN: &str = "GH_JAIL_TEST_GIVEN";
/// Windows' hypervisor, for a program.
const HYPERVISOR: &str = r"\\.\VidExo";
/// From Windows' SDK: what a token may do with a group, and all that a job can keep from the desktop.
const ENABLED: u32 = 0x4;
const ONLY_TO_DENY: u32 = 0x10;
const EVERY_DESKTOP_LIMIT: u32 = 0x1FF;
const PATIENCE: Duration = Duration::from_secs(20);
/// How many programs let machines at the same base disk at once, and how many machines each.
const STARTERS: usize = 4;
const EACH_STARTS: usize = 40;

/// A machine of this run alone. Two that share one also share its pipe, and answer for each other.
fn machine(which: &[u8; 12]) -> u128 {
    let mut id = [0; 16];
    id[..4].copy_from_slice(&process::id().to_be_bytes());
    id[4..].copy_from_slice(which);
    u128::from_be_bytes(id)
}

/// Machines that start together on one base disk are all let at it, whichever program starts them.
fn one_base_for_many(folder: &Path) {
    let base = folder.join("base");
    fs::write(&base, "base").unwrap();
    let mut starters: Vec<_> = (0..STARTERS)
        .map(|starter| {
            let mut program = Command::new(std::env::current_exe().unwrap());
            program.args([INSIDE, "lets in"]).arg(&base).arg(starter.to_string());
            program.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap()
        })
        .collect();
    // Each says that it is there, and waits for its input to end.
    for starter in &mut starters {
        starter.stdout.as_mut().unwrap().read_exact(&mut [0]).unwrap();
    }
    starters.iter_mut().for_each(|starter| drop(starter.stdin.take()));
    for mut starter in starters {
        assert!(starter.wait().unwrap().success());
    }
    let list = Command::new("icacls").arg(&base).output().unwrap().stdout;
    let let_in = String::from_utf8_lossy(&list).matches("S-1-15-2-").count();
    assert_eq!(let_in, STARTERS * EACH_STARTS, "some lost their line to another's");
}

fn lets_in(base: &Path, starter: usize) {
    io::stdout().write_all(b".").unwrap();
    io::stdout().flush().unwrap();
    io::stdin().read_to_end(&mut Vec::new()).unwrap();
    for number in starter * EACH_STARTS..(starter + 1) * EACH_STARTS {
        Jail::for_machine(machine(ANOTHER) + number as u128, MEMORY).reads(base).let_in().unwrap();
    }
}

pub fn main() {
    let folder = std::env::temp_dir().join(format!("gh-machine-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    for name in ["theirs", "packages", "firmware", "disk", "another"] {
        fs::write(folder.join(name), name).unwrap();
    }
    // A file every application package may read, as most of Program Files is.
    let granted = Command::new("icacls")
        .arg(folder.join("packages"))
        .args(["/grant", "*S-1-15-2-1:(R)"])
        .stdout(Stdio::null())
        .status();
    assert!(granted.unwrap().success());
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let parent = process::id();

    for (what, result) in attempts(&folder, port, parent) {
        assert!(result.is_ok(), "{what} doesn't work without the jail either: {result:?}");
    }
    if let Err(error) = read_by_the_network(&folder) {
        eprintln!("this PC's disk isn't shared with its administrators, or this isn't one: {error}");
    }
    // What a machine is let at is nothing to the next one, and is said once, however often it starts.
    let another = folder.join("another");
    let lists: [Vec<u8>; 2] = std::array::from_fn(|_| {
        start(Jail::for_machine(machine(ANOTHER), MEMORY).changes(&another), &["nothing"]).wait().unwrap();
        Command::new("icacls").arg(&another).output().unwrap().stdout
    });
    assert!(lists[0] == lists[1] && String::from_utf8_lossy(&lists[0]).contains("S-1-15-2-"));

    one_base_for_many(&folder);

    let jail = Jail::for_machine(machine(MACHINE), MEMORY)
        .reads(&folder.join("firmware"))
        .changes(&folder.join("disk"));
    let (pipe, container) = (jail.pipe(PIPE).unwrap(), jail.sid().unwrap());
    let (mut said, output) = io::pipe().unwrap();
    let hypervisor = open_hypervisor().is_ok().to_string();
    let program = std::env::current_exe().unwrap();
    let arguments = [
        INSIDE.as_ref(),
        "machine".as_ref(),
        folder.as_os_str(),
        port.to_string().as_ref(),
        parent.to_string().as_ref(),
        hypervisor.as_ref(),
    ]
    .map(std::ffi::OsStr::to_owned);
    let arguments: Vec<&std::ffi::OsStr> = arguments.iter().map(|argument| argument.as_os_str()).collect();
    let handles = Handles {
        stdin: None,
        stdout: Some(output.try_clone().unwrap().into()),
        stderr: Some(output.into()),
    };
    // As a token might be there when somebody starts it.
    // SAFETY: no other thread is there to read the environment meanwhile.
    unsafe { std::env::set_var(SECRET, "secret") };
    let jailed = jail.variable(GIVEN, "given").spawn(&program, &arguments, handles).unwrap();
    assert_ne!(jailed.id(), 0);
    assert_eq!(jailed.container().unwrap(), Some(container));
    let heard = thread::spawn(move || {
        let mut heard = String::new();
        said.read_to_string(&mut heard).map(|_| heard)
    });
    let answer = ask(&pipe);
    let ended = ended(&jailed);
    drop(jailed);
    let heard = heard.join().unwrap().unwrap();
    let disk = fs::read(folder.join("disk")).unwrap();
    let _ = fs::remove_dir_all(&folder);

    let passed = ended == Some(0) && answer.is_ok();
    println!("windows machine ... {}", if passed { "ok" } else { "FAILED" });
    assert!(passed, "the jailed side ended with {ended:?}, answered {answer:?} and said:\n{heard}");
    assert_eq!((answer.unwrap(), disk), (*b"pong", b"DISK".to_vec()));
}

fn start(jail: Jail, arguments: &[&str]) -> guesthouse_jail::windows::Jailed {
    let arguments: Vec<_> = [INSIDE].iter().chain(arguments).map(std::ffi::OsStr::new).collect();
    let output = File::options().write(true).open("NUL").unwrap();
    let handles = Handles { stdout: Some(output.into()), ..Handles::default() };
    jail.spawn(&std::env::current_exe().unwrap(), &arguments, handles).unwrap()
}

fn ended(jailed: &guesthouse_jail::windows::Jailed) -> Option<u32> {
    for _ in 0..PATIENCE.as_millis() / 20 {
        if let Some(code) = jailed.try_wait().unwrap() {
            return Some(code);
        }
        thread::sleep(Duration::from_millis(20));
    }
    None
}

/// Sends a word down the pipe that the machine makes, once it has, and returns the answer.
fn ask(pipe: &str) -> io::Result<[u8; 4]> {
    let mut tries = PATIENCE.as_millis() / 20;
    let mut pipe = loop {
        match OpenOptions::new().read(true).write(true).open(pipe) {
            Err(error) if error.kind() == io::ErrorKind::NotFound && tries > 0 => tries -= 1,
            result => break result?,
        }
        thread::sleep(Duration::from_millis(20));
    };
    let mut answer = [0; 4];
    pipe.write_all(b"ping")?;
    pipe.read_exact(&mut answer)?;
    Ok(answer)
}

/// What a guest that broke out might try, with nothing changed by it where it works.
fn attempts(folder: &Path, port: u16, parent: u32) -> Vec<(&'static str, io::Result<()>)> {
    let opened =
        |name: &str, access: u32| OpenOptions::new().access_mode(access).open(folder.join(name)).map(drop);
    vec![
        ("reading a file of the user's", fs::read(folder.join("theirs")).map(drop)),
        ("reading what every ordinary container may", fs::read(folder.join("packages")).map(drop)),
        ("reading another machine's disk", fs::read(folder.join("another")).map(drop)),
        (
            "changing a file of the user's",
            OpenOptions::new().append(true).open(folder.join("theirs")).map(drop),
        ),
        ("changing who may open a file", opened("theirs", WRITE_DAC)),
        ("changing who may open its disk", opened("disk", WRITE_DAC)),
        ("deleting its disk", opened("disk", DELETE)),
        ("changing its firmware", OpenOptions::new().append(true).open(folder.join("firmware")).map(drop)),
        ("listing a folder", fs::read_dir(folder).map(drop)),
        ("making a file", make_a_file(folder)),
        ("reading the user's registry", open_registry(HKEY_CURRENT_USER)),
        ("reading the PC's registry", open_registry(HKEY_LOCAL_MACHINE)),
        ("ending a program of the user's", open_process(parent, PROCESS_TERMINATE)),
        ("asking about one", open_process(parent, PROCESS_QUERY_LIMITED_INFORMATION)),
        ("connecting to this PC", connect(port)),
        ("asking Windows for a name's address", ask_dns()),
        (
            "putting a reparse point on its disk",
            OpenOptions::new()
                .write(true)
                .open(folder.join("disk"))
                .and_then(|disk| put_a_reparse_point(&disk)),
        ),
        ("starting a program", start_a_program()),
        (
            "making a pipe for all to see",
            make_pipe(&format!(r"\\.\pipe\gh-machine-{}", process::id())).map(drop),
        ),
    ]
}

/// The machine's disk by way of the share that Windows makes of each drive for administrators.
fn read_by_the_network(folder: &Path) -> io::Result<()> {
    let disk = folder.join("disk").display().to_string().replacen(':', "$", 1);
    fs::read(format!(r"\\localhost\{disk}")).map(drop)
}

/// Every limit that nothing in [`attempts`] would miss, read back from Windows.
fn is_held() {
    // The hypervisor's, and the one for which of Windows' features are on. None is for a network.
    let capabilities: Vec<String> = groups(TokenCapabilities).into_iter().map(|(sid, _)| sid).collect();
    assert_eq!(
        capabilities,
        [
            "S-1-15-3-1024-1350733694-1533467442-3402045280-1710179238-1008639688-2282869650-3611451526-669908847",
            "S-1-15-3-1024-1045063015-423899465-3012769174-65638258-1865874412-2349348127-763856749-1075684855",
        ]
    );
    let administrators = groups(TokenGroups).into_iter().find(|(sid, _)| sid == "S-1-5-32-544");
    assert!(administrators.is_none_or(|(_, how)| how & ENABLED == 0 && how & ONLY_TO_DENY != 0));

    let policies = [
        ("bad handles stop it, for good", ProcessStrictHandleCheckPolicy, 0b11),
        ("win32k calls", ProcessSystemCallDisablePolicy, 1),
        ("extension points", ProcessExtensionPointDisablePolicy, 1),
        ("new code", ProcessDynamicCodePolicy, 1),
        ("others' fonts", ProcessFontDisablePolicy, 1),
        ("libraries from a share or of low integrity", ProcessImageLoadPolicy, 0b11),
        ("other programs", ProcessChildProcessPolicy, 1),
    ];
    // In a container Windows has the first one on by itself. To the second it adds a flag that refuses a less
    // privileged one most of what a file system can be asked for.
    for (what, which, flags) in policies {
        assert_eq!(policy(which) & flags, flags, "{what}");
    }

    // SAFETY: the class goes with the structure.
    let limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { job(JobObjectExtendedLimitInformation) };
    let held = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    assert_eq!(limits.BasicLimitInformation.LimitFlags, held);
    assert_eq!((limits.BasicLimitInformation.ActiveProcessLimit, limits.ProcessMemoryLimit), (1, MEMORY));
    // SAFETY: as above.
    let desktop: JOBOBJECT_BASIC_UI_RESTRICTIONS = unsafe { job(JobObjectBasicUIRestrictions) };
    assert_eq!(desktop.UIRestrictionsClass, EVERY_DESKTOP_LIMIT);
}

pub fn inside(arguments: &[String]) {
    match arguments[0].as_str() {
        "machine" => {}
        "lets in" => return lets_in(Path::new(&arguments[1]), arguments[2].parse().unwrap()),
        // What another starts, to see whether it can.
        _ => return,
    }
    let folder = Path::new(&arguments[1]);
    // With no sockets at all, the standard library panics, and says so.
    std::panic::set_hook(Box::new(|panic| eprintln!("{panic}")));
    let got = applied();
    assert!(got.whole(), "Windows says the jail is all there: {got:?}");
    assert_eq!(privileges(), 1, "all that is left is to pass through folders");
    let environment: Vec<_> = std::env::vars().filter(|(name, _)| !name.starts_with("RUST_")).collect();
    let names: Vec<_> = environment.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, [GIVEN, "SystemRoot"], "nothing of its starter's");
    assert_eq!(environment[0].1, "given");

    is_held();
    let worked: Vec<_> = attempts(folder, arguments[2].parse().unwrap(), arguments[3].parse().unwrap())
        .into_iter()
        .filter(|(_, result)| result.is_ok())
        .map(|(what, _)| what)
        .collect();
    assert!(worked.is_empty(), "from the inside, these still work: {worked:?}");
    // Its own disk, whose list lets it in. Should this work, a file on a share need not be refused.
    let refused = read_by_the_network(folder).expect_err("a container is let into the network");
    assert_eq!(refused.raw_os_error(), Some(ERROR_NETWORK_ACCESS_DENIED as i32), "{refused}");

    assert_eq!(fs::read(folder.join("firmware")).unwrap(), b"firmware");
    let mut disk = OpenOptions::new().read(true).write(true).open(folder.join("disk")).unwrap();
    disk.write_all(b"DISK").unwrap();
    let its_own = vec![1u8; MUCH];
    assert_eq!(its_own.iter().map(|&byte| u64::from(byte)).sum::<u64>(), MUCH as u64);
    // The limit doesn't cover sections. Should this fail, the words about it are to be changed.
    assert!(!allocate(MEMORY) && make_a_section(2 * MEMORY));
    if arguments[4] == "true" {
        open_hypervisor().expect("the hypervisor lets it in");
    }

    let pipe = make_pipe(&format!(r"\\.\pipe\LOCAL\{PIPE}")).unwrap();
    // SAFETY: the pipe is open and was made for waiting. That somebody is there already is no error here.
    unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) };
    let (mut pipe, mut word) = (File::from(pipe), [0; 4]);
    pipe.read_exact(&mut word).unwrap();
    assert_eq!(&word, b"ping");
    pipe.write_all(b"pong").unwrap();
    // It is gone with its last word if nobody has read that yet.
    pipe.sync_all().unwrap();
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is a new one, and nothing else owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// One that goes when it is closed.
fn make_a_file(folder: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    let access = windows_sys::Win32::Foundation::GENERIC_READ | windows_sys::Win32::Foundation::GENERIC_WRITE;
    options.access_mode(access | DELETE).open(folder.join("new")).map(drop)
}

fn open_registry(root: HKEY) -> io::Result<()> {
    let mut key = null_mut();
    // SAFETY: the name ends in a zero, and `key` is a place for the handle.
    let error = unsafe { RegOpenKeyExW(root, wide("Software").as_ptr(), 0, KEY_READ, &mut key) };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    // SAFETY: the key was just opened.
    unsafe { RegCloseKey(key) };
    Ok(())
}

fn open_process(id: u32, access: u32) -> io::Result<()> {
    // SAFETY: the call takes no pointers.
    owned(unsafe { OpenProcess(access, 0, id) }).map(drop)
}

/// Inside, the library for sockets doesn't start, as it can't read the registry. That isn't what holds: with
/// a capability to read it, Windows still refuses each connection with 10013. The device lets anybody in.
fn connect(port: u16) -> io::Result<()> {
    std::panic::catch_unwind(|| {
        TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(3)).map(drop)
    })
    .unwrap_or_else(|_| Err(io::Error::other("no sockets")))
}

fn start_a_program() -> io::Result<()> {
    let mut program = Command::new(std::env::current_exe()?);
    program.args([INSIDE, "nothing"]).stdin(Stdio::null()).stdout(Stdio::null()).status().map(drop)
}

fn make_pipe(name: &str) -> io::Result<OwnedHandle> {
    let first = PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE;
    // SAFETY: the name ends in a zero, and the pipe gets the default security.
    owned(unsafe { CreateNamedPipeW(wide(name).as_ptr(), first, 0, 1, 64, 64, 0, null()) })
}

fn allocate(size: usize) -> bool {
    // SAFETY: memory of its own, which nothing uses, for as long as the process is there.
    !unsafe { VirtualAlloc(null(), size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.is_null()
}

fn make_a_section(size: usize) -> bool {
    // SAFETY: no file, no attributes and no name.
    let made =
        unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, size as u32, null()) };
    owned(made).is_ok()
}

fn open_hypervisor() -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(HYPERVISOR)
}

fn privileges() -> u32 {
    let (mut token, mut held, mut size) = (null_mut(), [0u64; 256], 0);
    // SAFETY: the token is a place for a handle, and the buffer has room for every privilege there is.
    unsafe {
        assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token), 0);
        let token = OwnedHandle::from_raw_handle(token);
        let buffer = held.as_mut_ptr().cast();
        let length = size_of_val(&held) as u32;
        assert_ne!(GetTokenInformation(token.as_raw_handle(), TokenPrivileges, buffer, length, &mut size), 0);
        (*held.as_ptr().cast::<TOKEN_PRIVILEGES>()).PrivilegeCount
    }
}
