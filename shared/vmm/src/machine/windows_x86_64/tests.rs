// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Boots a real Linux kernel, the one that comes with WSL, up to programs of our own that copy one disk to
//! another, and restart or power off. A PC without WSL skips it. Another kernel can be given in `GUESTHOUSE_TEST_KERNEL`.

mod vhdx;

use std::fs::File;
use std::io::{Read, Seek};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use super::*;
use crate::arch::x86_64::layout::{PORT_COM1_BASE, PORT_PM_BASE};
use crate::hypervisor::whp::tests::one_at_a_time;
use crate::machine::{DiskController, DiskCowMode, DiskSpec, HypervMode, NetGuestFwd};
use crate::sandbox::SandboxStatus;
use crate::skipped::skipped;
use guesthouse_jail::windows::applied;
use guesthouse_jail::windows::from_inside::Part;

mod confined;
mod control;
mod firmware;
mod first_use;
mod gives_back;
mod gpu_card;
mod gpu_card_gone;
mod input;
mod nested;
mod screen;
mod serial_ports;
mod shares;
mod small_reads;
mod timer;
mod tpm;
mod usb;
mod vmbus;

pub(super) const DISK: usize = 16 << 20;
pub(super) const GREETING: &str = "guesthouse: the first program runs\n";
/// All that a machine with a kernel has in its folder.
const FILES: [&str; 4] = ["console.log", "from.img", "initrd", "to.img"];

fn kernel() -> Option<PathBuf> {
    let path = std::env::var_os("GUESTHOUSE_TEST_KERNEL").map(PathBuf::from).or_else(|| {
        Some(PathBuf::from(std::env::var_os("ProgramFiles")?).join("WSL").join("tools").join("kernel"))
    })?;
    path.is_file().then_some(path)
}

/// A static program for the guest: a list of system calls, and the texts they name.
#[derive(Default)]
pub(super) struct Program {
    code: Vec<u8>,
    texts: Vec<u8>,
}

impl Program {
    const BASE: u64 = 0x40_0000;
    const HEADERS: u64 = 64 + 56;
    /// Where the texts begin in the file, with room for the code before them.
    const TEXTS: u64 = 0x4000;
    /// Memory that the program can use, empty at its start.
    pub(super) const ROOM: u64 = Self::BASE + 0x10_0000;
    pub(super) const ROOM_SIZE: u64 = DISK as u64;

    /// The address of a text, ended by a zero.
    pub(super) fn text(&mut self, text: &str) -> u64 {
        let at = self.bytes(text.as_bytes());
        self.texts.push(0);
        at
    }

    /// The address of some numbers, for the program to read or to write over.
    fn space(&mut self, numbers: &[u64]) -> u64 {
        self.texts.resize(self.texts.len().next_multiple_of(8), 0);
        let at = Self::BASE + Self::TEXTS + self.texts.len() as u64;
        self.texts.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
        at
    }

    /// The address of some bytes that the program may also change.
    pub(super) fn bytes(&mut self, bytes: &[u8]) -> u64 {
        let at = Self::BASE + Self::TEXTS + self.texts.len() as u64;
        self.texts.extend_from_slice(bytes);
        at
    }

    /// Writes over some of them.
    fn put(&mut self, address: u64, bytes: &[u8]) {
        let at = (address - Self::BASE - Self::TEXTS) as usize;
        self.texts[at..at + bytes.len()].copy_from_slice(bytes);
    }

    pub(super) fn call(&mut self, number: u32, arguments: &[u64]) {
        // mov into rdi, rsi, rdx, r10, r8 and r9
        const INTO: [[u8; 2]; 6] =
            [[0x48, 0xbf], [0x48, 0xbe], [0x48, 0xba], [0x49, 0xba], [0x49, 0xb8], [0x49, 0xb9]];
        for (into, argument) in INTO.iter().zip(arguments) {
            self.code.extend_from_slice(into);
            self.code.extend_from_slice(&argument.to_le_bytes());
        }
        self.code.push(0xb8); // mov eax
        self.code.extend_from_slice(&number.to_le_bytes());
        self.code.extend_from_slice(&[0x0f, 0x05]); // syscall
    }

    /// The place in the code of the call that comes next.
    pub(super) fn here(&self) -> usize {
        self.code.len()
    }

    /// Go on at `to`, a place in the code.
    pub(super) fn jump(&mut self, to: usize) {
        let from = self.code.len() + 5;
        self.code.push(0xe9);
        self.code.extend_from_slice(&(to as i32 - from as i32).to_le_bytes());
    }

