// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A Linux guest leaves something in the TPM through its own driver, and finds it again after a restart, in
//! another VM, after the VMM was killed, and in a container or out of it.

use std::process::{Command, Stdio};

use super::*;
use crate::devices::{BuiltinTpm2Backend, TpmBackend, TpmProcess, make_full_tpm_state};

const LEFT: &[u8; 16] = b"kept by the TPM!";
pub(super) const STORED: &str = "guest: stored\n";
const REFUSED: &str = "guest: the TPM refused\n";
const NO_TPM: &str = "guest: there is no /dev/tpm0\n";
/// A guest is through in seconds. On a PC that has much else to do it takes more than a minute.
const LONG: Duration = Duration::from_secs(240);
/// Set for the process that is there to be killed, to the folder with its files.
const TO_BE_KILLED: &str = "GUESTHOUSE_TEST_TPM_KILL";

/// The TPM that a guest gets: the one that is built in, or the full one if this is its program.
#[derive(Clone, Copy)]
pub(super) struct Tpm<'a>(pub(super) Option<&'a Path>);

impl Tpm<'_> {
    pub(super) fn make_state(self, path: &Path) {
        if self.0.is_some() { make_full_tpm_state(path) } else { BuiltinTpm2Backend::make_state(path) }
            .unwrap();
    }

    fn open(self, path: &Path) -> std::io::Result<Box<dyn TpmBackend>> {
        Ok(match self.0 {
            Some(program) => Box::new(TpmProcess::start(program, path)?),
            None => Box::new(BuiltinTpm2Backend::open(path)?),
        })
    }
}

/// See `devices/tpm_crb/process/tests.rs`.
pub(super) fn full_tpm() -> Option<PathBuf> {
    let program = std::env::var_os("GUESTHOUSE_TEST_TPM_PROGRAM").map(PathBuf::from);
    if program.is_none() {
        eprintln!("skipped: GUESTHOUSE_TEST_TPM_PROGRAM isn't set");
    }
    program
}

/// A command with an empty password for the first of its `handles`.
fn command(code: u32, handles: &[u32], params: &[u8]) -> Vec<u8> {
    let mut body: Vec<u8> = handles.iter().flat_map(|handle| handle.to_be_bytes()).collect();
    body.extend_from_slice(&[0, 0, 0, 9, 0x40, 0, 0, 9, 0, 0, 0, 0, 0]);
    body.extend_from_slice(params);
    let mut command = vec![0x80, 0x02];
    command.extend_from_slice(&(10 + body.len() as u32).to_be_bytes());
    command.extend_from_slice(&code.to_be_bytes());
    command.extend_from_slice(&body);
    command
}

