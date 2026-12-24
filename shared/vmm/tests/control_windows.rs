// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `guesthouse-vmm.exe` as the app runs it on Windows: found by its pipes and its run folder, and ended by a
//! request, by the guest or by the console it runs in.
//!
//! The guest is a firmware of one page. It says `R`, sends back what is typed on COM1, and turns the machine
//! off when somebody presses the power button.

#![cfg(all(windows, target_arch = "x86_64"))]

#[path = "../src/skipped.rs"]
mod skipped;

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_vmm::hypervisor::whp::WhpPartition;
use serde_json::{Value, json};
use skipped::skipped;
use tempfile::TempDir;
use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};
use windows_sys::Win32::System::Ioctl::FSCTL_REQUEST_BATCH_OPLOCK;
use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

/// Far more than anything here takes, also on a busy PC.
const LIMIT: Duration = Duration::from_secs(60);
/// The exit code of a VMM that a test ended.
const KILLED: u32 = 99;

fn firmware() -> Vec<u8> {
    #[rustfmt::skip]
    let code = [
        0xba, 0xf8, 0x03,       // COM1
        0xb0, b'R', 0xee,       // out dx, al
        0xb0, b'\n', 0xee,
        0xba, 0xfd, 0x03, 0xec, // Is anything typed?
        0xa8, 0x01, 0x74, 0x05,
        0xba, 0xf8, 0x03, 0xec, // Send it back.
        0xee,
        0xba, 0x00, 0x06, 0xed, // in ax, dx from the power management's status
        0xf6, 0xc4, 0x01,       // Without the button's bit go on asking.
        0x74, 0xea,
        0xba, 0x04, 0x06,       // Power off, as ACPI does.
        0xb8, 0x00, 0x34, 0xef,
        0xf4, 0xeb, 0xfd,
    ];
    let mut page = vec![0xf4; 4096];
    page[..code.len()].copy_from_slice(&code);
    // Where a processor starts, 16 bytes below 4 GiB: a jump to the page's first byte.
    page[0xff0..0xff3].copy_from_slice(&[0xe9, 0x0d, 0xf0]);
    page
}

/// One guest at a time, or none on a PC that can't run any.
fn turn() -> Option<MutexGuard<'static, ()>> {
    static TURN: Mutex<()> = Mutex::new(());
    if WhpPartition::available().is_err() {
        skipped("no hypervisor");
        return None;
    }
    Some(TURN.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A folder with all that a guest needs, and names that no other has.
struct Place {
    folder: TempDir,
    pipe: String,
}

impl Place {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("code.fd"), firmware()).unwrap();
        fs::write(folder.path().join("vars.fd"), [0xff; 4096]).unwrap();
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let pipe = format!(r"\\.\pipe\guesthouse-exe-test-{}-{next}", std::process::id());
        Self { folder, pipe }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn arguments(&self) -> Vec<String> {
        let path = |name| self.file(name).to_str().unwrap().to_string();
        let given = [
            ("--code", path("code.fd")),
            ("--vars", path("vars.fd")),
            ("--run-dir", path("run")),
            ("--vmm-sock", self.pipe.clone()),
            ("--cpus", "1".into()),
            ("--memory-mb", "64".into()),
            ("--hyperv", "off".into()),
        ];
        given.into_iter().flat_map(|(name, value)| [name.to_string(), value]).collect()
    }

    fn start(&self, more: &[&str]) -> Process {
        let said = OpenOptions::new().create(true).append(true).open(self.file("said.txt")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_guesthouse-vmm"));
        command.args(self.arguments()).args(more).stderr(said).creation_flags(CREATE_NO_WINDOW);
        Process(command.spawn().unwrap().into())
    }

    fn said(&self) -> String {
        fs::read_to_string(self.file("said.txt")).unwrap()
    }

    fn console(&self) -> String {
        fs::read_to_string(self.file("run").join("console.log")).unwrap_or_default()
    }

    fn pid(&self) -> Option<String> {
        fs::read_to_string(self.file("run").join("vmm.pid")).ok()
    }

    /// Ask on a connection of its own, as an idle one is ended after a while.
    fn ask(&self, op: &str) -> Value {
        let mut control = self.connect(&self.pipe);
        writeln!(control, "{}", json!({"op": op})).unwrap();
        serde_json::from_str(&line(&mut control)).unwrap()
    }

    /// It answers a moment before its guest is started.
    fn wait_until_it_runs(&self) {
        wait_for(|| self.ask("status")["running"] == true);
    }

    fn connect(&self, pipe: &str) -> File {
        let mut opened = None;
        wait_for(|| {
            opened = OpenOptions::new().read(true).write(true).open(pipe).ok();
            opened.is_some()
        });
        opened.unwrap()
    }
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(5));
    }
}