    pub(super) fn elf(self) -> Vec<u8> {
        let size = Self::TEXTS + self.texts.len() as u64;
        let mut elf = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
        elf.extend([2u16, 62].iter().flat_map(|n| n.to_le_bytes())); // A program, for x86-64.
        elf.extend(1u32.to_le_bytes());
        elf.extend([Self::BASE + Self::HEADERS, 64, 0].iter().flat_map(|n| n.to_le_bytes()));
        elf.extend(0u32.to_le_bytes());
        elf.extend([64u16, 56, 1, 0, 0, 0].iter().flat_map(|n| n.to_le_bytes()));
        // Loaded, readable, writable and executable, with room after what is in the file.
        elf.extend([1u32, 7].iter().flat_map(|n| n.to_le_bytes()));
        let whole = Self::ROOM - Self::BASE + Self::ROOM_SIZE;
        elf.extend([0, Self::BASE, Self::BASE, size, whole, 0x1000].iter().flat_map(|n| n.to_le_bytes()));
        elf.extend(self.code);
        assert!(elf.len() as u64 <= Self::TEXTS);
        elf.resize(Self::TEXTS as usize, 0);
        elf.extend(self.texts);
        elf
    }
}

pub(super) const POWER_OFF: u64 = 0x4321_fedc;
pub(super) const RESTART: u64 = 0x0123_4567;

/// Copies `part` of the virtio disk to the NVMe disk, writes [`GREETING`] and turns the machine off or restarts
/// it.
fn copy_and(part: Range<usize>, then: u64) -> Vec<u8> {
    copy("/dev/nvme0n1", part, Duration::ZERO, then)
}

/// The same to the same place of `disk`.
fn copy_to(disk: &str, part: Range<usize>, then: u64) -> Vec<u8> {
    copy(disk, part, Duration::ZERO, then)
}

/// As [`copy_and`], with some sleep by the guest's own clock before the end.
fn copy_and_sleep(part: Range<usize>, sleep: Duration, then: u64) -> Vec<u8> {
    copy("/dev/nvme0n1", part, sleep, then)
}

fn copy(disk: &str, part: Range<usize>, sleep: Duration, then: u64) -> Vec<u8> {
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const SEEK: u32 = 8;
    const SENDFILE: u32 = 40;
    const NANOSLEEP: u32 = 35;
    const FSYNC: u32 = 74;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    const READ_WRITE: u64 = 2;
    // 0 to 2 are the console.
    const FROM: u64 = 3;
    const TO: u64 = 4;
    let mut program = Program::default();
    let (devices, folder) = (program.text("devtmpfs"), program.text("/dev"));
    let (from, to) = (program.text("/dev/vda"), program.text(disk));
    let greeting = program.text(GREETING);
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    program.call(OPEN, &[from, 0]);
    program.call(OPEN, &[to, READ_WRITE]);
    program.call(SEEK, &[FROM, part.start as u64, 0]);
    program.call(SEEK, &[TO, part.start as u64, 0]);
    program.call(SENDFILE, &[TO, FROM, 0, part.len() as u64]);
    program.call(FSYNC, &[TO]);
    let time: Vec<u8> = [sleep.as_secs(), sleep.subsec_nanos().into()].map(u64::to_le_bytes).concat();
    let time = program.bytes(&time);
    program.call(NANOSLEEP, &[time, 0]);
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, then]);
    program.elf()
}

/// Every eight bytes of it differ.
pub(super) fn disk_contents() -> Vec<u8> {
    (0..DISK as u64 / 8).flat_map(|n| (n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes()).collect()
}

fn disk(path: &Path, contents: &[u8], controller: DiskController) -> DiskSpec {
    std::fs::write(path, contents).unwrap();
    DiskSpec { controller: Some(controller), ..DiskSpec::from_path(path.into()) }
}

/// An initial file system with `/init` in it.
fn initrd(program: Vec<u8>) -> Vec<u8> {
    initrd_with(program, &[])
}

/// The same with more files beside it.
fn initrd_with(program: Vec<u8>, files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut archive = Vec::new();
    let files = files.iter().map(|(name, data)| (name.as_str(), 0o100_644, data.as_slice()));
    let all = [("init", 0o100_755, program.as_slice())].into_iter().chain(files);
    for (name, mode, data) in all.chain([("TRAILER!!!", 0, &[][..])]) {
        let fields = [1, mode, 0, 0, 1, 0, data.len(), 0, 0, 0, 0, name.len() + 1, 0];
        archive.extend_from_slice(b"070701");
        archive.extend(fields.iter().flat_map(|field| format!("{field:08x}").into_bytes()));
        archive.extend_from_slice(name.as_bytes());
        archive.push(0);
        archive.resize(archive.len().next_multiple_of(4), 0);
        archive.extend(data);
        archive.resize(archive.len().next_multiple_of(4), 0);
    }
    archive
}

/// A guest that hangs must fail its test, not hang it.
fn end_after(machine: &WindowsMachine, limit: Duration) {
    let late = machine.vcpus.remote();
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        late.request_shutdown(ExitReason::Fatal("the guest took too long".into()));
    });
}

