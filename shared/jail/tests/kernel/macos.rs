//! The cases for the Mac's sandbox. Each runs in a child of its own, makes what it needs, goes in,
//! and then tries what its plan must allow and what it must refuse.

use guesthouse_jail::macos::plans::{self, Folder};
use guesthouse_jail::macos::{self, Access, Error, Otherwise, Place, Plan, Rule, Services, resolve};
use std::env;
use std::ffi::{CString, c_char};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::mem;
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const CASE_VARIABLE: &str = "JAIL_TEST_CASE";
const FOLDER_VARIABLE: &str = "JAIL_TEST_FOLDER";
/// Makes the program the keeper's visitor, which connects to the socket it names.
const VISITOR_VARIABLE: &str = "JAIL_TEST_VISITOR";
/// Runs the case for Apple's named profiles too, which ends its child and leaves a crash report.
const NAMED_VARIABLE: &str = "JAIL_TEST_NAMED";
/// Services one of which is there in any session of a user, the window server's first.
const SERVICES: [&str; 3] =
    ["com.apple.windowserver.active", "com.apple.system.notification_center", "com.apple.system.logger"];

fn folder() -> PathBuf {
    resolve(&PathBuf::from(env::var_os(FOLDER_VARIABLE).unwrap())).unwrap()
}

fn refused(result: std::io::Result<impl Sized>) -> bool {
    matches!(result, Err(error) if error.kind() == ErrorKind::PermissionDenied)
}

/// A call that says -1 and sets errno, refused by the sandbox.
fn denied(done: libc::c_int) -> bool {
    done == -1 && refused(Err::<(), _>(std::io::Error::last_os_error()))
}

fn path_text(path: &Path) -> CString {
    CString::new(path.as_os_str().as_bytes()).unwrap()
}

unsafe extern "C" {
    static bootstrap_port: libc::mach_port_t;
    fn bootstrap_look_up(port: libc::mach_port_t, name: *const c_char, found: *mut libc::mach_port_t) -> i32;
}

const BOOTSTRAP_NOT_PRIVILEGED: i32 = 1100;

fn look_up_status(name: &str) -> i32 {
    let name = CString::new(name).unwrap();
    let mut found: libc::mach_port_t = 0;
    // SAFETY: the name ends in a zero and `found` is a place for one port.
    unsafe { bootstrap_look_up(bootstrap_port, name.as_ptr(), &raw mut found) }
}

fn look_up(name: &str) -> bool {
    look_up_status(name) == 0
}

fn assert_posix_spawn_eperm() {
    let bin = c"/usr/bin/true";
    let argv: [*mut c_char; 2] = [bin.as_ptr().cast_mut(), std::ptr::null_mut()];
    let envp: [*mut c_char; 1] = [std::ptr::null_mut()];
    let mut pid: libc::pid_t = -1;
    // SAFETY: NUL-terminated static path and null-terminated argv/envp arrays.
    let rc = unsafe {
        libc::posix_spawn(
            &raw mut pid,
            bin.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            argv.as_ptr(),
            envp.as_ptr(),
        )
    };
    assert_eq!(rc, libc::EPERM, "posix_spawn(/usr/bin/true) must return EPERM, got {rc}");
}

/// A service there is here, found before going in.
fn a_service() -> &'static str {
    SERVICES.into_iter().find(|name| look_up(name)).expect("one of the services is there")
}

/// Sends one byte with these descriptors.
fn send_files(stream: &UnixStream, files: &[RawFd]) {
    let size = mem::size_of_val(files) as u32;
    let mut control = vec![0u64; 16];
    let mut byte = [1u8];
    let mut part = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
    // SAFETY: a zeroed header has no parts; the lines below give it one byte and the control room.
    let mut header: libc::msghdr = unsafe { mem::zeroed() };
    header.msg_iov = &raw mut part;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    // SAFETY: CMSG_SPACE and CMSG_LEN only compute sizes.
    header.msg_controllen = unsafe { libc::CMSG_SPACE(size) } as _;
    // SAFETY: the control room holds one header and these descriptors, as CMSG_SPACE says.
    let sent = unsafe {
        let entry = libc::CMSG_FIRSTHDR(&raw const header);
        (*entry).cmsg_level = libc::SOL_SOCKET;
        (*entry).cmsg_type = libc::SCM_RIGHTS;
        (*entry).cmsg_len = libc::CMSG_LEN(size) as _;
        std::ptr::copy_nonoverlapping(files.as_ptr(), libc::CMSG_DATA(entry).cast::<RawFd>(), files.len());
        libc::sendmsg(stream.as_raw_fd(), &raw const header, 0)
    };
    assert_eq!(sent, 1, "{}", std::io::Error::last_os_error());
}