/// The next line, with its end. It has to come in time, and before the other side hangs up.
fn line(pipe: &mut File) -> String {
    let mut line = Vec::new();
    while !line.ends_with(b"\n") {
        let mut there = 0;
        wait_for(|| {
            let pipe = pipe.as_raw_handle().cast();
            // SAFETY: our own pipe, and a place for the count. Nothing else is asked for.
            let ok = unsafe { PeekNamedPipe(pipe, null_mut(), 0, null_mut(), &raw mut there, null_mut()) };
            assert_ne!(ok, 0, "hung up after {:?}", String::from_utf8_lossy(&line));
            there != 0
        });
        let mut byte = [0];
        pipe.read_exact(&mut byte).unwrap();
        line.push(byte[0]);
    }
    String::from_utf8(line).unwrap()
}

/// A file that nobody gets to open, and nobody is told so either, as on a network share that is gone. For
/// that this takes the right to hear of others first (an oplock), and then never answers.
struct Gone(File);

impl Gone {
    fn new(path: &Path) -> Self {
        fs::write(path, [0; 4096]).unwrap();
        let file = OpenOptions::new().read(true).write(true).custom_flags(FILE_FLAG_OVERLAPPED).open(path);
        let file = file.unwrap();
        // Windows writes to it when somebody comes, so it stays for good.
        let request: &'static mut OVERLAPPED = Box::leak(Box::default());
        // SAFETY: our own file, and the request needs nothing but its structure, which is never freed.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle().cast(),
                FSCTL_REQUEST_BATCH_OPLOCK,
                null(),
                0,
                null_mut(),
                0,
                null_mut(),
                request,
            )
        };
        let err = std::io::Error::last_os_error();
        assert!(ok == 0 && err.raw_os_error() == Some(ERROR_IO_PENDING as i32), "{err}");
        Self(file)
    }

    /// Wait until somebody is at it.
    fn wait(&self) {
        // SAFETY: our own file, which is signaled when its one request is over.
        let result = unsafe { WaitForSingleObject(self.0.as_raw_handle().cast(), LIMIT.as_millis() as u32) };
        assert_eq!(result, WAIT_OBJECT_0);
    }
}

/// Ended with the test, however that goes.
struct Process(OwnedHandle);