/// [`end_after`] for a guest with a console, until `over` has no sender any more. On a busy PC it can take minutes until
/// the guest's first program runs, but it says something all the while. One that hangs is silent, and one that starts
/// over and over never ends.
fn end_when_silent(machine: &WindowsMachine, console: &File, over: Receiver<()>) {
    const SILENT: Duration = Duration::from_secs(90);
    const LONGEST: Duration = Duration::from_secs(600);
    let started = Instant::now();
    let (mut said, mut since) = (0, started);
    while over.recv_timeout(Duration::from_millis(500)) == Err(RecvTimeoutError::Timeout)
        && since.elapsed() < SILENT
        && started.elapsed() < LONGEST
    {
        let now = console.metadata().unwrap().len();
        if now != said {
            (said, since) = (now, Instant::now());
        }
    }
    machine.vcpus.request_shutdown(ExitReason::Fatal("the guest took too long".into()));
}

/// Whether this PC can, and if not, a word about it.
fn can_run() -> bool {
    let can = WhpPartition::available().is_ok() && kernel().is_some();
    if !can {
        skipped("no hypervisor, or no kernel to boot");
    }
    can
}

/// Where a test's guest has its files, and whether the process confines itself before it runs. That is for a
/// process that does nothing else, as it is so for good.
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    folder: &'a Path,
    confined: bool,
}

/// Boot the kernel once for each of `programs`: all but the last have to restart the machine, and the last
/// one has to turn it off. `append` goes on the kernel's command line. `meanwhile` runs while the first does,
/// and gets the file with the console. Returns what the guest wrote to its console and how long it took from its
/// start to its end, or `None` where there is nothing to boot or to run it.
fn run(
    hyperv: HypervMode,
    append: &str,
    programs: &[Vec<u8>],
    meanwhile: impl FnOnce(&WindowsMachine, &File),
) -> Option<(String, Duration)> {
    let (log, took, copy) = boot(hyperv, append, programs, meanwhile)?;
    check_copy(&copy, &log);
    Some((log, took))
}

fn check_copy(copy: &[u8], log: &str) {
    // Not `assert_eq`, which would print both disks.
    assert!(copy == disk_contents(), "the copy differs\n{log}");
}

/// As [`run`], for programs that put something else on the second disk. Returns that as well.
fn boot(
    hyperv: HypervMode,
    append: &str,
    programs: &[Vec<u8>],
    meanwhile: impl FnOnce(&WindowsMachine, &File),
) -> Option<(String, Duration, Vec<u8>)> {
    boot_changed(plain(hyperv, append), programs, meanwhile)
}

/// Nothing but what these guests need.
fn plain(hyperv: HypervMode, append: &str) -> impl FnOnce(&mut MachineConfig) {
    move |cfg| {
        cfg.no_net = true;
        cfg.hyperv = hyperv;
        cfg.append.as_mut().unwrap().push_str(&format!(" {append}"));
    }
}

/// [`run`] with a machine that `change` can give more than two disks, for a test that has its [`Place`] already.
pub(super) fn run_with(
    place: Place,
    change: impl FnOnce(&mut MachineConfig),
    programs: &[Vec<u8>],
    meanwhile: impl FnOnce(&WindowsMachine, &File),
) -> Option<(String, Duration)> {
    let (log, took, copy) = boot_in(place, change, programs, meanwhile)?;
    check_copy(&copy, &log);
    Some((log, took))
}

fn boot_changed(
    change: impl FnOnce(&mut MachineConfig),
    programs: &[Vec<u8>],
    meanwhile: impl FnOnce(&WindowsMachine, &File),
) -> Option<(String, Duration, Vec<u8>)> {
    let mut ended = None;
    in_a_folder(|place| ended = boot_in(place, change, programs, meanwhile));
    ended
}