/// Takes one byte and the descriptors that came with it.
fn receive_files(stream: &UnixStream) -> Vec<OwnedFd> {
    let mut control = vec![0u64; 16];
    let mut byte = [0u8];
    let mut part = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
    // SAFETY: as in `send_files`.
    let mut header: libc::msghdr = unsafe { mem::zeroed() };
    header.msg_iov = &raw mut part;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    header.msg_controllen = (control.len() * 8) as _;
    // SAFETY: the header names one byte and the control room above.
    let got = unsafe { libc::recvmsg(stream.as_raw_fd(), &raw mut header, 0) };
    assert_eq!(got, 1, "{}", std::io::Error::last_os_error());
    // SAFETY: the system filled the control room; each descriptor in it is now this process's.
    unsafe {
        let entry = libc::CMSG_FIRSTHDR(&raw const header);
        assert!(!entry.is_null() && (*entry).cmsg_type == libc::SCM_RIGHTS);
        let count = ((*entry).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / mem::size_of::<RawFd>();
        let data = libc::CMSG_DATA(entry).cast::<RawFd>();
        (0..count).map(|at| OwnedFd::from_raw_fd(data.add(at).read_unaligned())).collect()
    }
}

fn read_all(file: OwnedFd) -> String {
    let mut text = String::new();
    fs::File::from(file).read_to_string(&mut text).unwrap();
    text
}

/// What a process with no network, no programs and no services must be refused, with what it made
/// for the tries before it went in.
struct Outside {
    tcp: TcpListener,
    udp: UdpSocket,
    unix: PathBuf,
    _unix: UnixListener,
    service: &'static str,
}

impl Outside {
    fn make(folder: &Path) -> Self {
        let unix = folder.join("other.sock");
        Self {
            tcp: TcpListener::bind(("127.0.0.1", 0)).unwrap(),
            udp: UdpSocket::bind(("127.0.0.1", 0)).unwrap(),
            _unix: UnixListener::bind(&unix).unwrap(),
            unix,
            service: a_service(),
        }
    }

    fn refused(&self) {
        let port = self.tcp.local_addr().unwrap();
        assert!(refused(TcpStream::connect(port)), "a TCP connect");
        let sender = UdpSocket::bind(("127.0.0.1", 0));
        assert!(refused(sender), "a UDP socket of its own");
        assert!(refused(self.udp.send_to(b"x", self.udp.local_addr().unwrap())), "a UDP send");
        assert!(refused(UnixStream::connect(&self.unix)), "a unix socket by its path");
        assert!(refused(Command::new("/usr/bin/true").status()), "starting a program");
        // SAFETY: a fork, whose child, if any, ends at once.
        let forked = unsafe { libc::fork() };
        if forked == 0 {
            // SAFETY: the child ends without running anything of the parent's.
            unsafe { libc::_exit(0) };
        }
        assert!(denied(forked), "a fork");
        assert!(!look_up(self.service), "looking up {}", self.service);
    }
}

/// The keeper's life, as the graphics process's keeper lives it, inside its plan.
fn keeper_lives() {
    let folder = folder();
    let socket = folder.join("host.keep");
    // SAFETY: umask only swaps this process's mask, and the old one is put back.
    let before = unsafe { libc::umask(0o077) };
    let listener = UnixListener::bind(&socket).unwrap();
    // SAFETY: as above, the mask from before back.
    unsafe { libc::umask(before) };
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let (qemu, qemu_end) = UnixStream::pair().unwrap();
    fs::write(folder.join("first"), "first").unwrap();
    fs::write(folder.join("second"), "second").unwrap();
    let held =
        [fs::File::open(folder.join("first")).unwrap(), fs::File::open(folder.join("second")).unwrap()];
    let mut log = fs::File::create(folder.join("host.out")).unwrap();
    fs::write(folder.join("sibling"), "").unwrap();
    let mut visitor = Command::new(env::current_exe().unwrap())
        .env(VISITOR_VARIABLE, &socket)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();

    let applied = macos::apply(&plans::keeper(&socket)).unwrap();
    assert_eq!(
        (applied.paths.as_slice(), applied.network, applied.programs),
        ([socket.clone()].as_slice(), false, false)
    );
    writeln!(log, "pvg-host: keeper: in its sandbox: {applied}").unwrap();
    visitor.stdin.take().unwrap().write_all(b"g").unwrap();
    let (stream, _) = listener.accept().unwrap();
    send_files(&stream, &[held[0].as_raw_fd(), held[1].as_raw_fd()]);
    let fed = receive_files(&stream);
    assert_eq!(read_all(fed.into_iter().next().unwrap()), "fed", "a file handed to it");
    assert!(visitor.wait().unwrap().success(), "the visitor got both files");
    let mut byte = [0u8];
    // SAFETY: one byte of room, a look that takes nothing and does not wait.
    let peek = |byte: &mut [u8; 1]| unsafe {
        libc::recv(qemu.as_raw_fd(), byte.as_mut_ptr().cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT)
    };
    assert_eq!(peek(&mut byte), -1, "QEMU's socket open and quiet");
    drop(qemu_end);
    assert_eq!(peek(&mut byte), 0, "QEMU has closed it");
    assert!(refused(fs::remove_file(folder.join("sibling"))), "a file beside its socket");
    let linked = env::temp_dir().join(folder.file_name().unwrap()).join("host.keep");
    if linked != socket {
        assert!(refused(fs::remove_file(&linked)), "its socket by a spelling through a link");
    }
    fs::remove_file(&socket).unwrap();
    writeln!(log, "pvg-host: keeper: done").unwrap();
}

/// Connects to the keeper when told, takes its two files, and hands it one.
fn visit(socket: &Path) {
    let mut go = [0u8];
    std::io::stdin().read_exact(&mut go).unwrap();
    let stream = UnixStream::connect(socket).unwrap();
    let files = receive_files(&stream);
    let texts: Vec<String> = files.into_iter().map(read_all).collect();
    assert_eq!(texts, ["first", "second"]);
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"fed").unwrap();
    drop(writer);
    send_files(&stream, &[reader.as_raw_fd()]);
}

fn keeper_refusals() {
    let folder = folder();
    let socket = folder.join("host.keep");
    let _listener = UnixListener::bind(&socket).unwrap();
    fs::write(folder.join("file"), "outside").unwrap();
    let outside = Outside::make(&folder);
    macos::apply(&plans::keeper(&socket)).unwrap();
    outside.refused();
    assert!(refused(fs::read(folder.join("file"))), "reading a file");
    assert!(refused(fs::read_dir(&folder)), "listing a folder");
    assert!(refused(fs::metadata(&socket)), "even its own socket's metadata");
    assert!(refused(fs::write(folder.join("file"), "x")), "writing a file");
    assert!(refused(fs::write(folder.join("new"), "x")), "making a file");
    assert!(refused(UnixListener::bind(folder.join("second.sock"))), "binding another socket");
    assert!(refused(UnixStream::connect(&socket)), "connecting to its own socket by path");
}