/// A guest that reads the NV index. If that is there, it writes what is in it and turns the machine off.
/// Otherwise it makes the index, leaves [`LEFT`] in it, and restarts, or waits for what comes.
fn keeper(then_restart: bool) -> Vec<u8> {
    const OWNER: u32 = 0x4000_0001;
    const INDEX: u32 = 0x0150_0001;
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const PAUSE: u32 = 34;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    const READ_WRITE: u64 = 2;
    // 0 to 2 are the console.
    const TPM: u64 = 3;
    const MAGIC: [u64; 2] = [0xfee1_dead, 672_274_793];

    /// Sends the command, has the answer on the stack, and jumps if it isn't a success. Returns where the
    /// jump's distance goes.
    fn ask(program: &mut Program, command: &[u8]) -> usize {
        let at = Program::BASE + Program::TEXTS + program.texts.len() as u64;
        program.texts.extend_from_slice(command);
        program.call(WRITE, &[TPM, at, command.len() as u64]);
        program.code.extend_from_slice(&[
            0xc7, 0x44, 0x24, 6, 0xff, 0xff, 0xff, 0xff, // mov dword [rsp + 6], -1, if no answer comes
            0xbf, 3, 0, 0, 0, // mov edi, the TPM
            0x48, 0x89, 0xe6, // mov rsi, rsp
            0xba, 0, 0x10, 0, 0, // mov edx, 4096
            0x31, 0xc0, 0x0f, 0x05, // read
            0x83, 0x7c, 0x24, 6, 0, // cmp dword [rsp + 6], 0, which is the answer's code
            0x0f, 0x85, 0, 0, 0, 0, // jne
        ]);
        program.code.len()
    }
    fn land(program: &mut Program, jump: usize) {
        let distance = (program.code.len() - jump) as u32;
        program.code[jump - 4..jump].copy_from_slice(&distance.to_le_bytes());
    }

    let size = LEFT.len() as u8;
    let mut define = vec![0, 0, 0, 14];
    define.extend_from_slice(&INDEX.to_be_bytes());
    define.extend_from_slice(&[0, 0x0b, 0, 2, 0, 2, 0, 0, 0, size]); // SHA-256, the owner reads and writes.
    let write = [&[0, size][..], LEFT, &[0, 0]].concat();

    let mut program = Program::default();
    let (devices, folder, tpm) = (program.text("devtmpfs"), program.text("/dev"), program.text("/dev/tpm0"));
    let (greeting, stored, refused) = (program.text(GREETING), program.text(STORED), program.text(REFUSED));
    let no_tpm = program.text(NO_TPM);
    program.code.extend_from_slice(&[0x48, 0x81, 0xec, 0, 0x10, 0, 0]); // sub rsp, 4096
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    program.call(OPEN, &[tpm, READ_WRITE]);
    program.code.extend_from_slice(&[
        0x85, 0xc0, // test eax, eax
        0x0f, 0x88, 0, 0, 0, 0, // js
    ]);
    let no_device = program.code.len();
    let not_there = ask(&mut program, &command(0x14e, &[OWNER, INDEX], &[0, size, 0, 0]));
    program.code.extend_from_slice(&[
        0xbf, 1, 0, 0, 0, // mov edi, the console
        0x48, 0x8d, 0x74, 0x24, 16, // lea rsi, [rsp + 16], where the data begins
        0xba, size, 0, 0, 0, // mov edx
        0xb8, 1, 0, 0, 0, 0x0f, 0x05, // write
    ]);
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    program.call(REBOOT, &[MAGIC[0], MAGIC[1], POWER_OFF]);
    land(&mut program, not_there);
    let failed = [
        ask(&mut program, &command(0x12a, &[OWNER], &define)),
        ask(&mut program, &command(0x137, &[OWNER, INDEX], &write)),
    ];
    program.call(WRITE, &[1, stored, STORED.len() as u64]);
    if then_restart {
        program.call(REBOOT, &[MAGIC[0], MAGIC[1], RESTART]);
    }
    program.call(PAUSE, &[]);
    for jump in failed {
        land(&mut program, jump);
    }
    program.call(WRITE, &[1, refused, REFUSED.len() as u64]);
    program.call(REBOOT, &[MAGIC[0], MAGIC[1], POWER_OFF]);
    land(&mut program, no_device);
    program.call(WRITE, &[1, no_tpm, NO_TPM.len() as u64]);
    program.call(REBOOT, &[MAGIC[0], MAGIC[1], POWER_OFF]);
    program.elf()
}

/// Runs the guest to its end with many short pauses, and returns that end with what it wrote.
pub(super) fn run_in(
    place: Place,
    kernel: PathBuf,
    then_restart: bool,
    tpm: Tpm<'_>,
) -> (ExitReason, String) {
    let tpm = MachineConfig {
        tpm_builtin: tpm.0.is_none(),
        tpm_program: tpm.0.map(Path::to_owned),
        tpm_state: Some(place.folder.join("tpm.state")),
        ..MachineConfig::default()
    };
    run_with(place, kernel, then_restart, tpm)
}

/// The same with the TPM that `tpm` names.
pub(super) fn run_with(
    place: Place,
    kernel: PathBuf,
    then_restart: bool,
    tpm: MachineConfig,
) -> (ExitReason, String) {
    let folder = place.folder;
    let console = folder.join("console.log");
    std::fs::write(folder.join("initrd"), initrd(keeper(then_restart))).unwrap();
    let cfg = MachineConfig {
        cpus: 1,
        memory_mb: 256,
        kernel: Some(kernel),
        initrd: Some(folder.join("initrd")),
        append: Some("console=ttyS0 earlyprintk=serial,ttyS0 panic=-1".into()),
        console_log: Some(console.clone()),
        // In a container it could start no helper for one.
        no_net: true,
        ..tpm
    };
    let machine = WindowsMachine::new(&cfg).unwrap();
    end_after(&machine, LONG);
    let console = File::open(console).unwrap();
    if place.confined {
        confine();
    }
    let end = std::thread::scope(|scope| {
        let guest = scope.spawn(|| machine.run());
        while !guest.is_finished() {
            std::thread::sleep(Duration::from_millis(20));
            // Not while it restarts or ends.
            if machine.vcpus.stop().is_ok() {
                std::thread::sleep(Duration::from_millis(5));
                let _ = machine.vcpus.cont();
            }
        }
        guest.join().unwrap()
    });
    drop(machine);
    (end, String::from_utf8_lossy(&all_of(&console)).into_owned())
}

/// How often the TPM was started, this time included, and whether the last to use it took its leave.
pub(super) fn starts(folder: &Path, tpm: Tpm<'_>) -> (u32, bool) {
    let tpm = tpm.open(&folder.join("tpm.state")).unwrap();
    tpm.execute(&[0x80, 1, 0, 0, 0, 12, 0, 0, 1, 0x44, 0, 0]);
    let clock = tpm.execute(&[0x80, 1, 0, 0, 0, 10, 0, 0, 1, 0x81]);
    (u32::from_be_bytes(clock[26..30].try_into().unwrap()), clock[34] == 1)
}

