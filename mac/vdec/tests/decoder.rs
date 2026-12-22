// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The decoder's command line and the operations its sandbox must refuse.
#![cfg(target_os = "macos")]

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

#[test]
fn usage_is_the_original_line_and_exit_status_even_with_the_sandbox_off() {
    let long = "x".repeat(104);
    for args in [&[][..], &["--help"], &["--socket"], &["--socket", &long]] {
        let output = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"))
            .arg0("a decoder")
            .args(args)
            .env("GUESTHOUSE_JAIL", "off")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, b"usage: a decoder --socket /path/to/vdec.sock\n");
    }
}

/// In its sandbox, and with nobody to stop it: it waits for a socket that never comes.
#[test]
fn the_decoder_ends_with_the_vmm_it_is_given() {
    let start = |vmm: u32| {
        let socket = env::temp_dir().join(format!("vdec-none-{}.sock", std::process::id()));
        Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"))
            .arg("--socket")
            .arg(socket)
            .arg(format!("--vmm-pid={vmm}"))
            .stdin(Stdio::null())
            .spawn()
            .unwrap()
    };
    let ends = |decoder: &mut std::process::Child| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = decoder.try_wait().unwrap() {
                return Some(status);
            }
            sleep(Duration::from_millis(20));
        }
        let _ = decoder.kill();
        let _ = decoder.wait();
        None
    };
    let mut vmm = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    let mut decoder = start(vmm.id());
    sleep(Duration::from_millis(500));
    let stayed = decoder.try_wait().unwrap().is_none();
    vmm.kill().unwrap();
    // Before the VMM is collected: its end counts, not its parent's care.
    let ended = ends(&mut decoder);
    vmm.wait().unwrap();
    assert!(stayed, "it ended while the VMM ran");
    assert!(ended.expect("it stayed after the VMM").success());

    assert!(ends(&mut start(vmm.id())).expect("it waits for a VMM that has gone").success());
}

#[test]
fn decoder_sandbox() {
    const CASE: &str = "VDEC_TEST_CASE";
    if let Ok(case) = env::var(CASE) {
        let home = env::home_dir().unwrap();
        let private = home.join("private");
        let socket = home.join("vdec.sock");
        let other = home.join("other.sock");
        let _qemu = UnixListener::bind(&socket).unwrap();
        let _other = UnixListener::bind(&other).unwrap();
        let tcp = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = tcp.local_addr().unwrap();
        fs::File::create_new(&private).unwrap();

        guesthouse_helper_mac::jail::decode(&socket);
        UnixStream::connect(&socket).unwrap();
        let error = match case.as_str() {
            "home" => fs::File::open(private).unwrap_err(),
            "write" => fs::File::create_new(home.parent().unwrap().join("outside")).unwrap_err(),
            "unix" => UnixStream::connect(other).unwrap_err(),
            "tcp" => TcpStream::connect(address).unwrap_err(),
            "exec" => Command::new("/usr/bin/true").status().unwrap_err(),
            // The process that started this one is another process: no signal reaches it.
            // SAFETY: a signal that a process ignores unless it asked for it.
            "signal" => match unsafe { libc::kill(libc::getppid(), libc::SIGURG) } {
                0 => panic!("a signal to the parent was allowed"),
                _ => std::io::Error::last_os_error(),
            },
            _ => panic!("unknown case"),
        };
        assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{case}: {error}");
        return;
    }

    // Each child gets its own home folder and enters the sandbox once.
    for case in ["home", "write", "unix", "tcp", "exec", "signal"] {
        let folder = env::temp_dir().join(format!("vdec-{}-{case}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let home = folder.join("home");
        fs::create_dir(&home).unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "decoder_sandbox", "--nocapture"])
            .env_remove("GUESTHOUSE_JAIL")
            .env(CASE, case)
            .env("HOME", home)
            .output()
            .unwrap();
        fs::remove_dir_all(folder).unwrap();
        assert!(output.status.success(), "{case}: {output:?}");
        assert!(output.stderr.is_empty(), "{case}: {output:?}");
        println!("refused {case}");
    }
}

unsafe extern "C" {
    fn sandbox_check(pid: libc::pid_t, operation: *const libc::c_char, kind: libc::c_int, ...)
    -> libc::c_int;
}

