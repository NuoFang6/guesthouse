// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Most have a test in the place of the TPM's process, which can hang, die and talk nonsense as it likes. Those with
//! the real one need its path in `GUESTHOUSE_TEST_TPM_PROGRAM`, built with TCG's TPM (`windows/tpm/README.md`).

use std::io::{PipeReader, PipeWriter, pipe};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use guesthouse_tpm::guest::*;
use guesthouse_tpm::wire::FAILURE;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
use windows_sys::Win32::System::Threading::{
    GetProcessMitigationPolicy, OpenProcess, OpenProcessToken, PROCESS_QUERY_INFORMATION,
    ProcessChildProcessPolicy, ProcessDynamicCodePolicy, ProcessSystemCallDisablePolicy,
};

use super::*;
use crate::devices::tpm_crb::{
    REG_CTRL_CANCEL, REG_CTRL_START, REG_DATA_BUFFER, TpmCrb, make_full_tpm_state,
};
use crate::devices::{BuiltinTpm2Backend, TpmBackend};
use crate::skipped::skipped;
use crate::traits::MmioDevice;

const SHORT: Limits = Limits {
    start: Duration::from_millis(300),
    command: Duration::from_millis(300),
    end: Duration::from_millis(300),
};
/// No answer in a test has it.
const SOON: Duration = Duration::from_secs(20);

/// The process as Windows shows it. It ends when it is killed or when the test lets it.
#[derive(Default)]
struct StandIn {
    killed: AtomicBool,
    ended: AtomicBool,
}

impl Program for StandIn {
    fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        self.ended.store(true, Ordering::SeqCst);
    }

    fn has_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    fn id(&self) -> u32 {
        unreachable!("it isn't a process")
    }
}

/// The test's ends of the process's pipes. Dropped, they are closed as by a process that ends.
struct Inside {
    program: Arc<StandIn>,
    requests: PipeReader,
    replies: PipeWriter,
    log: PipeWriter,
}

impl Inside {
    fn asked(&mut self) -> Request {
        Request::read(&mut self.requests).unwrap().unwrap()
    }

    fn say(&mut self, reply: Reply) {
        reply.write(&mut self.replies).unwrap();
    }

    fn answer(&mut self, number: u32, last: u8) {
        self.say(Reply::Answer { number, saved: true, answer: response(last) });
    }

    /// As a process does that is killed, or that ends when its requests do.
    fn end(self) {
        self.program.ended.store(true, Ordering::SeqCst);
    }
}

fn a_process(limits: Limits, before: impl FnOnce(&mut Inside)) -> (io::Result<TpmProcess>, Inside) {
    let (theirs, requests) = pipe().unwrap();
    let (replies, answers) = pipe().unwrap();
    let (words, log) = pipe().unwrap();
    let program = Arc::new(StandIn::default());
    let mut inside = Inside { program: Arc::clone(&program), requests: theirs, replies: answers, log };
    before(&mut inside);
    (TpmProcess::over(program, requests, replies, words, limits), inside)
}

fn ready(limits: Limits) -> (Arc<TpmProcess>, Inside) {
    let (tpm, inside) = a_process(limits, |inside| inside.say(Reply::Ready));
    (Arc::new(tpm.unwrap()), inside)
}

/// A command and a response that end in this byte.
fn a_command(last: u8) -> Vec<u8> {
    vec![0x80, 1, 0, 0, 0, 12, 0, 0, 1, 0x44, 0, last]
}

fn response(last: u8) -> Vec<u8> {
    vec![0x80, 1, 0, 0, 0, 11, 0, 0, 0, 0, last]
}

/// The registers, as a guest's driver uses them.
struct Registers(TpmCrb);

impl Registers {
    fn over(tpm: &Arc<TpmProcess>) -> Self {
        Self(TpmCrb::new(Arc::clone(tpm) as Arc<dyn TpmBackend>))
    }