/// All of these come to this one.
fn boot_in(
    place: Place,
    change: impl FnOnce(&mut MachineConfig),
    programs: &[Vec<u8>],
    meanwhile: impl FnOnce(&WindowsMachine, &File),
) -> Option<(String, Duration, Vec<u8>)> {
    if !can_run() {
        return None;
    }
    let kernel = kernel()?;
    let file = |name: &str| place.folder.join(name);
    let (console, from, to) = (file("console.log"), file("from.img"), file("to.img"));
    // One after the other. The machine reads it again at each restart.
    let all: Vec<_> = programs.iter().map(|program| initrd(program.clone())).collect();
    std::fs::write(file("initrd"), &all[0]).unwrap();
    let mut cfg = MachineConfig {
        cpus: 2,
        memory_mb: 512,
        kernel: Some(kernel),
        initrd: Some(file("initrd")),
        append: Some("console=ttyS0 earlyprintk=serial,ttyS0 panic=-1".into()),
        disks: vec![
            disk(&from, &disk_contents(), DiskController::Virtio),
            disk(&to, &vec![0; DISK], DiskController::Nvme),
        ],
        disk_cow: DiskCowMode::Off,
        console_log: Some(console.clone()),
        tpm_builtin: true,
        ..MachineConfig::default()
    };
    change(&mut cfg);
    let machine = WindowsMachine::new(&cfg).unwrap();
    if let Some(next) = all.get(1) {
        std::fs::write(file("initrd"), next).unwrap();
    }
    let [console, to] = [console, to].map(|path| File::open(path).unwrap());
    if place.confined {
        confine();
    }
    let (end, took) = std::thread::scope(|scope| {
        // It goes with this, also if `meanwhile` panics.
        let (_sender, over) = channel();
        scope.spawn(|| end_when_silent(&machine, &console, over));
        let guest = scope.spawn(|| {
            let started = Instant::now();
            (machine.run(), started.elapsed())
        });
        meanwhile(&machine, &console);
        guest.join().unwrap()
    });
    // The files belong to it until it is gone.
    drop(machine);
    let log = String::from_utf8_lossy(&all_of(&console)).into_owned();
    if let Some(keep) = std::env::var_os("GUESTHOUSE_TEST_CONSOLE").filter(|_| !place.confined) {
        std::fs::write(keep, &log).unwrap();
    }
    assert_eq!(end, ExitReason::PowerOff, "{log}");
    assert_eq!(log.matches(GREETING.trim_end()).count(), programs.len(), "{log}");
    assert_eq!(log.matches("Brought up 1 node, 2 CPUs").count(), programs.len(), "{log}");
    assert!(!log.contains("I/O error"), "{log}");
    // Linux finds a request whose interrupt never came by itself, after 30 seconds each, and goes on.
    assert!(!log.contains(" timeout, "), "{log}");
    Some((log, took, all_of(&to)))
}

/// What is in a file that was opened before the process confined itself. In a container it can't find its way
/// to one again after that.
pub(super) fn all_of(mut file: &File) -> Vec<u8> {
    let mut all = Vec::new();
    file.rewind().unwrap();
    file.read_to_end(&mut all).unwrap();
    all
}

/// Every part that a process takes from itself has to take, and more isn't required of one that nobody started
/// in a container.
fn confine() {
    match crate::sandbox::windows::enter(applied().contained(), false).unwrap() {
        SandboxStatus::Partial { missing } => {
            assert!(Part::ALL.iter().all(|part| !missing.contains(&part.name())), "{missing:?}");
        }
        status => assert_eq!(status, SandboxStatus::Applied { unlink_rules: 0 }),
    }
}

/// Runs `test` in a folder of its own, once no other test has a guest. What listens for the guest is opened in
/// there: the wait can take minutes, and any program on this PC could connect meanwhile.
pub(super) fn in_a_folder(test: impl FnOnce(Place)) {
    let (_turn, folder) = (one_at_a_time(), tempfile::tempdir().unwrap());
    test(Place { folder: folder.path(), confined: false });
}

/// The same for a machine with a VMBus and for one without.
fn on_each_machine(test: impl Fn(Place, HypervMode)) {
    for hyperv in [HypervMode::Off, HypervMode::On] {
        in_a_folder(|place| test(place, hyperv));
    }
}

#[test]
fn linux_copies_half_a_disk_restarts_and_copies_the_rest() {
    on_each_machine(copies_and_restarts);
}