#[test]
fn only_development_builds_honor_the_decoder_sandbox_override() {
    for off in [false, true] {
        let path = env::temp_dir().join(format!("vdec-{}-{off}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"));
        command.env_remove("GUESTHOUSE_JAIL");
        if off {
            command.env("GUESTHOUSE_JAIL", "off");
        }
        let mut child = command.arg("--socket").arg(&path).stderr(Stdio::piped()).spawn().unwrap();
        let mut socket = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one live listener and one entry for poll. A null operation asks only about confinement.
        let ready = unsafe { libc::poll(&raw mut socket, 1, 5000) };
        let confined = unsafe { sandbox_check(child.id().cast_signed(), std::ptr::null(), 0) };
        let _ = child.kill();
        let output = child.wait_with_output().unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(ready, 1, "{output:?}");
        let disabled = off && cfg!(debug_assertions);
        assert_eq!(confined, i32::from(!disabled));
        let said = String::from_utf8(output.stderr).unwrap();
        let opt_out = "guesthouse-vdec: running without a sandbox (GUESTHOUSE_JAIL=off)\n";
        assert_eq!(said.starts_with(opt_out), disabled, "{said}");
        assert_eq!(said.matches("without a sandbox").count(), usize::from(disabled), "{said}");
    }
}

/// What the confined decoder may not do to the rest of the Mac, asked of the running program.
#[test]
fn the_confined_decoder_cannot_reach_other_processes_the_pasteboard_or_the_users_files() {
    const NO_REPORT: libc::c_int = 0x4000_0000;
    const PATH: libc::c_int = 1;
    const GLOBAL_NAME: libc::c_int = 2;
    let guest = Guest::start("reach");
    let pid = guest.child.id().cast_signed();
    let home = std::ffi::CString::new(
        env::home_dir().unwrap().join("Documents").into_os_string().into_encoded_bytes(),
    );
    let home = home.unwrap();
    // SAFETY: each call names an operation and, where its filter takes one, a string that ends in a zero.
    let refused = |operation: &std::ffi::CStr, kind: libc::c_int, what: &std::ffi::CStr| unsafe {
        sandbox_check(pid, operation.as_ptr(), kind | NO_REPORT, what.as_ptr()) != 0
    };
    for operation in [c"lsopen", c"job-creation", c"appleevent-send", c"device-microphone", c"device-camera"]
    {
        assert!(refused(operation, 0, c""), "{operation:?}");
    }
    for name in [
        c"com.apple.pasteboard.1",
        c"com.apple.cfprefsd.agent",
        c"com.apple.securityd",
        c"com.apple.windowserver.active",
        c"com.apple.tccd",
        c"guesthouse.unknown",
    ] {
        assert!(refused(c"mach-lookup", GLOBAL_NAME, name), "{name:?}");
    }
    assert!(refused(c"file-read-data", PATH, c"/private/etc/hosts"));
    assert!(refused(c"file-read-data", PATH, &home));
    let temporary = env::temp_dir().canonicalize().unwrap().join("a program's file");
    let temporary = std::ffi::CString::new(temporary.into_os_string().into_encoded_bytes()).unwrap();
    for elsewhere in [c"/Users/Shared/a file", c"/Volumes/A Disk/a file", temporary.as_c_str()] {
        assert!(refused(c"file-read-data", PATH, elsewhere), "{elsewhere:?}");
    }
    assert!(!refused(c"file-read-data", PATH, c"/System/Library/CoreServices/SystemVersion.plist"));
    assert!(refused(c"file-write-create", PATH, c"/private/tmp/guesthouse-vdec-test"));
    assert!(refused(c"network-outbound", 0, c""));
    // The system's decoder service, which the picture comes from, stays in reach.
    assert!(!refused(c"mach-lookup", GLOBAL_NAME, c"com.apple.coremedia.videodecoder"));
    // A signal to another process: the decoder's own kill() says so, see decoder_sandbox.
    guest.end();
}

#[test]
fn vdec_service_flag_allows_only_that_vm_mach_service_in_sandbox() {
    const NO_REPORT: libc::c_int = 0x4000_0000;
    const GLOBAL_NAME: libc::c_int = 2;
    let path = env::temp_dir().join(format!("vdec-svc-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"))
        .args(["--socket"])
        .arg(&path)
        .args(["--vdec-service", "guesthouse.vm42.vdec"])
        .env_remove("GUESTHOUSE_JAIL")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _stream = Guest::accept(&listener);
    let pid = child.id().cast_signed();
    // SAFETY: sandbox_check queries the confined child's Seatbelt policy.
    let confined = unsafe { sandbox_check(pid, std::ptr::null(), 0) };
    assert_eq!(confined, 1, "decoder with --vdec-service must remain sandboxed");
    let refused = |name: &std::ffi::CStr| unsafe {
        sandbox_check(pid, c"mach-lookup".as_ptr(), GLOBAL_NAME | NO_REPORT, name.as_ptr()) != 0
    };
    assert!(!refused(c"com.apple.coremedia.videodecoder"));
    assert!(!refused(c"guesthouse.vm42.vdec"));
    assert!(refused(c"guesthouse.other.vdec"));
    assert!(refused(c"com.apple.pasteboard.1"));
    assert!(refused(c"com.apple.windowserver.active"));
    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_file(path);
}