    /// Takes no longer than a guest's processor may be away.
    fn start(&self, command: &[u8]) {
        for (at, byte) in command.iter().enumerate() {
            self.0.write(REG_DATA_BUFFER + at as u64, 1, u64::from(*byte));
        }
        let begun = Instant::now();
        self.0.write(REG_CTRL_START, 4, 1);
        assert!(begun.elapsed() < Duration::from_millis(200), "{:?}", begun.elapsed());
    }

    fn runs(&self) -> bool {
        self.0.read(REG_CTRL_START, 4) == 1
    }

    fn response(&self) -> Vec<u8> {
        let begun = Instant::now();
        while self.runs() {
            assert!(begun.elapsed() < SOON, "no answer comes");
            std::thread::sleep(Duration::from_millis(1));
        }
        let byte = |at| self.0.read(REG_DATA_BUFFER + at, 1) as u8;
        let length = u32::from_be_bytes([byte(2), byte(3), byte(4), byte(5)]);
        (0..u64::from(length)).map(byte).collect()
    }
}

#[test]
fn a_guests_processor_goes_on_while_the_tpm_works() {
    let (tpm, mut inside) = ready(LIMITS);
    let guest = Registers::over(&tpm);
    for last in 1..=3 {
        guest.start(&a_command(last));
        let number = u32::from(last);
        assert_eq!(inside.asked(), Request::Command { number, locality: 0, command: a_command(last) });
        std::thread::sleep(Duration::from_millis(20));
        assert!(guest.runs(), "nothing has answered yet");
        inside.answer(number, last);
        assert_eq!(guest.response(), response(last));
    }
    inside.end();
}

#[test]
fn a_tpm_is_started_before_the_guest_and_the_guest_may_try_after_a_failure() {
    let (tpm, mut inside) = ready(LIMITS);
    let guest = Registers::over(&tpm);
    for (number, failed) in [(1, false), (2, true)] {
        std::thread::scope(|scope| {
            let starts = scope.spawn(|| guest.0.start_up());
            assert_eq!(inside.asked(), Request::Command { number, locality: 0, command: a_command(0) });
            std::thread::sleep(Duration::from_millis(20));
            assert!(!starts.is_finished(), "nothing has answered yet");
            let answer = if failed { FAILURE.to_vec() } else { response(0) };
            inside.say(Reply::Answer { number, saved: true, answer });
        });
        assert!(!guest.runs());
    }
    guest.start(&a_command(0));
    assert_eq!(inside.asked(), Request::Command { number: 3, locality: 0, command: a_command(0) });
    inside.answer(3, 7);
    assert_eq!(guest.response(), response(7));
}