/// The folder as `test-sandbox.c` makes it: a name with the profile's own syntax in it, a file, a
/// folder beside it whose name begins with its name, and a link inside that leads out.
struct Shared {
    root: PathBuf,
    beside: PathBuf,
    outside: Outside,
}

fn shared() -> Shared {
    let folder = folder();
    let root = folder.join("Shared, \"Files\" (test)");
    let beside = folder.join("Shared, \"Files\" (test)-other");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&beside).unwrap();
    fs::write(root.join("sample"), "x").unwrap();
    fs::write(beside.join("file"), "beside").unwrap();
    std::os::unix::fs::symlink(beside.join("file"), root.join("link")).unwrap();
    Shared { root, beside, outside: Outside::make(&folder) }
}

fn file_descriptor(path: &Path, write: bool) -> fs::File {
    fs::File::options().read(true).write(write).open(path).unwrap()
}

/// What every mode refuses.
fn folder_refuses_the_rest(shared: &Shared) {
    let (root, beside) = (&shared.root, &shared.beside);
    assert!(refused(fs::read(beside.join("file"))), "a file beside it, its name's prefix shared");
    assert!(refused(fs::read(root.join("link"))), "a link that leads out");
    assert!(refused(fs::metadata(beside.join("file"))), "even its metadata");
    assert!(refused(fs::read_dir(beside)), "listing beside it");
    assert!(refused(fs::write(beside.join("file"), "x")), "writing beside it");
    assert!(refused(fs::write(beside.join("new"), "x")), "making a file beside it");
    assert!(refused(fs::remove_file(beside.join("file"))), "removing beside it");
    assert!(refused(fs::rename(root.join("sample"), beside.join("moved"))), "moving a file out");
    let file = file_descriptor(&root.join("sample"), false);
    let fd = file.as_raw_fd();
    let (name, value) = (c"org.example.test", b"x");
    // SAFETY: each call takes a descriptor this process holds and strings that end in a zero.
    unsafe {
        assert!(denied(libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), 1, 0, 0)), "an xattr");
        assert!(denied(libc::fchflags(fd, libc::UF_HIDDEN)), "flags");
        assert!(denied(libc::fchown(fd, libc::getuid(), libc::getgid())), "the owner");
        let root_fd = file_descriptor(root, false);
        assert!(denied(libc::fchmod(root_fd.as_raw_fd(), 0o755)), "the folder's own mode");
        assert!(denied(libc::futimens(root_fd.as_raw_fd(), std::ptr::null())), "the folder's own times");
        let beside_file = path_text(&beside.join("file"));
        assert!(denied(libc::chmod(beside_file.as_ptr(), 0o700)), "a mode beside it");
        assert!(denied(libc::utimes(beside_file.as_ptr(), std::ptr::null())), "times beside it");
    }
    shared.outside.refused();
}

fn folder_reads() -> Shared {
    let shared = shared();
    let applied = macos::apply(&plans::folder(&shared.root, Folder::ReadOnly)).unwrap();
    assert_eq!(applied.paths, std::slice::from_ref(&shared.root));
    assert_eq!(fs::read_to_string(shared.root.join("sample")).unwrap(), "x");
    let mut names: Vec<_> =
        fs::read_dir(&shared.root).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["link", "sample"]);
    shared
}

fn folder_read_only() {
    let shared = folder_reads();
    let root = &shared.root;
    assert!(refused(fs::OpenOptions::new().write(true).open(root.join("sample"))), "writing in it");
    assert!(refused(fs::write(root.join("new"), "x")), "making a file in it");
    assert!(refused(fs::remove_file(root.join("sample"))), "removing in it");
    assert!(refused(fs::create_dir(root.join("dir"))), "making a folder in it");
    let file = file_descriptor(&root.join("sample"), false);
    // SAFETY: a descriptor this process holds.
    unsafe {
        assert!(denied(libc::fchmod(file.as_raw_fd(), 0o700)), "a mode in it");
        assert!(denied(libc::fchmod(file.as_raw_fd(), 0o4700)), "a set-id bit");
    }
    folder_refuses_the_rest(&shared);
}

/// Writing, making, moving and removing below the folder, as every writable mode may.
fn folder_writes(root: &Path) -> fs::File {
    let file = file_descriptor(&root.join("sample"), true);
    assert_eq!(file.write_at_start(b"y"), 1);
    file.set_len(0).unwrap();
    file.sync_all().unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("dir/new"), "new").unwrap();
    fs::rename(root.join("dir/new"), root.join("renamed")).unwrap();
    fs::remove_dir(root.join("dir")).unwrap();
    fs::remove_file(root.join("renamed")).unwrap();
    file
}

trait WriteAt {
    fn write_at_start(&self, bytes: &[u8]) -> usize;
}

impl WriteAt for fs::File {
    fn write_at_start(&self, bytes: &[u8]) -> usize {
        std::os::unix::fs::FileExt::write_at(self, bytes, 0).unwrap()
    }
}

fn folder_writable() {
    let shared = shared();
    macos::apply(&plans::folder(&shared.root, Folder::Writable)).unwrap();
    let file = folder_writes(&shared.root);
    // SAFETY: a descriptor this process holds.
    unsafe {
        assert!(denied(libc::fchmod(file.as_raw_fd(), 0o700)), "a mode in it");
        assert!(denied(libc::futimens(file.as_raw_fd(), std::ptr::null())), "times in it");
        assert!(denied(libc::fchmod(file.as_raw_fd(), 0o4700)), "a set-id bit");
    }
    folder_refuses_the_rest(&shared);
    fs::remove_file(shared.root.join("sample")).unwrap();
}