fn copies_and_restarts(place: Place, hyperv: HypervMode) {
    let programs = [copy_and(0..DISK / 2, RESTART), copy_and(DISK / 2..DISK, POWER_OFF)];
    if let Some((log, _, copy)) = boot_in(place, plain(hyperv, ""), &programs, |_, _| ()) {
        check_copy(&copy, &log);
    }
}

#[test]
fn linux_writes_to_a_throwaway_disk() {
    on_each_machine(|place, hyperv| {
        if can_run() {
            copies_to_nowhere(place, hyperv);
            leaves_nothing_more_in(place.folder);
        }
    });
}

fn copies_to_nowhere(place: Place, hyperv: HypervMode) {
    let change = |cfg: &mut MachineConfig| {
        plain(hyperv, "")(cfg);
        cfg.disk_cow = DiskCowMode::Overlay;
    };
    let Some((log, _, left)) = boot_in(place, change, &[copy_and(0..DISK, POWER_OFF)], |_, _| ()) else {
        return;
    };
    // What the guest wrote is gone with the machine.
    assert!(left == vec![0; DISK], "the disk differs\n{log}");
}

/// `FILES` is all there is once a machine with a throwaway disk is gone.
fn leaves_nothing_more_in(folder: &Path) {
    let left = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name());
    let mut left: Vec<_> = left.collect();
    left.sort();
    assert_eq!(left, FILES);
}

#[test]
fn linux_does_not_notice_a_pause() {
    on_each_machine(|place, hyperv| pauses_go_unnoticed(place, hyperv, ""));
}

fn pauses_go_unnoticed(place: Place, hyperv: HypervMode, append: &str) {
    const PAUSE: Duration = Duration::from_millis(400);
    const PAUSES: u32 = 5;
    /// The copy alone can be over before a busy PC gets to the second pause.
    const SLEEP: Duration = Duration::from_secs(3);
    let mut paused = Duration::ZERO;
    let (change, program) = (plain(hyperv, append), [copy_and_sleep(0..DISK, SLEEP, POWER_OFF)]);
    let Some((log, took, copy)) = boot_in(place, change, &program, |machine, console| {
        let cpus = &machine.vcpus;
        // Its clock starts when it has unpacked itself.
        while console.metadata().unwrap().len() == 0 && cpus.status().exit_reason.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..PAUSES {
            // Short enough that the guest is still at it in the last pause.
            std::thread::sleep(Duration::from_millis(100));
            match cpus.stop() {
                // It got to its end first.
                Err(_) if cpus.status().exit_reason.is_some() => break,
                result => result.unwrap(),
            }
            std::thread::sleep(PAUSE);
            paused += PAUSE;
            cpus.cont().unwrap();
        }
    }) else {
        return;
    };
    check_copy(&copy, &log);
    let last =
        log.lines().rev().find_map(|line| line.strip_prefix('[')?.split(']').next()?.trim().parse().ok());
    let guest: f64 = last.expect("the kernel writes the time of each line");
    assert!(paused > PAUSE, "it was over before the second pause");
    let running = (took - paused).as_secs_f64();
    assert!(guest < running, "the guest counted {guest} s of the {running} s that it ran\n{log}");
    for complaint in ["detected stalls", "soft lockup", "timekeeping watchdog", "I/O error"] {
        assert!(!log.contains(complaint), "{log}");
    }
}

/// A firmware of one page that writes to itself and says what is there then, and what is in its first
/// variable. If that is empty, it writes one and resets
/// the machine, and otherwise it turns the machine off.
fn firmware() -> Vec<u8> {
    let com1 = PORT_COM1_BASE.to_le_bytes();
    let control = (PORT_PM_BASE + 4).to_le_bytes();
    #[rustfmt::skip]
    let code = [
        0xba, com1[0], com1[1],             // mov dx, com1
        0x2e, 0xc6, 0x06, 0x00, 0xf8, b'W', // mov byte cs:[0xf800], 'W', in the middle of this page
        0x2e, 0xa0, 0x00, 0xf8, 0xee,       // out what is there
        0x2e, 0xa0, 0x00, 0xe0, 0xee,       // out cs:[0xe000], the variables are below this page
        0x3c, 0xff, 0x75, 0x1b,             // jump to the end if it isn't empty
        0x2e, 0xc6, 0x06, 0x00, 0xe0, 0x40, // tell the flash to program a byte
        0x2e, 0xc6, 0x06, 0x00, 0xe0, b'V',
        0x2e, 0xc6, 0x06, 0x00, 0xe0, 0xff, // and to read as memory again
        0xba, 0xf9, 0x0c, 0xb0, 0x06, 0xee, // reset, port 0xcf9
        0xf4, 0xeb, 0xfd,
        0xba, control[0], control[1],       // power off, as ACPI does
        0xb8, 0x00, 0x34, 0xef,
        0xf4, 0xeb, 0xfd,
    ];
    let mut page = vec![0xf4; 4096];
    page[0x800] = b'R';
    page[..code.len()].copy_from_slice(&code);
    // Where a processor starts, 16 bytes below 4 GiB: a jump to the page's first byte.
    page[0xff0..0xff3].copy_from_slice(&[0xe9, 0x0d, 0xf0]);
    page
}