#[test]
fn a_process_that_hangs_is_ended_and_the_guest_is_told() {
    let (tpm, mut inside) = ready(SHORT);
    let guest = Registers::over(&tpm);
    guest.start(&a_command(1));
    inside.asked();
    // It never answers, and it still has its pipes open when it is killed.
    assert_eq!(guest.response(), FAILURE);
    assert!(inside.program.killed.load(Ordering::SeqCst));
    guest.start(&a_command(2));
    assert_eq!(guest.response(), FAILURE);
    assert!(tpm.reset().is_err());
    let begun = Instant::now();
    assert!(guest.0.shutdown(), "the guest was told of nothing that isn't saved");
    assert!(begun.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_process_that_dies_leaves_nobody_waiting() {
    let (tpm, mut inside) = ready(LIMITS);
    let guest = Registers::over(&tpm);
    guest.start(&a_command(1));
    inside.asked();
    inside.end();
    assert_eq!(guest.response(), FAILURE);
    assert!(guest.0.shutdown());
}

#[test]
fn the_machines_end_doesnt_wait_for_a_process_that_hangs() {
    let (tpm, mut inside) = ready(Limits { command: SOON, ..SHORT });
    let guest = Registers::over(&tpm);
    guest.start(&a_command(1));
    inside.asked();
    let begun = Instant::now();
    assert!(guest.0.shutdown());
    assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
    assert!(inside.program.killed.load(Ordering::SeqCst));
    assert_eq!(guest.response(), FAILURE);
}

/// It never reads, so its pipe fills up. A guest that restarts again and again must not come to wait for that.
#[test]
fn a_process_that_reads_nothing_holds_up_nobody() {
    let (tpm, inside) = ready(Limits { command: SOON, ..SHORT });
    let guest = Registers::over(&tpm);
    let mut long = a_command(0);
    long.resize(guesthouse_tpm::wire::MOST, 0);
    long[2..6].copy_from_slice(&(guesthouse_tpm::wire::MOST as u32).to_be_bytes());
    for _ in 0..4 {
        guest.start(&long);
        let begun = Instant::now();
        guest.0.reset();
        assert!(begun.elapsed() < Duration::from_millis(200), "{:?}", begun.elapsed());
    }
    let begun = Instant::now();
    assert!(guest.0.shutdown());
    assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
    assert!(inside.program.killed.load(Ordering::SeqCst));
}

/// Each reset takes the command from the guest, but the process still owes the first one its answer.
#[test]
fn a_guest_that_is_reset_again_and_again_keeps_no_process_that_hangs() {
    let (tpm, inside) = ready(SHORT);
    let guest = Registers::over(&tpm);
    let begun = Instant::now();
    while !inside.program.killed.load(Ordering::SeqCst) {
        assert!(begun.elapsed() < Duration::from_secs(5), "it hangs, and nobody ends it");
        guest.start(&a_command(1));
        std::thread::sleep(Duration::from_millis(20));
        guest.0.reset();
    }
    assert!(begun.elapsed() >= SHORT.command);
    guest.start(&a_command(2));
    assert_eq!(guest.response(), FAILURE);
}

/// Long before its time is up.
#[test]
fn what_waits_for_a_process_that_reads_nothing_has_a_bound() {
    let (tpm, inside) = ready(LIMITS);
    let guest = Registers::over(&tpm);
    let mut long = a_command(0);
    long.resize(guesthouse_tpm::wire::MOST, 0);
    long[2..6].copy_from_slice(&(guesthouse_tpm::wire::MOST as u32).to_be_bytes());
    let mut rounds = 0;
    while !inside.program.killed.load(Ordering::SeqCst) {
        rounds += 1;
        assert!(rounds <= UNREAD, "{rounds} commands and as many resets wait");
        guest.start(&long);
        guest.0.reset();
    }
    guest.start(&a_command(2));
    assert_eq!(guest.response(), FAILURE);
}

#[test]
fn a_process_that_answers_what_a_reset_took_has_all_its_time_again() {
    let (tpm, mut inside) = ready(SHORT);
    let guest = Registers::over(&tpm);
    guest.start(&a_command(1));
    inside.asked();
    guest.0.reset();
    assert_eq!(inside.asked(), Request::Reset);
    inside.answer(1, 1);
    std::thread::sleep(SHORT.command * 2);
    guest.start(&a_command(2));
    inside.asked();
    inside.answer(2, 2);
    assert_eq!(guest.response(), response(2));
    assert!(!inside.program.killed.load(Ordering::SeqCst));
    inside.end();
}

#[test]
fn what_comes_after_a_reset_is_not_for_the_command_before_it() {
    let (tpm, mut inside) = ready(LIMITS);
    let guest = Registers::over(&tpm);
    guest.start(&a_command(1));
    inside.asked();
    guest.0.reset();
    assert!(!guest.runs());
    assert_eq!(inside.asked(), Request::Reset);
    guest.start(&a_command(2));
    assert!(matches!(inside.asked(), Request::Command { number: 2, .. }));
    inside.answer(1, 1);
    std::thread::sleep(Duration::from_millis(50));
    assert!(guest.runs(), "that was the lost one's");
    inside.answer(2, 2);
    assert_eq!(guest.response(), response(2));
    inside.end();
}

#[test]
fn a_command_never_gets_the_answer_to_the_one_before_it() {
    let (tpm, mut inside) = ready(LIMITS);
    let guest = Registers::over(&tpm);
    guest.start(&a_command(1));
    inside.asked();
    // The guest has waited long enough for that one.
    guest.start(&a_command(2));
    inside.answer(1, 1);
    let again = guest.response();
    assert_eq!(again[6..10], RETRY.to_be_bytes(), "{again:02x?}");
    guest.start(&a_command(2));
    assert_eq!(inside.asked(), Request::Command { number: 2, locality: 0, command: a_command(2) });
    inside.answer(2, 2);
    assert_eq!(guest.response(), response(2));
    inside.end();
}

#[test]
fn a_guest_can_cancel_and_gets_its_answer_all_the_same() {
    let (tpm, mut inside) = ready(LIMITS);
    let guest = Registers::over(&tpm);
    guest.0.write(REG_CTRL_CANCEL, 4, 1); // Nothing runs, so this is nobody's.
    guest.0.write(REG_CTRL_CANCEL, 4, 0);
    guest.start(&a_command(1));
    for value in [1, 1, 0, 1] {
        guest.0.write(REG_CTRL_CANCEL, 4, value);
    }
    assert!(matches!(inside.asked(), Request::Command { number: 1, .. }));
    assert_eq!(inside.asked(), Request::Cancel { number: 1 });
    inside.answer(1, 9);
    assert_eq!(guest.response(), response(9));
    guest.start(&a_command(2));
    // One request to cancel was enough for the first.
    assert!(matches!(inside.asked(), Request::Command { number: 2, .. }));
    inside.answer(2, 2);
    guest.response();
    inside.end();
}

#[test]
fn a_process_that_talks_nonsense_is_ended() {
    let nonsense: [fn(&mut Inside); 4] = [
        |inside| inside.say(Reply::Ready),
        |inside| inside.answer(2, 0),
        |inside| inside.replies.write_all(&[0xff; 64]).unwrap(),
        |inside| inside.replies.write_all(&[0x82, 1, 0xff, 0xff, 1, 0, 0, 0]).unwrap(),
    ];
    for say in nonsense {
        let (tpm, mut inside) = ready(LIMITS);
        let guest = Registers::over(&tpm);
        guest.start(&a_command(1));
        inside.asked();
        say(&mut inside);
        assert_eq!(guest.response(), FAILURE);
        assert!(inside.program.killed.load(Ordering::SeqCst));
    }
}

/// It may answer what a reset took from the guest, but only once and in its turn.
#[test]
fn an_answer_that_nobody_can_wait_for_is_nonsense_too() {
    for answers in [&[1, 1][..], &[2], &[1, 3], &[0]] {
        let (tpm, mut inside) = ready(LIMITS);
        let guest = Registers::over(&tpm);
        guest.start(&a_command(1));
        guest.0.reset();
        guest.start(&a_command(2));
        for number in answers {
            // The last one may find the pipe closed already.
            let _ = Reply::Answer { number: *number, saved: true, answer: response(9) }
                .write(&mut inside.replies);
        }
        assert_eq!(guest.response(), FAILURE, "{answers:?}");
        assert!(inside.program.killed.load(Ordering::SeqCst), "{answers:?}");
    }
}

#[test]
fn a_state_that_is_not_on_the_disk_is_said_at_the_end() {
    let (tpm, mut inside) = ready(LIMITS);
    let guest = Registers::over(&tpm);
    guest.start(&a_command(1));
    inside.asked();
    inside.say(Reply::Answer { number: 1, saved: false, answer: FAILURE.to_vec() });
    assert_eq!(guest.response(), FAILURE);
    inside.end();
    assert!(!guest.0.shutdown());
}

#[test]
fn a_process_that_doesnt_start_says_why() {
    let (tpm, inside) = a_process(LIMITS, |inside| {
        let nowhere = || pipe().unwrap().1;
        inside.log.write_all(b"guesthouse-tpm: no TPM in here\n").unwrap();
        (inside.log, inside.replies) = (nowhere(), nowhere());
    });
    let error = tpm.err().unwrap().to_string();
    assert!(error.contains("has ended") && error.contains("no TPM in here"), "{error}");
    drop(inside);

    let (tpm, inside) = a_process(SHORT, |_| {});
    let error = tpm.err().unwrap().to_string();
    assert!(error.contains("wasn't ready in time"), "{error}");
    assert!(inside.program.killed.load(Ordering::SeqCst));
}

/// The real program, if this PC has it.
fn program() -> Option<PathBuf> {
    let program = std::env::var_os("GUESTHOUSE_TEST_TPM_PROGRAM").map(PathBuf::from);
    if program.is_none() {
        skipped("GUESTHOUSE_TEST_TPM_PROGRAM isn't set");
    }
    program
}

impl Guest for Registers {
    fn send(&mut self, command: &[u8]) -> Vec<u8> {
        self.start(command);
        self.response()
    }
}

/// What Windows does first, and what the built-in TPM can't.
#[test]
fn the_real_tpm_keeps_a_storage_key_and_what_is_sealed_under_it() {
    const EVICT_CONTROL: u32 = 0x120;
    const STORAGE_KEY: u32 = 0x8100_0001;
    let Some(program) = program() else { return };
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("tpm.state");
    make_full_tpm_state(&path).unwrap();
    let start = || Arc::new(TpmProcess::start(&program, &path).unwrap());

    let tpm = start();
    let mut guest = Registers::over(&tpm);
    guest.startup(CLEAR).unwrap();
    let key = guest.storage_key();
    guest.ask(EVICT_CONTROL, &[OWNER, key], &[ANYBODY], bytes().u32(STORAGE_KEY)).unwrap();
    let sealed = guest.seal(STORAGE_KEY, b"a disk's key", b"", b"");
    // What the guest was told is there, without another moment for it.
    tpm.program.kill();
    drop((guest, tpm));

    let mut guest = Registers::over(&start());
    guest.startup(CLEAR).unwrap();
    let loaded = guest.load(STORAGE_KEY, &sealed).unwrap();
    assert_eq!(guest.unseal(loaded, ANYBODY).unwrap(), b"a disk's key");
    guest.0.reset();
    assert_eq!(guest.unseal(loaded, ANYBODY).unwrap_err(), INITIALIZE, "it was reset with the machine");
    guest.startup(CLEAR).unwrap();
    guest.load(STORAGE_KEY, &sealed).unwrap();
}

/// Before the process has read the command, while it runs, and after. One that owed another answer than the VMM
/// thinks would be ended.
#[test]
fn the_real_tpm_outlives_a_reset_at_any_moment() {
    let Some(program) = program() else { return };
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("tpm.state");
    make_full_tpm_state(&path).unwrap();
    let tpm = Arc::new(TpmProcess::start(&program, &path).unwrap());
    let mut guest = Registers::over(&tpm);
    for round in 0..300 {
        // Often several before the process has seen the first.
        for _ in 0..round % 4 {
            guest.start(&a_command(0));
            guest.0.reset();
        }
        guest.start(&a_command(0));
        std::thread::sleep(Duration::from_micros(round * 7));
        guest.0.reset();
        if round % 10 == 0 {
            guest.startup(CLEAR).unwrap();
        }
    }
    guest.0.reset();
    guest.startup(CLEAR).unwrap();
    guest.storage_key();
    assert!(!tpm.program.has_ended() && guest.0.shutdown());
}

/// Asked of Windows from outside. The program looks from inside before it says that it is ready.
#[test]
fn the_real_tpm_runs_locked_down() {
    let Some(program) = program() else { return };
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("tpm.state");
    make_full_tpm_state(&path).unwrap();
    let tpm = TpmProcess::start(&program, &path).unwrap();
    let us = std::process::id();
    assert_eq!(protections(us)[0], 0, "this test isn't in a container itself");
    assert_eq!(protections(tpm.program.id()), [1; 4]);
}

/// Whether the process is in a container, and may call win32k, make code and start processes no more.
fn protections(id: u32) -> [u32; 4] {
    let mut found = [0; 4];
    // SAFETY: each call gets handles that the one before opened, and places of the length said for its answers.
    unsafe {
        let process = OwnedHandle::from_raw_handle(OpenProcess(PROCESS_QUERY_INFORMATION, 0, id));
        let raw = process.as_raw_handle();
        let mut token = std::ptr::null_mut();
        assert_ne!(OpenProcessToken(raw, TOKEN_QUERY, &raw mut token), 0);
        let token = OwnedHandle::from_raw_handle(token);
        let (answer, mut length) = ((&raw mut found[0]).cast(), 0);
        let asked =
            GetTokenInformation(token.as_raw_handle(), TokenIsAppContainer, answer, 4, &raw mut length);
        assert_ne!(asked, 0);
        let policies = [ProcessSystemCallDisablePolicy, ProcessDynamicCodePolicy, ProcessChildProcessPolicy];
        for (policy, found) in policies.into_iter().zip(&mut found[1..]) {
            assert_ne!(GetProcessMitigationPolicy(raw, policy, (&raw mut *found).cast(), 4), 0);
            *found &= 1;
        }
    }
    found
}

#[test]
fn the_real_tpm_can_be_killed_and_the_machine_goes_on_without() {
    let Some(program) = program() else { return };
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("tpm.state");
    make_full_tpm_state(&path).unwrap();
    let tpm = Arc::new(TpmProcess::start(&program, &path).unwrap());
    let mut guest = Registers::over(&tpm);
    guest.startup(CLEAR).unwrap();
    tpm.program.kill();
    let begun = Instant::now();
    assert_eq!(guest.startup(CLEAR).unwrap_err(), FAILURE_CODE);
    assert!(guest.0.shutdown());
    assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
    // Its file is whole and free again.
    drop(guest);
    drop(tpm);
    TpmProcess::start(&program, &path).unwrap();
}

const FAILURE_CODE: u32 = guesthouse_tpm::guest::FAILURE;

/// Windows says "Access is denied" of either, and the user has to know of which.
#[test]
fn a_program_that_cant_be_started_is_not_taken_for_a_bad_state() {
    let folder = tempfile::tempdir().unwrap();
    let [state, program] = ["tpm.state", "guesthouse-tpm.exe"].map(|name| folder.path().join(name));
    make_full_tpm_state(&state).unwrap();
    std::fs::write(&program, b"not a program").unwrap();
    let denied = folder.path(); // A folder can't be started, and that is what Windows says of it.
    for program in [&*program, denied, Path::new("nowhere.exe")] {
        let error = TpmProcess::start(program, &state).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Other, "{error}");
        assert!(error.to_string().starts_with(&format!("{}: ", program.display())), "{error}");
    }
    let error = TpmProcess::start(&program, &folder.path().join("missing")).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
}

#[test]
fn neither_tpm_takes_the_others_state() {
    let folder = tempfile::tempdir().unwrap();
    let [small, full] = ["small", "full"].map(|name| folder.path().join(name));
    BuiltinTpm2Backend::make_state(&small).unwrap();
    make_full_tpm_state(&full).unwrap();
    let before = [&small, &full].map(|path| std::fs::read(path).unwrap());

    // It is refused before the program is looked for.
    let error = TpmProcess::start(Path::new("nowhere.exe"), &small).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("the small one that is built in"), "{error}");
    let error = BuiltinTpm2Backend::open(&full).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("the full one"), "{error}");
    assert_eq!([&small, &full].map(|path| std::fs::read(path).unwrap()), before, "and left as it was");
}