fn folder_project() {
    let shared = shared();
    macos::apply(&plans::folder(&shared.root, Folder::Project)).unwrap();
    let file = folder_writes(&shared.root);
    // SAFETY: a descriptor this process holds.
    unsafe {
        assert_eq!(libc::fchmod(file.as_raw_fd(), 0o700), 0, "a mode in it");
        assert_eq!(libc::futimens(file.as_raw_fd(), std::ptr::null()), 0, "times in it");
        // The refusal of file-write-setugid takes the set-id bits out of a mode and lets the rest
        // be set: the call succeeds.
        assert_eq!(libc::fchmod(file.as_raw_fd(), 0o6750), 0, "a mode with set-id bits");
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o7777, 0o750, "without them");
    }
    folder_refuses_the_rest(&shared);
}

/// A service named in the plan is found, and no other.
fn services_by_name() {
    let names: Vec<&str> = SERVICES.into_iter().filter(|name| look_up(name)).collect();
    assert!(names.len() >= 2, "two services to tell apart: {names:?}");
    let plan = Plan { services: Services::Only(vec![names[0].to_owned()]), ..Plan::nothing() };
    assert_eq!(macos::apply(&plan).unwrap().services, 1);
    assert!(look_up(names[0]), "{}", names[0]);
    assert!(!look_up(names[1]), "{}", names[1]);
}

/// A plan that allows what it doesn't name still takes the network, programs and services away.
fn allowed_otherwise() {
    let folder = folder();
    fs::write(folder.join("file"), "outside").unwrap();
    let outside = Outside::make(&folder);
    let plan = Plan {
        otherwise: Otherwise::Allowed,
        rules: vec![Rule::deny(Access::AnyWrite, Place::Anywhere)],
        ..Plan::nothing()
    };
    macos::apply(&plan).unwrap();
    assert_eq!(fs::read_to_string(folder.join("file")).unwrap(), "outside");
    assert!(refused(fs::write(folder.join("file"), "x")));
    outside.refused();
}

/// A plan that can't be made is an error, and the process stays as it was.
fn errors_leave_it_as_it_was() {
    let folder = folder();
    fs::write(folder.join("file"), "outside").unwrap();
    let relative = plans::keeper(Path::new("host.keep"));
    assert!(matches!(macos::apply(&relative), Err(Error::Path(..))));
    let missing = plans::folder(&folder.join("none/at/all"), Folder::ReadOnly);
    assert!(matches!(macos::apply(&missing), Err(Error::Path(..))));
    let zero = Plan { services: Services::Only(vec!["a\0b".into()]), ..Plan::nothing() };
    assert!(matches!(macos::apply(&zero), Err(Error::ZeroByte)));
    assert_eq!(fs::read_to_string(folder.join("file")).unwrap(), "outside", "not in a sandbox");
    assert!(macos::wanted());
    // SAFETY: this child has one thread.
    unsafe { env::set_var(macos::VARIABLE, macos::OFF) };
    assert!(!macos::wanted());
}

/// Apple's public way, `sandbox_init` with a named profile, for the keeper. On macOS 27 the system
/// ends the process inside the call; if it ever returns, the keeper's steps are tried.
fn named_pure_computation() {
    let folder = folder();
    let socket = folder.join("host.keep");
    let listener = UnixListener::bind(&socket).unwrap();
    let (qemu, _qemu_end) = UnixStream::pair().unwrap();
    type Init = unsafe extern "C" fn(*const c_char, u64, *mut *mut c_char) -> i32;
    // SAFETY: looking names up; both are libSystem's, the first a function of this signature.
    let (init, name) = unsafe {
        let init = libc::dlsym(libc::RTLD_DEFAULT, c"sandbox_init".as_ptr());
        let name = libc::dlsym(libc::RTLD_DEFAULT, c"kSBXProfilePureComputation".as_ptr());
        assert!(!init.is_null() && !name.is_null());
        (mem::transmute::<*mut libc::c_void, Init>(init), name.cast::<c_char>())
    };
    let mut reason = std::ptr::null_mut();
    // SAFETY: the name is the library's own string, and SANDBOX_NAMED says it is a name.
    let done = unsafe { init(name, 1, &raw mut reason) };
    println!("named_pure_computation: sandbox_init returned {done}");
    let visitor = UnixStream::connect(&socket);
    println!("  connect from inside: {:?}", visitor.as_ref().map(|_| ()));
    if let Ok(visitor) = visitor {
        let (stream, _) = listener.accept().unwrap();
        send_files(&stream, &[qemu.as_raw_fd()]);
        println!("  passed a file: {}", receive_files(&visitor).len());
    }
    println!("  removed its socket: {:?}", fs::remove_file(&socket));
    process::exit(3);
}