impl Process {
    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle().cast()
    }

    fn exit_code(&self) -> u32 {
        let mut code = 0;
        // SAFETY: our own handle of the process, and a place for the code.
        unsafe {
            assert_eq!(WaitForSingleObject(self.raw(), LIMIT.as_millis() as u32), WAIT_OBJECT_0);
            assert_ne!(GetExitCodeProcess(self.raw(), &raw mut code), 0);
        }
        code
    }

    fn kill(&self) {
        // SAFETY: our own handle of the process. Nothing happens to one that has ended.
        unsafe { TerminateProcess(self.raw(), KILLED) };
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

#[test]
fn a_program_pauses_resets_and_powers_off_a_guest() {
    let Some(_turn) = turn() else { return };
    let place = Place::new();
    let vmm = place.start(&[]);
    // Without a pipe for it, what the guest says goes to a file in the run folder.
    wait_for(|| place.console() == "R\n");
    assert!(place.pid().unwrap().trim().parse::<u32>().is_ok());
    let status = place.ask("status");
    assert_eq!((&status["running"], &status["online_vcpus"]), (&json!(true), &json!(1)), "{status}");
    assert_eq!(place.ask("stop"), json!({"ok": true}));
    assert_eq!(place.ask("status")["paused"], true);
    assert_eq!(place.ask("cont"), json!({"ok": true}));
    assert_eq!(place.ask("reset"), json!({"ok": true}));
    wait_for(|| place.console() == "R\nR\n");
    for op in ["accel_stats", "audio_mixer", "usb_attach", "usb_detach", "vcpus", "disc_eject"] {
        let reply = place.ask(op);
        assert!(reply["ok"] == false && !reply["error"].as_str().unwrap().is_empty(), "{op}: {reply}");
    }
    assert_eq!(place.ask("powerdown"), json!({"ok": true}));
    assert_eq!(vmm.exit_code(), 0, "{}", place.said());
    assert_eq!(place.pid(), None);
    assert_eq!(place.console(), "R\nR\n");
}

#[test]
fn a_program_types_on_the_serial_console_and_quits() {
    let Some(_turn) = turn() else { return };
    let place = Place::new();
    let serial = format!("{}-serial", place.pipe);
    let vmm = place.start(&["--serial-sock", &serial]);
    let mut console = place.connect(&serial);
    console.write_all(b"hello, guest\n").unwrap();
    // What it said before may come first, or be over.
    while line(&mut console) != "hello, guest\n" {}

    // A second one with the same names ends at once, and the first one stays as it is.
    let pid = place.pid();
    assert_eq!(place.start(&[]).exit_code(), 1);
    assert!(place.said().contains(&place.pipe), "{}", place.said());
    assert!(pid.is_some() && place.pid() == pid);

    // A paused one ends too.
    assert_eq!(place.ask("stop"), json!({"ok": true}));
    assert_eq!(place.ask("quit"), json!({"ok": true}));
    assert_eq!(vmm.exit_code(), 0, "{}", place.said());
    assert_eq!(place.pid(), None);
    assert!(!place.file("run").join("console.log").exists());
}

#[test]
fn a_run_folder_has_one_machine_and_is_good_again_after_a_crash() {
    let Some(_turn) = turn() else { return };
    let place = Place::new();
    let vmm = place.start(&[]);
    place.wait_until_it_runs();
    let pid = place.pid().unwrap();
    // Only the folder is the same.
    let other = format!("{}-other", place.pipe);
    assert_eq!(place.start(&["--vmm-sock", &other]).exit_code(), 1);
    assert!(place.said().contains("vmm.pid") && place.said().contains("in use"), "{}", place.said());
    assert_eq!(place.pid().as_ref(), Some(&pid));
    assert_eq!(place.ask("status")["running"], true);

    vmm.kill();
    assert_eq!(vmm.exit_code(), KILLED);
    assert_eq!(place.pid().as_ref(), Some(&pid));
    let vmm = place.start(&[]);
    place.wait_until_it_runs();
    // While the last one's handle is open, nobody gets its number again.
    assert_ne!(place.pid().unwrap(), pid);
    assert_eq!(place.ask("quit"), json!({"ok": true}));
    assert_eq!(vmm.exit_code(), 0, "{}", place.said());
    assert_eq!(place.pid(), None);
}

#[test]
fn a_disc_that_never_opens_does_not_hold_up_the_end() {
    let Some(_turn) = turn() else { return };
    // On USB and on SATA.
    for xhci in ["1", "0"] {
        let place = Place::new();
        let disc = place.file("disc.iso");
        fs::write(&disc, [0; 4096]).unwrap();
        let gone = Gone::new(&place.file("gone.iso"));
        let vmm = place.start(&["--cdrom", disc.to_str().unwrap(), "--xhci", xhci]);
        let mut control = place.connect(&place.pipe);
        writeln!(control, "{}", json!({"op": "disc_change", "path": place.file("gone.iso")})).unwrap();
        gone.wait();
        place.wait_until_it_runs();
        assert_eq!(place.ask("quit"), json!({"ok": true}));
        assert_eq!(vmm.exit_code(), 0, "--xhci {xhci}: {}", place.said());
        assert!(place.said().contains("left behind"), "--xhci {xhci}: {}", place.said());
        assert_eq!(place.pid(), None);
    }
}

/// A console without a window, for one program.
struct Console {
    console: Option<HPCON>,
    keys: File,
    said: thread::JoinHandle<String>,
}

impl Console {
    /// Start the VMM in a console of its own.
    fn start(place: &Place) -> (Self, Process) {
        let (keys_out, keys) = pipe();
        let (mut screen, screen_in) = pipe();
        let mut console: HPCON = 0;
        // SAFETY: both ends are open, and there is a place for the console, which takes copies of them.
        let result = unsafe {
            CreatePseudoConsole(
                COORD { X: 200, Y: 50 },
                keys_out.as_raw_handle().cast(),
                screen_in.as_raw_handle().cast(),
                0,
                &raw mut console,
            )
        };
        assert_eq!(result, 0);
        let said = thread::spawn(move || {
            let mut said = Vec::new();
            let _ = screen.read_to_end(&mut said);
            String::from_utf8_lossy(&said).into_owned()
        });
        let process = in_console(console, place);
        (Self { console: Some(console), keys, said }, process)
    }

    fn close(&mut self) {
        if let Some(console) = self.console.take() {
            // SAFETY: our own console, used no more.
            unsafe { ClosePseudoConsole(console) };
        }
    }
}

fn pipe() -> (File, File) {
    let (mut read, mut write): (HANDLE, HANDLE) = (null_mut(), null_mut());
    // SAFETY: a place for each end. Both are new handles that nothing else owns.
    unsafe {
        assert_ne!(CreatePipe(&raw mut read, &raw mut write, null(), 0), 0);
        (File::from_raw_handle(read.cast()), File::from_raw_handle(write.cast()))
    }
}

fn in_console(console: HPCON, place: &Place) -> Process {
    let mut line = format!("\"{}\"", env!("CARGO_BIN_EXE_guesthouse-vmm"));
    for argument in place.arguments() {
        line += &format!(" \"{argument}\"");
    }
    let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
    let mut attributes = [0u64; 32];
    let mut size = size_of_val(&attributes);
    let list = attributes.as_mut_ptr().cast::<c_void>();
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    // Without these it would get this process's own, and say nothing to its console.
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
    startup.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
    startup.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
    startup.lpAttributeList = list;
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: the list has room for its one attribute, the line ends in a zero, and all of it lives through
    // the calls. The two handles are new, and nothing else owns them.
    unsafe {
        // Whoever started the tests may have turned Ctrl-C off, which a new process takes over.
        assert_ne!(SetConsoleCtrlHandler(None, 0), 0);
        assert_ne!(InitializeProcThreadAttributeList(list, 1, 0, &raw mut size), 0);
        let attribute = PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize;
        let value = console as *const c_void;
        assert_ne!(
            UpdateProcThreadAttribute(list, 0, attribute, value, size_of::<HPCON>(), null_mut(), null()),
            0
        );
        let ok = CreateProcessW(
            null(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT,
            null(),
            null(),
            (&raw const startup).cast(),
            &raw mut made,
        );
        assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
        drop(OwnedHandle::from_raw_handle(made.hThread.cast()));
        Process(OwnedHandle::from_raw_handle(made.hProcess.cast()))
    }
}

/// Without a helper that it's given, the VMM starts one, unless the machine has no network.
#[test]
fn the_log_names_the_net_helper_that_the_vmm_started() {
    let Some(_turn) = turn() else { return };
    for (more, named) in [(&[][..], true), (&["--no-net", "1"], false)] {
        let place = Place::new();
        let vmm = place.start(more);
        wait_for(|| place.console() == "R\n");
        assert_eq!(place.ask("powerdown"), json!({"ok": true}));
        let (code, said) = (vmm.exit_code(), place.said());
        assert_eq!(code, 0, "{said}");
        assert!(said.contains("sandbox=partial container=no"), "{said}");
        assert_eq!(said.contains("talk to a net helper"), named, "{said}");
    }
}

#[test]
fn ctrl_c_ctrl_break_and_closing_the_console_end_the_machine_cleanly() {
    let Some(_turn) = turn() else { return };
    // A Ctrl-C as a terminal sends it, and Ctrl-Break as Windows Terminal does.
    for (what, keys) in [("Ctrl-C", "\x03"), ("Ctrl-Break", "\x1b[3;70;3;1;8;1_"), ("closing", "")] {
        let place = Place::new();
        let (mut console, vmm) = Console::start(&place);
        wait_for(|| place.console() == "R\n");
        assert_eq!(place.ask("status")["running"], true);
        if keys.is_empty() {
            console.close();
        } else {
            console.keys.write_all(keys.as_bytes()).unwrap();
        }
        let code = vmm.exit_code();
        console.close();
        let said = console.said.join().unwrap();
        assert_eq!(code, 0, "{what}: {code:#x}\n{said}");
        // Only the machine's orderly end takes it away.
        assert_eq!(place.pid(), None, "{what}");
        assert!(said.contains("sandbox=partial container=no"), "{what}: it was not in the console\n{said}");
    }
}