/// How often the guest left something in the TPM, and how often it found it there.
pub(super) fn left_and_found(log: &str) -> (usize, usize) {
    let count = |text: &str| log.matches(text).count();
    (count(STORED.trim_end()), count(std::str::from_utf8(LEFT).unwrap()))
}

/// What the guest and its kernel said of the TPM, for a test that fails.
pub(super) fn about_the_tpm(log: &str) -> String {
    let about = |line: &&str| line.contains("guest: ") || line.to_lowercase().contains("tpm");
    log.lines().filter(about).map(|line| format!("{line}\n")).collect()
}

/// Where a process has it that isn't confined.
fn open_in(folder: &Path) -> Place<'_> {
    Place { folder, confined: false }
}

#[test]
fn linux_finds_what_it_left_in_the_tpm_after_a_restart_and_in_another_vm() {
    finds_what_it_left(Tpm(None));
}

#[test]
fn linux_finds_what_it_left_in_the_full_tpm_too() {
    if let Some(program) = full_tpm() {
        finds_what_it_left(Tpm(Some(&program)));
    }
}

fn finds_what_it_left(tpm: Tpm<'_>) {
    let (Ok(()), Some(kernel)) = (WhpPartition::available(), kernel()) else {
        eprintln!("skipped: no hypervisor, or no kernel to boot");
        return;
    };
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    tpm.make_state(&folder.path().join("tpm.state"));
    let (end, log) = run_in(open_in(folder.path()), kernel.clone(), true, tpm);
    assert_eq!(end, ExitReason::PowerOff, "{log}");
    assert_eq!(left_and_found(&log), (1, 1), "{log}");
    // Linux would do it if nobody had, and gives up a TPM that takes its time.
    assert!(!log.contains("starting up the TPM manually"), "{log}");
    let (end, log) = run_in(open_in(folder.path()), kernel, true, tpm);
    assert_eq!(end, ExitReason::PowerOff, "{log}");
    assert_eq!(left_and_found(&log), (0, 1), "{log}");
    // Linux itself told the TPM each time that it goes. The full TPM begins to count at 0.
    let another = tempfile::tempdir().unwrap();
    tpm.make_state(&another.path().join("tpm.state"));
    let (first, _) = starts(another.path(), tpm);
    assert_eq!((first, starts(another.path(), tpm).0), (u32::from(tpm.0.is_none()), first + 1));
    assert_eq!(starts(folder.path(), tpm), (first + 3, true));
}

#[test]
fn a_killed_vmm_takes_nothing_from_the_tpm_that_the_guest_was_told_is_there() {
    keeps_what_the_guest_was_told(Tpm(None));
}

#[test]
fn a_killed_vmm_takes_nothing_from_the_full_tpm_either() {
    if let Some(program) = full_tpm() {
        keeps_what_the_guest_was_told(Tpm(Some(&program)));
    }
}

/// The VMM is a process of its own here, which runs the same test up to its first question.
fn keeps_what_the_guest_was_told(tpm: Tpm<'_>) {
    let (Ok(()), Some(kernel)) = (WhpPartition::available(), kernel()) else {
        eprintln!("skipped: no hypervisor, or no kernel to boot");
        return;
    };
    if let Some(folder) = std::env::var_os(TO_BE_KILLED) {
        run_in(open_in(Path::new(&folder)), kernel, false, tpm);
        return;
    }
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let state = folder.path().join("tpm.state");
    tpm.make_state(&state);
    let name = std::thread::current().name().unwrap().to_owned();
    let mut vmm = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name])
        .env(TO_BE_KILLED, folder.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let late = Instant::now() + LONG;
    let log = || {
        String::from_utf8_lossy(&std::fs::read(folder.path().join("console.log")).unwrap_or_default())
            .into_owned()
    };
    while !log().contains(STORED.trim_end()) && vmm.try_wait().unwrap().is_none() && Instant::now() < late {
        std::thread::sleep(Duration::from_millis(10));
    }
    // It has the file, and no other VM gets it.
    let taken = tpm.open(&state).err().map(|error| error.kind());
    vmm.kill().unwrap();
    vmm.wait().unwrap();
    let before = log();
    assert!(before.contains(STORED.trim_end()), "{before}");
    assert_eq!(taken, Some(std::io::ErrorKind::ResourceBusy));

    let (end, log) = run_in(open_in(folder.path()), kernel, false, tpm);
    assert_eq!(end, ExitReason::PowerOff, "{log}");
    assert_eq!(left_and_found(&log), (0, 1), "{log}");
}