/// For measuring what entering costs: the keeper's setup, then a plan or none, one line with
/// the time since the process started and the time of the call alone, and then it waits for its
/// standard input to end, so its memory can be read.
fn enter(plan: Option<fn(&Path) -> Plan>) {
    let started = Instant::now();
    let folder = folder();
    let socket = folder.join("host.keep");
    let _listener = UnixListener::bind(&socket).unwrap();
    let _pair = UnixStream::pair().unwrap();
    let applying = Instant::now();
    if let Some(plan) = plan {
        macos::apply(&plan(&socket)).unwrap();
    }
    let call = applying.elapsed();
    // SAFETY: both records are plain numbers, for which zero is a value.
    let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size = mem::size_of_val(&info) as i32;
    // SAFETY: the system fills at most `size` bytes of this process's own record.
    let got = unsafe {
        libc::proc_pidinfo(process::id() as i32, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
    };
    assert_eq!(got, size);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let since_start =
        now.as_micros() as i128 - (info.pbi_start_tvsec as i128 * 1_000_000 + info.pbi_start_tvusec as i128);
    let mut usage: libc::rusage_info_v2 = unsafe { mem::zeroed() };
    // SAFETY: the system fills a version 2 record of this process's use.
    let used =
        unsafe { libc::proc_pid_rusage(process::id() as i32, libc::RUSAGE_INFO_V2, (&raw mut usage).cast()) };
    assert_eq!(used, 0);
    println!(
        "entered since_start_us={since_start} main_us={} call_us={} footprint={} resident={}",
        started.elapsed().as_micros(),
        call.as_micros(),
        usage.ri_phys_footprint,
        usage.ri_resident_size
    );
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

fn folder_plan(root: &Path) -> Plan {
    plans::folder(root.parent().unwrap(), Folder::Project)
}

/// The graphics process's plan: Metal rules compile, cache folder is writable, everything
/// outside (arbitrary files, network, programs, foreign Mach services, metadata changes) is refused.
fn pvg_host_boundaries() {
    let folder = folder();
    let cache = folder.join("kosm-cache");
    let outside_file = folder.join("outside-secret");
    fs::create_dir(&cache).unwrap();
    fs::write(&outside_file, "secret").unwrap();
    let outside = Outside::make(&folder);

    let applied = macos::apply(&plans::pvg_host(std::slice::from_ref(&cache), &[], &[])).unwrap();
    assert!(!applied.network && !applied.programs);

    // Negative probes: outside files, /etc/passwd, network, fork/exec, foreign Mach service.
    outside.refused();
    assert!(refused(fs::read("/etc/passwd")), "reading /etc/passwd");
    if let Some(home) = env::var_os("HOME") {
        let ssh = PathBuf::from(home).join(".ssh");
        assert!(refused(fs::read_dir(&ssh)), "listing $HOME/.ssh");
    }
    assert!(refused(fs::read(&outside_file)), "reading outside cache");
    assert!(refused(fs::write(&outside_file, "x")), "writing outside cache");
    assert!(refused(fs::write(folder.join("new-outside"), "x")), "creating file outside cache");

    // Positive probes: reading/writing/creating/renaming/removing inside the allowed cache dir.
    let nested = cache.join("store/gen1");
    fs::create_dir_all(&nested).unwrap();
    let temp = nested.join("pipeline.tmp");
    let final_path = nested.join("pipeline.mtl4archive");
    fs::write(&temp, b"archive-bytes").unwrap();
    fs::rename(&temp, &final_path).unwrap();
    assert_eq!(fs::read(&final_path).unwrap(), b"archive-bytes");

    // Metadata mutations (xattr, flags, setuid) remain denied even inside the cache dir.
    let file = file_descriptor(&final_path, true);
    let fd = file.as_raw_fd();
    let (name, value) = (c"org.example.test", b"x");
    // SAFETY: `fd` is open and owned by `file`; `name` is NUL-terminated.
    unsafe {
        assert!(denied(libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), 1, 0, 0)), "xattr in cache");
        assert!(denied(libc::fchflags(fd, libc::UF_HIDDEN)), "flags in cache");
        assert_eq!(libc::futimens(fd, std::ptr::null()), 0, "mtime update in cache");
    }
    fs::remove_file(&final_path).unwrap();
}

/// The strict VMM plan: starts from `Plan::nothing()` and allows only unlinking explicitly
/// listed files (such as `vmm.sock` / `vmm.pid`). Reading `/etc/passwd`, creating or unlinking
/// other files in `/tmp`, TCP connect, `posix_spawn("/usr/bin/true")`, and foreign Mach service
/// lookup must all fail with `EPERM`.
fn vmm_strict_boundaries() {
    let folder = folder();
    let own_file = folder.join("vmm.pid");
    let other_file = folder.join("sibling.pid");
    fs::write(&own_file, "1234\n").unwrap();
    fs::write(&other_file, "5678\n").unwrap();
    let outside = Outside::make(&folder);

    let plan = plans::vmm_strict(&[own_file.as_path()]).unwrap();
    let applied = macos::apply(&plan).unwrap();
    assert_eq!(applied.otherwise, Otherwise::Refused);
    assert_eq!(applied.rules, 1);
    assert_eq!(applied.paths, std::slice::from_ref(&own_file));
    assert!(!applied.network && !applied.programs && applied.services == 0);

    // Negative probes: /etc/passwd, create/unlink another file in /tmp, TCP/UDP/Unix,
    // posix_spawn("/usr/bin/true"), fork, and foreign Mach service lookup.
    assert!(refused(fs::read("/etc/passwd")), "reading /etc/passwd");
    assert!(refused(fs::write(folder.join("created-inside-tmp"), "x")), "creating another file in /tmp");
    assert!(refused(fs::remove_file(&other_file)), "unlinking another file in /tmp");
    outside.refused();

    // Direct posix_spawn("/usr/bin/true") check in addition to Command::new.
    assert_posix_spawn_eperm();

    // Positive probe: unlinking own permitted file succeeds.
    fs::remove_file(&own_file).unwrap();
}