/// Runs the firmware from the files in the place's folder. Returns its end and what it wrote to its serial port.
fn run_firmware(place: Place) -> (ExitReason, Vec<u8>) {
    let file = |name: &str| place.folder.join(name);
    let cfg = MachineConfig {
        cpus: 1,
        memory_mb: 64,
        no_net: true,
        code_path: file("code.fd"),
        vars_path: file("vars.fd"),
        console_log: Some(file("console.log")),
        ..MachineConfig::default()
    };
    let machine = WindowsMachine::new(&cfg).unwrap();
    end_after(&machine, Duration::from_secs(10));
    let console = File::open(file("console.log")).unwrap();
    if place.confined {
        confine();
    }
    let end = machine.run();
    drop(machine);
    (end, all_of(&console))
}

/// `run` is to run the firmware from the folder it is given.
fn finds_its_variable_after_a_reset(run: impl Fn(&Path) -> (ExitReason, Vec<u8>)) {
    if WhpPartition::available().is_err() {
        skipped("no hypervisor");
        return;
    }
    let (_turn, folder) = (one_at_a_time(), tempfile::tempdir().unwrap());
    let file = |name: &str| folder.path().join(name);
    std::fs::write(file("code.fd"), firmware()).unwrap();
    std::fs::write(file("vars.fd"), [0xff; 4096]).unwrap();
    assert_eq!(run(folder.path()), (ExitReason::PowerOff, vec![b'R', 0xff, b'R', b'V']));
    let mut variables = [0xff; 4096];
    variables[0] = b'V';
    assert!(std::fs::read(file("vars.fd")).unwrap() == variables);
    // It is still there for the next process, and nothing the guest wrote got into the firmware.
    assert_eq!(run(folder.path()), (ExitReason::PowerOff, vec![b'R', b'V']));
    assert!(std::fs::read(file("code.fd")).unwrap() == firmware());
}

#[test]
fn firmware_starts_from_its_flash_and_finds_its_variable_after_a_reset() {
    finds_its_variable_after_a_reset(|folder| run_firmware(Place { folder, confined: false }));
}

#[test]
fn what_windows_lacks_is_refused_by_its_name() {
    let plain = MachineConfig { kernel: Some("vmlinuz".into()), ..MachineConfig::default() };
    refuse_what_is_missing(&plain).unwrap();
    // What a Windows guest gets without a word about it.
    let hyperv = MachineConfig { hyperv: HypervMode::On, ..plain.clone() };
    refuse_what_is_missing(&hyperv).unwrap();
    let balloon = MachineConfig { balloon: true, ..plain.clone() };
    refuse_what_is_missing(&balloon).unwrap();
    let with_a_card = MachineConfig { gpupv_vgpu_sock: Some("vgpu.sock".into()), ..balloon };
    assert!(refuse_what_is_missing(&with_a_card).unwrap_err().contains("--balloon 1 together"));
    let asked = MachineConfig {
        gpupv_global_sock: Some("global.sock".into()),
        gpupv_vgpu_sock: Some("vgpu.sock".into()),
        usb_helper_sock: Some("usb.sock".into()),
        cpu_pin: Some("0-3".into()),
        halt_poll_ns: Some(0),
        balloon: true,
        disk_nocache: true,
        net_guestfwds: vec![NetGuestFwd { guest_ipv4: 0, guest_port: 80, unix_path: "share.sock".into() }],
        ..plain
    };
    let refused = Machine::run(asked).unwrap_err();
    for name in [
        "--gpupv",
        "--usb-helper-sock",
        "--cpu-pin",
        "--halt-poll-ns",
        "--balloon",
        "--disk-nocache",
        "--net-guestfwd",
    ] {
        assert!(refused.contains(name), "{refused}");
    }
}