#[test]
fn without_its_sandbox_the_decoder_does_not_run() {
    // A socket in a folder that is not there cannot be named in the sandbox's rules.
    let path = env::temp_dir().join(format!("vdec-none-{}/vdec.sock", std::process::id()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"))
        .arg("--socket")
        .arg(&path)
        .env_remove("GUESTHOUSE_JAIL")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() && started.elapsed().as_secs() < 3 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    let said = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert!(said.starts_with("guesthouse-vdec: no sandbox, no video decode: "), "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");
}

#[test]
fn the_guest_and_host_share_the_wire_format() {
    assert_eq!(
        include_str!("../vdec_proto.h"),
        include_str!("../../../guest/drivers/windows-pvg/ruxnmft/vdec_proto.h")
    );
}

#[test]
fn display_order_and_compression_are_negotiated_per_session() {
    use std::io::{Read, Write};
    use std::time::Duration;

    let path = env::temp_dir().join(format!("vdec-open-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    let mut child =
        Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec")).arg("--socket").arg(&path).spawn().unwrap();
    let mut poll = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: listener owns the descriptor for the whole call.
    let ready = unsafe { libc::poll(&raw mut poll, 1, 5000) };
    fs::remove_file(path).unwrap();
    assert_eq!(ready, 1);
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut request = |command: u32, session: u32, extra: u32, expected: u32| {
        let message = [0x43454456, command, session, 0, 0, 0, 0, 0, extra];
        stream.write_all(&message.map(u32::to_le_bytes).concat()).unwrap();
        let mut reply = [0u8; 36];
        stream.read_exact(&mut reply).unwrap();
        let word = |n: usize| u32::from_le_bytes(reply[4 * n..4 * n + 4].try_into().unwrap());
        assert_eq!((word(0), word(1), word(3)), (0x43454456, expected, 0));
        (word(2), word(8))
    };
    let (legacy, old) = request(1, 0, 1, 0x81);
    let (ordered, features) = request(1, 0x80000003, 2, 0x81);
    assert_eq!((old, features), (0, 3));
    assert_ne!(legacy, ordered);
    assert_eq!(request(5, ordered, 0, 0x83).0, ordered);
    assert_eq!(request(3, ordered, 0, 0x83).0, ordered);
    assert_eq!(request(4, ordered, 0, 0x83).0, ordered);
    assert_eq!(request(4, legacy, 0, 0x83).0, legacy);
    // An unsupported command ends in ERR. Close the session after the reply
    // and repeat beyond the host's 16 slots to check that they are reusable.
    for _ in 0..20 {
        let (id, _) = request(1, 0, 1, 0x81);
        assert_eq!(request(u32::MAX, id, 0, 0x84).0, id);
        assert_eq!(request(4, id, 0, 0x83).0, id);
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

/// The guest's end of a decoder's connection: the listener QEMU would be, and one accepted stream.
struct Guest {
    listener: UnixListener,
    stream: UnixStream,
    child: std::process::Child,
}

/// What came back for one request: the reply's command, session, presentation time and extra, after
/// any frames.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Reply {
    command: u32,
    session: u32,
    time: u64,
    extra: u32,
}

impl Guest {
    fn start(name: &str) -> Self {
        let path = env::temp_dir().join(format!("vdec-{name}-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"))
            .arg("--socket")
            .arg(&path)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stream = Self::accept(&listener);
        Self { listener, stream, child }
    }

    fn accept(listener: &UnixListener) -> UnixStream {
        let mut poll = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: the listener owns the descriptor for the whole call.
        assert_eq!(unsafe { libc::poll(&raw mut poll, 1, 5000) }, 1, "the decoder did not connect");
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(20))).unwrap();
        stream
    }

    fn request(&mut self, command: u32, session: u32, time: u64, extra: u32, payload: &[u8]) -> Reply {
        use std::io::{Read, Write};
        let length = u32::try_from(payload.len()).unwrap();
        let header = [0x43454456, command, session, length, time as u32, (time >> 32) as u32, 0, 0, extra];
        self.stream.write_all(&header.map(u32::to_le_bytes).concat()).unwrap();
        self.stream.write_all(payload).unwrap();
        loop {
            let mut reply = [0u8; 36];
            self.stream.read_exact(&mut reply).unwrap();
            let word = |n: usize| u32::from_le_bytes(reply[4 * n..4 * n + 4].try_into().unwrap());
            assert_eq!(word(0), 0x43454456);
            let mut frame = vec![0; word(3) as usize];
            self.stream.read_exact(&mut frame).unwrap();
            if !matches!(word(1), 0x82 | 0x85) {
                let time = u64::from(word(4)) | u64::from(word(5)) << 32;
                return Reply { command: word(1), session: word(2), time, extra: word(8) };
            }
        }
    }

    /// Ends the decoder and returns what it wrote to its log.
    fn end(mut self) -> String {
        use std::io::Read;
        let mut said = String::new();
        let mut log = self.child.stderr.take().unwrap();
        let _ = self.child.kill();
        log.read_to_string(&mut said).unwrap();
        said
    }
}

/// A test that fails must not leave its decoder behind: it would hold this program's output open.
impl Drop for Guest {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.listener.local_addr().unwrap().as_pathname().unwrap());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const OPEN: u32 = 1;
const DECODE: u32 = 2;
const FLUSH: u32 = 3;
const CLOSE: u32 = 4;
const OK: u32 = 0x81;
const DONE: u32 = 0x83;
const ERR: u32 = 0x84;
const H264: u32 = 1;

#[test]
fn an_open_with_reset_ends_the_sessions_an_owner_left_without_close() {
    let mut guest = Guest::start("reset");
    // A program that was ended sent no CLOSE; sixteen of them took every session there is.
    let left: Vec<u32> = (0..16).map(|_| guest.request(OPEN, 0, 0, H264, &[]).session).collect();
    assert_eq!(guest.request(OPEN, 0, 0, H264, &[]), Reply { command: ERR, session: 0, time: 0, extra: 1 });
    // The next owner of the port says that it is one: display order, reset.
    let mark = 0x1122_3344_5566_7788;
    let opened = guest.request(OPEN, 1 | 4, mark, H264, &[]);
    assert_eq!((opened.command, opened.time, opened.extra), (OK, mark, 1 | 4));
    for session in left {
        assert_eq!(
            guest.request(FLUSH, session, 0, 0, &[]),
            Reply { command: ERR, session, time: 0, extra: 2 }
        );
    }
    assert_eq!(guest.request(FLUSH, opened.session, 0, 0, &[]).command, DONE);
    // Without the flag an OPEN leaves the others alone and answers as an older decoder did.
    let second = guest.request(OPEN, 0, mark, H264, &[]);
    assert_eq!((second.command, second.time, second.extra), (OK, 0, 0));
    assert_eq!(guest.request(FLUSH, opened.session, 0, 0, &[]).command, DONE);
    guest.end();
}

/// Bits of a parameter set, most significant first.
#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn u(mut self, count: u32, value: u32) -> Self {
        self.0.extend((0..count).rev().map(|bit| value >> bit & 1 == 1));
        self
    }

    fn ue(self, value: u32) -> Self {
        let length = 32 - (value + 1).leading_zeros();
        self.u(length - 1, 0).u(length, value + 1)
    }

    /// The NAL unit behind a start code: header, payload with its stop bit, and the bytes that keep
    /// a start code from appearing inside.
    fn unit(mut self, header: u8) -> Vec<u8> {
        self.0.push(true);
        let mut unit = vec![0, 0, 0, 1, header];
        let mut zeros = 0;
        for byte in self.0.chunks(8) {
            let value =
                byte.iter().enumerate().fold(0u8, |value, (at, bit)| value | u8::from(*bit) << (7 - at));
            if zeros >= 2 && value <= 3 {
                unit.push(3);
                zeros = 0;
            }
            zeros = if value == 0 { zeros + 1 } else { 0 };
            unit.push(value);
        }
        unit
    }
}

/// H.264 Baseline parameter sets for a picture of `width` x `height` (multiples of 16), level 5.1.
fn parameter_sets(width: u32, height: u32) -> Vec<u8> {
    let sequence = Bits::default().u(8, 66).u(8, 0xc0).u(8, 51).ue(0).ue(0).ue(2).ue(1).u(1, 0);
    let sequence = sequence.ue(width / 16 - 1).ue(height / 16 - 1).u(1, 1).u(1, 1).u(1, 0).u(1, 0);
    let picture = Bits::default().ue(0).ue(0).u(1, 0).u(1, 0).ue(0).ue(0).ue(0).u(1, 0).u(2, 0);
    let picture = picture.ue(0).ue(0).ue(0).u(1, 0).u(1, 0).u(1, 0);
    [sequence.unit(0x67), picture.unit(0x68)].concat()
}

/// A slice that no decoder decodes: the answer says whether one was there to try.
const SLICE: &[u8] = &[0, 0, 1, 0x65, 0x88, 0x80, 0x40];
const TOO_LARGE: u32 = 5;

#[test]
fn parameter_sets_for_a_picture_no_frame_may_have_get_no_decoder() {
    let mut guest = Guest::start("side");
    for (width, height) in [(16384, 16384), (8192 + 16, 1088), (1920, 8192 + 16)] {
        let session = guest.request(OPEN, 0, 0, H264, &parameter_sets(width, height)).session;
        let refused = Reply { command: ERR, session, time: 0, extra: TOO_LARGE };
        assert_eq!(guest.request(DECODE, session, 0, 0, SLICE), refused, "{width}x{height}");
        assert_eq!(guest.request(CLOSE, session, 0, 0, &[]).command, DONE);
    }
    // A picture within the limits gets its decoder; what that makes of the slice is its own matter.
    let session = guest.request(OPEN, 0, 0, H264, &parameter_sets(1920, 1088)).session;
    assert_ne!(guest.request(DECODE, session, 0, 0, SLICE).extra, TOO_LARGE);
    // The sets of a session that has a decoder are refused as well, and the decoder stays.
    let larger = [parameter_sets(16384, 16384), SLICE.to_vec()].concat();
    assert_eq!(guest.request(DECODE, session, 0, 0, &larger).extra, TOO_LARGE);
    guest.end();
}

#[test]
fn the_decoders_of_a_connection_share_one_picture_budget() {
    let mut guest = Guest::start("area");
    // Eight decoders for 3840x2176 are within two pictures of 8192x4320, a ninth is not.
    let sets = parameter_sets(3840, 2176);
    let within: Vec<u32> = (0..8).map(|_| guest.request(OPEN, 0, 0, H264, &sets).session).collect();
    for session in &within {
        assert_ne!(guest.request(DECODE, *session, 0, 0, SLICE).extra, TOO_LARGE);
    }
    let ninth = guest.request(OPEN, 0, 0, H264, &sets).session;
    assert_eq!(guest.request(DECODE, ninth, 0, 0, SLICE).extra, TOO_LARGE);
    // It gets its decoder once another session gave its own back.
    assert_eq!(guest.request(CLOSE, within[0], 0, 0, &[]).command, DONE);
    assert_ne!(guest.request(DECODE, ninth, 0, 0, SLICE).extra, TOO_LARGE);
    guest.end();
}

#[test]
fn the_log_stays_short_however_often_a_guest_ends_the_connection() {
    use std::io::{Read, Write};
    let mut guest = Guest::start("log");
    // One header that is none ends a connection, and the decoder connects again: forty times.
    for _ in 0..40 {
        guest.stream.write_all(&[0; 36]).unwrap();
        assert_eq!(guest.stream.read(&mut [0; 1]).unwrap(), 0);
        guest.stream = Guest::accept(&guest.listener);
    }
    let said = guest.end();
    assert!(said.lines().count() <= 66, "{} lines:\n{said}", said.lines().count());
    assert!(said.starts_with("guesthouse-vdec: connected to "), "{said}");
}

#[test]
fn sigterm_ends_a_decoder_that_waits_for_its_guest() {
    let mut guest = Guest::start("term");
    assert_eq!(guest.request(OPEN, 0, 0, H264, &[]).command, OK);
    // SAFETY: the child is ours and has not been waited for.
    unsafe { libc::kill(guest.child.id().cast_signed(), libc::SIGTERM) };
    let asked = std::time::Instant::now();
    while guest.child.try_wait().unwrap().is_none() {
        assert!(asked.elapsed().as_secs() < 3, "still there three seconds after SIGTERM");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    guest.end();
}