/// The out-of-process NAT helper plan (strict default: `allow_loopback = false`,
/// `allow_loopback_dns = false`): allows `/etc/resolv.conf`, pre-bound `hostfwd` `accept()` /
/// `recvfrom()`, outbound non-loopback IP networking, `getifaddrs()`, explicitly listed
/// `guestfwd` Unix sockets, and unlinking its own socket; denies new TCP/UDP/Unix binds,
/// IPv4/IPv6 localhost connections (including port 53), `/etc/passwd`, `$HOME`, other files /
/// Unix sockets, `posix_spawn`/fork, and Mach lookups (`com.apple.FSEvents`).
fn net_helper_boundaries() {
    let folder = folder();
    let own_sock = folder.join("net-sup.sock");
    let guestfwd_sock = folder.join("share.sock");
    let other_sock = folder.join("other.sock");
    let other_file = folder.join("sibling.txt");
    let _own_listener = UnixListener::bind(&own_sock).unwrap();
    let _guestfwd_listener = UnixListener::bind(&guestfwd_sock).unwrap();
    let _other_listener = UnixListener::bind(&other_sock).unwrap();
    fs::write(&other_file, "keep").unwrap();

    // Pre-bind hostfwd TCP/UDP sockets and queue a client connection/datagram BEFORE Seatbelt.
    let pre_tcp = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut pre_client = TcpStream::connect(pre_tcp.local_addr().unwrap()).unwrap();
    pre_client.write_all(b"ping").unwrap();
    let pre_udp = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let udp_sender = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    udp_sender.send_to(b"uping", pre_udp.local_addr().unwrap()).unwrap();

    // Independent IPv4 and IPv6 localhost listeners to prove outbound loopback denial.
    let lo_v4 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let lo_v6 = TcpListener::bind(("::1", 0)).unwrap();

    let plan = plans::net_helper(&[own_sock.as_path()], &[guestfwd_sock.as_path()]).unwrap();
    let applied = macos::apply(&plan).unwrap();
    assert_eq!(applied.otherwise, Otherwise::Refused);
    assert!(applied.network && !applied.programs && applied.services == 0);

    // Positive probes: /etc/resolv.conf, pre-bound TCP accept+echo, pre-bound UDP recvfrom,
    // guestfwd Unix connect, getifaddrs(), and unlinking own socket.
    let _resolv = fs::read_to_string("/etc/resolv.conf").expect("reading /etc/resolv.conf");
    let (mut accepted, _) = pre_tcp.accept().expect("pre-bound TCP hostfwd accept inside Seatbelt");
    let mut buf = [0u8; 4];
    accepted.read_exact(&mut buf).expect("read from pre-bound accepted TCP stream");
    assert_eq!(&buf, b"ping");
    accepted.write_all(b"pong").expect("write to pre-bound accepted TCP stream");
    pre_client.read_exact(&mut buf).expect("client read reply from pre-bound TCP hostfwd");
    assert_eq!(&buf, b"pong");

    let mut ubuf = [0u8; 8];
    let (ulen, _) = pre_udp.recv_from(&mut ubuf).expect("pre-bound UDP hostfwd recvfrom inside Seatbelt");
    assert_eq!(&ubuf[..ulen], b"uping");

    let _guestfwd_stream = UnixStream::connect(&guestfwd_sock).expect("guestfwd UnixStream::connect");
    let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `ifa` receives the linked list allocated by `getifaddrs`, freed immediately below.
    let rc = unsafe { libc::getifaddrs(&raw mut ifa) };
    assert_eq!(rc, 0, "getifaddrs() must succeed: {}", std::io::Error::last_os_error());
    assert!(!ifa.is_null());
    // SAFETY: `ifa` was just allocated by `getifaddrs`.
    unsafe { libc::freeifaddrs(ifa) };

    // Negative probes: binding new TCP/UDP sockets, connecting to 127.0.0.1 / ::1 (including :53),
    // /etc/passwd, $HOME, other file unlink, other Unix socket connect/bind, posix_spawn, fork, Mach.
    assert!(refused(TcpListener::bind(("127.0.0.1", 0))), "binding new TCP 127.0.0.1:0");
    assert!(refused(TcpListener::bind(("0.0.0.0", 0))), "binding new TCP 0.0.0.0:0");
    assert!(refused(UdpSocket::bind(("127.0.0.1", 0))), "binding new UDP 127.0.0.1:0");
    assert!(refused(UdpSocket::bind(("0.0.0.0", 0))), "binding new UDP 0.0.0.0:0");
    assert!(refused(TcpStream::connect(lo_v4.local_addr().unwrap())), "connecting to 127.0.0.1:<port>");
    assert!(refused(TcpStream::connect(lo_v6.local_addr().unwrap())), "connecting to [::1]:<port>");
    assert!(refused(TcpStream::connect(("127.0.0.1", 53))), "connecting to 127.0.0.1:53 when dns=false");
    assert!(refused(TcpStream::connect(("::1", 53))), "connecting to [::1]:53 when dns=false");
    assert!(refused(fs::read("/etc/passwd")), "reading /etc/passwd");
    if let Some(home) = env::var_os("HOME") {
        assert!(refused(fs::read_dir(PathBuf::from(home))), "listing $HOME");
    }
    assert!(refused(fs::remove_file(&other_file)), "unlinking another file");
    assert!(refused(UnixStream::connect(&other_sock)), "connecting to non-guestfwd Unix socket");
    assert!(refused(UnixListener::bind(folder.join("new.sock"))), "binding a new Unix socket");
    assert_posix_spawn_eperm();
    // SAFETY: fork child exits immediately without running Rust destructors.
    let forked = unsafe { libc::fork() };
    if forked == 0 {
        // SAFETY: child exits directly.
        unsafe { libc::_exit(0) };
    }
    assert!(denied(forked), "fork");
    assert_eq!(
        look_up_status("com.apple.FSEvents"),
        BOOTSTRAP_NOT_PRIVILEGED,
        "Mach lookup of com.apple.FSEvents must be denied"
    );

    fs::remove_file(&own_sock).expect("unlinking permitted net-sup.sock");
}

/// Verifies `plans::net_helper_with_policy(..., allow_loopback = false, allow_loopback_dns = true)`
/// plus pre-bound UDP `hostfwd` port exemption: port 53 on `127.0.0.1` / `::1` is NOT blocked by
/// Seatbelt (`!= EPERM`), pre-bound UDP reply succeeds, while all non-53 localhost ports and all
/// new binds still fail with `EPERM`.
fn net_helper_loopback_dns_boundaries() {
    let folder = folder();
    let own_sock = folder.join("net-sup.sock");
    let guestfwd_sock = folder.join("share.sock");
    let other_sock = folder.join("other.sock");
    let _own_listener = UnixListener::bind(&own_sock).unwrap();
    let _guestfwd_listener = UnixListener::bind(&guestfwd_sock).unwrap();
    let _other_listener = UnixListener::bind(&other_sock).unwrap();

    let lo_v4 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let lo_v6 = TcpListener::bind(("::1", 0)).unwrap();
    let pre_udp = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let pre_udp_port = pre_udp.local_addr().unwrap().port();
    let udp_client = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    udp_client.send_to(b"ask", pre_udp.local_addr().unwrap()).unwrap();

    let plan = plans::net_helper_with_policy(&[own_sock.as_path()], &[guestfwd_sock.as_path()], false, true)
        .unwrap()
        .with_net_helper_udp_hostfwd_ports(&[pre_udp_port]);
    macos::apply(&plan).unwrap();

    // Non-53 localhost ports and new binds MUST still fail with EPERM.
    assert!(refused(TcpListener::bind(("127.0.0.1", 0))), "binding TCP 127.0.0.1:0");
    assert!(refused(TcpListener::bind(("0.0.0.0", 0))), "binding TCP 0.0.0.0:0");
    assert!(refused(TcpStream::connect(lo_v4.local_addr().unwrap())), "non-53 127.0.0.1 connect");
    assert!(refused(TcpStream::connect(lo_v6.local_addr().unwrap())), "non-53 [::1] connect");

    // Loopback port 53 must NOT be refused with EPERM by Seatbelt.
    assert!(!refused(TcpStream::connect(("127.0.0.1", 53))), "127.0.0.1:53 must not return EPERM");
    assert!(!refused(TcpStream::connect(("::1", 53))), "[::1]:53 must not return EPERM");

    // Pre-bound UDP hostfwd recvfrom + reply to localhost client succeeds.
    let mut buf = [0u8; 8];
    let (n, peer) = pre_udp.recv_from(&mut buf).expect("pre-bound UDP recvfrom");
    assert_eq!(&buf[..n], b"ask");
    pre_udp.send_to(b"ans", peer).expect("pre-bound UDP reply");
    let (n2, _) = udp_client.recv_from(&mut buf).expect("client recv UDP hostfwd reply");
    assert_eq!(&buf[..n2], b"ans");

    // Unix socket confinement remains intact.
    let _g = UnixStream::connect(&guestfwd_sock).expect("guestfwd Unix connect");
    assert!(refused(UnixStream::connect(&other_sock)), "non-guestfwd Unix connect");
    fs::remove_file(&own_sock).expect("unlinking permitted net-sup.sock");
}

#[repr(C)]
struct AudioComponentDescription {
    component_type: u32,
    component_sub_type: u32,
    component_manufacturer: u32,
    component_flags: u32,
    component_flags_mask: u32,
}

type AudioComponentFindNextFn =
    unsafe extern "C" fn(*mut libc::c_void, *const AudioComponentDescription) -> *mut libc::c_void;
type AudioComponentInstanceNewFn = unsafe extern "C" fn(*mut libc::c_void, *mut *mut libc::c_void) -> i32;
type AudioUnitLifecycleFn = unsafe extern "C" fn(*mut libc::c_void) -> i32;

fn load_audio_toolbox() -> (
    AudioComponentFindNextFn,
    AudioComponentInstanceNewFn,
    AudioUnitLifecycleFn,
    AudioUnitLifecycleFn,
    AudioUnitLifecycleFn,
) {
    // SAFETY: dlopen loads Apple's system AudioToolbox framework before sandbox entry.
    let handle = unsafe {
        libc::dlopen(
            c"/System/Library/Frameworks/AudioToolbox.framework/AudioToolbox".as_ptr(),
            libc::RTLD_LAZY | libc::RTLD_LOCAL,
        )
    };
    assert!(!handle.is_null(), "dlopen AudioToolbox.framework failed");
    // SAFETY: each symbol is part of AudioToolbox's stable C ABI.
    unsafe {
        let find = libc::dlsym(handle, c"AudioComponentFindNext".as_ptr());
        let new = libc::dlsym(handle, c"AudioComponentInstanceNew".as_ptr());
        let init = libc::dlsym(handle, c"AudioUnitInitialize".as_ptr());
        let uninit = libc::dlsym(handle, c"AudioUnitUninitialize".as_ptr());
        let dispose = libc::dlsym(handle, c"AudioComponentInstanceDispose".as_ptr());
        assert!(
            !find.is_null() && !new.is_null() && !init.is_null() && !uninit.is_null() && !dispose.is_null(),
            "missing AudioToolbox symbols"
        );
        (
            mem::transmute::<*mut libc::c_void, AudioComponentFindNextFn>(find),
            mem::transmute::<*mut libc::c_void, AudioComponentInstanceNewFn>(new),
            mem::transmute::<*mut libc::c_void, AudioUnitLifecycleFn>(init),
            mem::transmute::<*mut libc::c_void, AudioUnitLifecycleFn>(uninit),
            mem::transmute::<*mut libc::c_void, AudioUnitLifecycleFn>(dispose),
        )
    }
}

/// The out-of-process CoreAudio helper plan: allows real `DefaultOutput` AudioUnit discovery,
/// instantiation, initialization, and teardown plus unlinking its own sockets; denies `/etc/passwd`,
/// arbitrary file writes/unlinks, TCP/UDP/Unix networking, `posix_spawn`/fork, and foreign Mach
/// services (`com.apple.FSEvents`, `com.apple.WindowServer`).
fn audio_helper_boundaries() {
    let folder = folder();
    let own_sock = folder.join("audio-sup.sock");
    let other_file = folder.join("sibling.txt");
    let _own_listener = UnixListener::bind(&own_sock).unwrap();
    fs::write(&other_file, "keep").unwrap();
    let outside = Outside::make(&folder);
    let (find_next, inst_new, unit_init, unit_uninit, inst_dispose) = load_audio_toolbox();

    let plan = plans::audio_helper(&[own_sock.as_path()]).unwrap();
    let applied = macos::apply(&plan).unwrap();
    assert_eq!(applied.otherwise, Otherwise::Refused);
    assert!(!applied.network && !applied.programs && applied.services == 0);

    // Positive probes: real macOS CoreAudio DefaultOutput AudioUnit init/uninit/dispose
    // without starting playback (zero noise), CoreAudio Mach lookup, and own socket unlink.
    let desc = AudioComponentDescription {
        component_type: u32::from_be_bytes(*b"auou"),
        component_sub_type: u32::from_be_bytes(*b"def "),
        component_manufacturer: u32::from_be_bytes(*b"appl"),
        component_flags: 0,
        component_flags_mask: 0,
    };
    // SAFETY: `desc` is valid and `unit` receives the AudioComponentInstance handle.
    unsafe {
        let comp = find_next(std::ptr::null_mut(), &raw const desc);
        assert!(!comp.is_null(), "AudioComponentFindNext(DefaultOutput) must succeed");
        let mut unit: *mut libc::c_void = std::ptr::null_mut();
        let rc = inst_new(comp, &raw mut unit);
        assert_eq!(rc, 0, "AudioComponentInstanceNew failed with OSStatus {rc}");
        assert!(!unit.is_null());
        let rc = unit_init(unit);
        assert_eq!(rc, 0, "AudioUnitInitialize failed with OSStatus {rc}");
        let rc = unit_uninit(unit);
        assert_eq!(rc, 0, "AudioUnitUninitialize failed with OSStatus {rc}");
        let rc = inst_dispose(unit);
        assert_eq!(rc, 0, "AudioComponentInstanceDispose failed with OSStatus {rc}");
    }
    assert!(look_up("com.apple.audio.AudioComponentRegistrar"), "AudioComponentRegistrar lookup");
    assert!(look_up("com.apple.audio.audiohald"), "audiohald lookup");

    // Negative probes: /etc/passwd, file write/unlink, TCP/UDP/Unix network, fork/exec,
    // posix_spawn, and foreign Mach services.
    assert!(refused(fs::read("/etc/passwd")), "reading /etc/passwd");
    assert!(refused(fs::write(folder.join("created"), "x")), "creating an arbitrary file");
    assert!(refused(fs::remove_file(&other_file)), "unlinking another file");
    outside.refused();
    assert_posix_spawn_eperm();
    assert_eq!(
        look_up_status("com.apple.FSEvents"),
        BOOTSTRAP_NOT_PRIVILEGED,
        "Mach lookup of com.apple.FSEvents must be denied"
    );
    assert_eq!(
        look_up_status("com.apple.WindowServer"),
        BOOTSTRAP_NOT_PRIVILEGED,
        "Mach lookup of com.apple.WindowServer must be denied"
    );

    fs::remove_file(&own_sock).expect("unlinking permitted audio-sup.sock");
}

const CASES: [(&str, fn()); 13] = [
    ("keeper_lives", keeper_lives),
    ("keeper_refusals", keeper_refusals),
    ("folder_read_only", folder_read_only),
    ("folder_writable", folder_writable),
    ("folder_project", folder_project),
    ("services_by_name", services_by_name),
    ("allowed_otherwise", allowed_otherwise),
    ("errors_leave_it_as_it_was", errors_leave_it_as_it_was),
    ("pvg_host_boundaries", pvg_host_boundaries),
    ("vmm_strict_boundaries", vmm_strict_boundaries),
    ("net_helper_boundaries", net_helper_boundaries),
    ("net_helper_loopback_dns_boundaries", net_helper_loopback_dns_boundaries),
    ("audio_helper_boundaries", audio_helper_boundaries),
];

/// Not run as cases: the measurements' children, and Apple's named profile.
fn other(case: &str) -> Option<fn()> {
    match case {
        "enter_none" => Some(|| enter(None)),
        "enter_keeper" => Some(|| enter(Some(plans::keeper))),
        "enter_folder" => Some(|| enter(Some(folder_plan))),
        "named_pure_computation" => Some(named_pure_computation),
        _ => None,
    }
}

fn run(idx: usize, name: &str) -> process::ExitStatus {
    // Keep the temp directory short so resolved Unix socket paths stay well under macOS SUN_LEN (104).
    let folder = env::temp_dir().join(format!("ghj-{}-{idx}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    let done = Command::new(env::current_exe().unwrap())
        .env(CASE_VARIABLE, name)
        .env(FOLDER_VARIABLE, &folder)
        .status()
        .unwrap();
    let _ = fs::remove_dir_all(&folder);
    done
}

pub fn main() {
    if let Some(socket) = env::var_os(VISITOR_VARIABLE) {
        visit(Path::new(&socket));
        return;
    }
    if let Ok(case) = env::var(CASE_VARIABLE) {
        let run = CASES.iter().find(|(name, _)| *name == case).map(|(_, run)| *run).or_else(|| other(&case));
        run.expect("a known case")();
        return;
    }
    let mut failed = Vec::new();
    for (idx, (name, _)) in CASES.iter().enumerate() {
        let done = run(idx, name);
        println!("{name} ... {}", if done.success() { "ok" } else { "FAILED" });
        if !done.success() {
            failed.push(*name);
        }
    }
    if env::var_os(NAMED_VARIABLE).is_some() {
        use std::os::unix::process::ExitStatusExt;
        let done = run(CASES.len(), "named_pure_computation");
        let killed = done.signal() == Some(libc::SIGKILL);
        println!("named_pure_computation ... {}", if killed { "ended by the system" } else { "returned" });
        if done.success() {
            failed.push("named_pure_computation");
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}
