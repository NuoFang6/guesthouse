//! With real processes in their jails. This test program is each of them, by its last argument.

use std::io::{BufReader, PipeReader, PipeWriter};
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessId, OpenProcess, TerminateProcess, WaitForSingleObject,
};

use super::launch::{launch_within, start_with_room};
use super::*;
use crate::Vendor;
use crate::copier;
use crate::handles::this_process;
use crate::pipe::Kernel;
use crate::process::{self, wait_for_hello};

const LAUNCHER: &str = "--gpupv-test-launcher";
const STARTER: &str = "--gpupv-test-starter";
const PROGRAM: &str = "--gpupv-test-program";
const COPIER: &str = "--gpupv-test-copier";
/// A starter whose programs end at once.
const STARTER_OF_BROKEN_ONES: &str = "--gpupv-test-starter-of-broken-ones";
const BROKEN: &str = "--gpupv-test-broken";
/// One that has two programs started, says the processes' numbers and waits.
const VMM: &str = "--gpupv-test-vmm";
/// A starter that has no count of the card's resets for a while, again and again.
const STARTER_THAT_COUNTS_AT_TIMES: &str = "--gpupv-test-starter-that-counts-at-times";
/// A starter whose card is reset too often once a program has it.
const STARTER_OF_A_FAULTY_CARD: &str = "--gpupv-test-starter-of-a-faulty-card";
/// One that does nothing until its input ends.
const IDLE: &str = "--gpupv-test-idle";
const BROKEN_CODE: u32 = 77;
const PATIENCE: Duration = Duration::from_secs(20);
const WHICH: Which = Which { kernel: Kernel::StandIn, vendor: Vendor::Amd, at: None };

/// What makes this test program one of them.
fn arguments(role: &str) -> Vec<OsString> {
    let test = "starter::tests::the_process_itself";
    ["--exact", test, "--nocapture", "--test-threads=1", "--", role].map(Into::into).into()
}

/// The same for what a starter starts.
fn starts(program: &str) -> Arguments {
    Arguments { program: arguments(program), copier: arguments(COPIER) }
}

#[test]
fn the_process_itself() {
    let Some(role) = std::env::args().next_back() else { return };
    // The harness has begun a line.
    let is = |one: &str| {
        role == one && {
            println!();
            true
        }
    };
    let done = if is(LAUNCHER) {
        run_launcher(&arguments(STARTER))
    } else if is(STARTER) {
        run(starts(PROGRAM))
    } else if is(STARTER_OF_BROKEN_ONES) {
        run(starts(BROKEN))
    } else if is(STARTER_THAT_COUNTS_AT_TIMES) {
        run_with(starts(PROGRAM), |_| Box::new(CountedAtTimes(Instant::now())))
    } else if is(STARTER_OF_A_FAULTY_CARD) {
        run_with(starts(PROGRAM), |_| Box::new(Faulty(AtomicU32::new(0))))
    } else if is(PROGRAM) {
        process::run()
    } else if is(COPIER) {
        copier::run()
    } else if is(BROKEN) {
        std::process::exit(BROKEN_CODE as i32)
    } else if is(VMM) {
        be_a_vmm()
    } else if is(IDLE) {
        io::copy(&mut io::stdin(), &mut io::sink()).map(drop)
    } else {
        return;
    };
    std::process::exit(done.is_err().into());
}

/// A number that no other test has a machine with, in this run or in another at the same time.
fn machine(test: u32) -> u128 {
    u128::from(std::process::id()) << 32 | u128::from(test)
}

struct Program {
    process: OwnedHandle,
    _to: PipeWriter,
    from: PipeReader,
    _errors: PipeReader,
}

impl Program {
    fn ends(&self) -> Option<u32> {
        ends(&self.process, PATIENCE)
    }

    fn runs(&self) -> bool {
        ends(&self.process, Duration::ZERO).is_none()
    }
}

/// What the process ended with, if that is within the limit.
fn ends(process: &OwnedHandle, limit: Duration) -> Option<u32> {
    let mut code = 0;
    // SAFETY: the handle is open, and `code` is a place for the answer.
    unsafe {
        let process = process.as_raw_handle();
        let has_ended = WaitForSingleObject(process, limit.as_millis() as u32) == WAIT_OBJECT_0;
        (has_ended && GetExitCodeProcess(process, &raw mut code) != 0).then_some(code)
    }
}

fn kill(process: &OwnedHandle) {
    // SAFETY: the handle is open.
    assert_ne!(unsafe { TerminateProcess(process.as_raw_handle(), 5) }, 0);
}

fn number(process: &OwnedHandle) -> u32 {
    // SAFETY: the handle is open.
    unsafe { GetProcessId(process.as_raw_handle()) }
}

fn ask(starter: &mut MetStarter, id: u32) -> io::Result<Option<FromStarter>> {
    answer_to(starter, &ask_for(ProgramId(id)))
}

fn answer_to(starter: &mut MetStarter, question: &[u8]) -> io::Result<Option<FromStarter>> {
    pipe::send(&mut starter.asks, question)?;
    FromStarter::read(&mut starter.answers)
}

/// Has a program started.
fn started(starter: &mut MetStarter, id: u32) -> Program {
    started_by(starter, &ask_for(ProgramId(id)))
}

fn started_by(starter: &mut MetStarter, question: &[u8]) -> Program {
    let answer = answer_to(starter, question).unwrap();
    let Some(FromStarter::Started(Ends { process, to, from, errors })) = answer else { panic!("{answer:?}") };
    // SAFETY: made for this process by the starter, which says each number once.
    let own = |handle| unsafe { handles::own(handle) };
    Program {
        process: own(process),
        _to: own(to).into(),
        from: own(from).into(),
        _errors: own(errors).into(),
    }
}

fn launched(test: u32) -> MetStarter {
    let this = std::env::current_exe().unwrap();
    launch(&this, &arguments(LAUNCHER), machine(test), WHICH).unwrap().once_met().unwrap()
}

/// As one who starts a VMM would do it, with this process in the VMM's place.
fn started_and_met(test: u32, role: &str, most: u32) -> MetStarter {
    let (to_meet, vmms) = started_for_a_vmm(test, role, most);
    to_meet.meet(this_process(), WHICH).unwrap();
    vmms.once_met().unwrap()
}

fn started_for_a_vmm(test: u32, role: &str, most: u32) -> (ToMeet, VmmsStarter) {
    let arguments = arguments(role);
    let arguments: Vec<&OsStr> = arguments.iter().map(OsString::as_os_str).collect();
    let this = std::env::current_exe().unwrap();
    start_with_room(&this, &arguments, machine(test), most).unwrap().for_vmm().unwrap()
}

#[test]
fn a_starter_starts_programs_and_ends_when_nobody_asks_any_more() {
    for mut starter in [launched(1), started_and_met(2, STARTER, MOST_PROGRAMS)] {
        let mut programs = [0x4000_0100, 0].map(|id| started(&mut starter, id));
        for program in &mut programs {
            // What it says of its jail is what the VMM starts it by.
            assert_eq!(process::wait_for_jail(&mut program.from).unwrap().missing(), [""; 0]);
        }
        let MetStarter { asks, process, job: _job, .. } = starter;
        assert!(programs.iter().all(Program::runs));
        drop(asks);
        assert_eq!(ends(&process, PATIENCE), Some(0));
        assert!(programs.iter().all(|program| program.ends().is_some()));
    }
}

#[test]
fn a_number_that_runs_already_is_not_started_again() {
    let mut starter = launched(3);
    let mut first = started(&mut starter, 7);
    let again = ask(&mut starter, 7).unwrap();
    assert_eq!(again, Some(FromStarter::Refused("it runs already".into())));
    // The first notices nothing of it.
    wait_for_hello(&mut first.from, process::HELLO).unwrap();
    assert!(first.runs());
    kill(&first.process);
    first.ends().unwrap();
    // Its number is free again.
    wait_for_hello(&mut started(&mut starter, 7).from, process::HELLO).unwrap();
}

/// It isn't told of any card here, so it starts no Direct3D.
#[test]
fn there_is_one_process_at_a_time_that_copies_the_screen_and_it_ends_with_the_starter() {
    let mut starter = launched(18);
    let program = started(&mut starter, 7);
    let mut first = started_by(&mut starter, &ask_for_copier());
    wait_for_hello(&mut first.from, copier::HELLO).unwrap();
    let again = answer_to(&mut starter, &ask_for_copier()).unwrap();
    assert_eq!(again, Some(FromStarter::Refused("it runs already".into())));
    assert!(first.runs());
    kill(&first.process);
    first.ends().unwrap();
    let mut next = started_by(&mut starter, &ask_for_copier());
    wait_for_hello(&mut next.from, copier::HELLO).unwrap();
    assert!(program.runs());
    kill(&starter.process);
    assert!(next.ends().is_some() && program.ends().is_some());
}

#[test]
fn a_program_that_ends_in_the_middle_of_its_start_is_no_harm_to_the_next() {
    let mut starter = started_and_met(4, STARTER_OF_BROKEN_ONES, MOST_PROGRAMS);
    for _ in 0..5 {
        let mut broken = started(&mut starter, 7);
        assert!(wait_for_hello(&mut broken.from, process::HELLO).is_err());
        assert_eq!(broken.ends(), Some(BROKEN_CODE));
    }
}

#[test]
fn there_is_room_for_so_many_and_then_for_the_next_once_one_has_ended() {
    let mut starter = started_and_met(5, STARTER, 2);
    let first = started(&mut starter, 1);
    let second = started(&mut starter, 2);
    for _ in 0..3 {
        let refused = ask(&mut starter, 3).unwrap();
        assert!(matches!(refused, Some(FromStarter::Refused(_))), "{refused:?}");
    }
    assert!(first.runs() && second.runs());
    kill(&first.process);
    first.ends().unwrap();
    wait_for_hello(&mut started(&mut starter, 3).from, process::HELLO).unwrap();
}

#[test]
fn all_programs_end_with_the_starter() {
    let mut starter = launched(6);
    let programs = [1, 2, 3].map(|id| started(&mut starter, id));
    kill(&starter.process);
    assert!(programs.iter().all(|program| program.ends().is_some()));
    assert!(!matches!(ask(&mut starter, 4), Ok(Some(_))), "nobody answers any more");
}

#[test]
fn a_starter_that_is_told_what_makes_no_sense_ends() {
    for sense in [&[9; 8][..], &ToStarter::Meet { vmm: 4, which: WHICH }.encode()] {
        let mut starter = launched(7);
        let program = started(&mut starter, 1);
        pipe::send(&mut starter.asks, sense).unwrap();
        assert_eq!(ends(&starter.process, PATIENCE), Some(1));
        assert!(program.ends().is_some());
        let said = io::read_to_string(&mut starter.errors).unwrap();
        assert!(said.starts_with("the graphics card had 0 resets so far\n"), "{said}");
        assert!(said.contains("the process that starts programs: "), "{said}");
    }
}

#[test]
fn a_program_that_cannot_be_started_is_said_why() {
    let nothing = std::env::temp_dir().join("guesthouse-no-such-program.exe");
    assert!(start(&nothing, &[], machine(8)).is_err());
    let this = std::env::current_exe().unwrap();
    // It isn't a launcher.
    let refused = launch(&this, &arguments(BROKEN), machine(8), WHICH);
    assert!(refused.is_err());
}

/// A handle to wait for its end by, which nothing else holds.
fn to_see_its_end(vmms: &VmmsStarter) -> OwnedHandle {
    vmms.process().try_clone().unwrap()
}

#[test]
fn a_starter_that_never_meets_a_vmm_ends_and_nobody_waits_for_it_forever() {
    // Whoever started it gives up.
    let (to_meet, vmms) = started_for_a_vmm(10, STARTER, 1);
    let process = to_see_its_end(&vmms);
    assert_eq!(ends(&process, Duration::ZERO), None);
    drop(to_meet);
    assert!(ends(&process, PATIENCE).is_some());
    assert!(vmms.once_met().is_err());

    // Whoever started it does nothing.
    let (to_meet, vmms) = started_for_a_vmm(11, STARTER, 1);
    let process = to_see_its_end(&vmms);
    let refused = vmms.once_met_within(Duration::from_millis(200)).unwrap_err();
    assert!(refused.to_string().contains("nobody has told it"), "{refused}");
    assert!(ends(&process, PATIENCE).is_some());
    drop(to_meet);

    // The VMM's side is gone before it was handed over.
    let (_to_meet, vmms) = started_for_a_vmm(12, STARTER, 1);
    let process = to_see_its_end(&vmms);
    drop(vmms);
    assert!(ends(&process, PATIENCE).is_some());
}

#[test]
fn an_option_says_which_handles_are_the_starters() {
    let (to_meet, vmms) = started_for_a_vmm(13, STARTER, 1);
    let (handles, option) = vmms.into_parts();
    assert_eq!(handles.len(), 5);
    // As if they had been inherited, by the same numbers.
    let _ = handles.into_iter().map(std::os::windows::io::IntoRawHandle::into_raw_handle).count();
    // SAFETY: nothing owns them any more, and they are taken once.
    let vmms = unsafe { VmmsStarter::from_option(&option) }.unwrap();
    to_meet.meet(this_process(), WHICH).unwrap();
    let mut starter = vmms.once_met().unwrap();
    wait_for_hello(&mut started(&mut starter, 7).from, process::HELLO).unwrap();
}

fn be_a_vmm() -> io::Result<()> {
    // Not the test's process, whose number the machine's has in it.
    let mut starter = launched(9);
    let programs = [1, 2].map(|id| started(&mut starter, id));
    let numbers = [&starter.process, &programs[0].process, &programs[1].process].map(number);
    println!("numbers {} {} {}", numbers[0], numbers[1], numbers[2]);
    io::stdin().read_exact(&mut [0])
}

#[test]
fn nothing_is_left_of_a_vmm_that_was_ended() {
    let mut vmm = Command::new(std::env::current_exe().unwrap())
        .args(arguments(VMM))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let numbers = line_after("numbers ", vmm.stdout.take().unwrap());
    let processes: Vec<OwnedHandle> = numbers
        .split_whitespace()
        .map(|number| {
            // SAFETY: a plain call, and what it opens is this test's.
            unsafe {
                let process = OpenProcess(FOR_VMM, 0, number.parse().unwrap());
                assert_ne!(process, null_mut());
                let ours = std::os::windows::io::BorrowedHandle::borrow_raw(process).try_clone_to_owned();
                CloseHandle(process);
                ours.unwrap()
            }
        })
        .collect();
    assert_eq!(processes.len(), 3);
    assert!(processes.iter().all(|process| ends(process, Duration::ZERO).is_none()));
    vmm.kill().unwrap();
    vmm.wait().unwrap();
    assert!(processes.iter().all(|process| ends(process, PATIENCE).is_some()));
}

#[test]
fn a_starter_ends_with_its_vmm_even_if_somebody_else_has_all_that_the_vmm_had() {
    let mut vmm = Command::new(std::env::current_exe().unwrap())
        .args(arguments(IDLE))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let (to_meet, vmms) = started_for_a_vmm(14, STARTER, 1);
    to_meet.meet(vmm.as_handle(), WHICH).unwrap();
    let mut starter = vmms.once_met().unwrap();
    // The program's handles are in the other process, by numbers that mean nothing here.
    assert!(matches!(ask(&mut starter, 7), Ok(Some(FromStarter::Started(_)))));
    assert_eq!(ends(&starter.process, Duration::ZERO), None);
    vmm.kill().unwrap();
    vmm.wait().unwrap();
    assert_eq!(ends(&starter.process, PATIENCE), Some(0));
}

#[test]
fn a_launcher_that_says_nothing_is_ended() {
    let this = std::env::current_exe().unwrap();
    let since = Instant::now();
    let limit = Duration::from_secs(1);
    let refused = launch_within(limit, &this, &arguments(IDLE), machine(15), WHICH).unwrap_err();
    assert!(refused.to_string().contains("takes too long"), "{refused}");
    assert!(since.elapsed() < PATIENCE);
}

/// The rest of the first line that begins so.
fn line_after(begin: &str, from: impl Read) -> String {
    let mut line = Vec::new();
    for byte in BufReader::new(from).bytes().map(Result::unwrap) {
        if byte != b'\n' {
            line.push(byte);
            continue;
        }
        let text = String::from_utf8(std::mem::take(&mut line)).unwrap();
        if let Some(rest) = text.strip_prefix(begin) {
            return rest.to_owned();
        }
    }
    panic!("it never said {begin}");
}

/// It begins without a count.
struct CountedAtTimes(Instant);

impl Card for CountedAtTimes {
    fn resets(&self) -> Result<u32, String> {
        const SILENT: Duration = Duration::from_millis(2500);
        const COUNTS: Duration = Duration::from_secs(2);
        assert!(SILENT > watch::TOO_LATE + 2 * watch::LOOK_EVERY);
        let turn = (SILENT + COUNTS).as_millis();
        let is_silent = self.0.elapsed().as_millis() % turn < SILENT.as_millis();
        if is_silent { Err("a test wants that".into()) } else { Ok(3) }
    }

    fn memory_of(&self, _: BorrowedHandle<'_>) -> Result<u64, String> {
        Ok(0)
    }
}

/// The limit on resets needs the count, so programs start only while there is one.
#[test]
fn no_program_gets_to_the_card_while_its_resets_cant_be_counted() {
    let mut starter = started_and_met(16, STARTER_THAT_COUNTS_AT_TIMES, 2);
    let mut refused = 0;
    let program = ask_for(ProgramId(7));
    // The same program can start once there is a count, and is ended when there is none for too long. So is what
    // copies the screen.
    for question in [&program, &ask_for_copier(), &program] {
        let until = Instant::now() + PATIENCE;
        let process = loop {
            assert!(Instant::now() < until, "it never starts");
            match answer_to(&mut starter, question).unwrap() {
                Some(FromStarter::Started(ends)) => {
                    // SAFETY: made for this process by the starter, which says each number once.
                    break [ends.process, ends.to, ends.from, ends.errors]
                        .map(|handle| unsafe { handles::own(handle) });
                }
                Some(FromStarter::Uncounted(why)) => {
                    assert_eq!(why, "a test wants that");
                    refused += 1;
                }
                other => panic!("{other:?}"),
            }
            thread::sleep(Duration::from_millis(50));
        };
        assert!(ends(&process[0], PATIENCE).is_some(), "it still has the card");
    }
    assert!(refused > 0);
    assert_eq!(ends(&starter.process, Duration::ZERO), None);
    drop(starter.asks);
    let said = io::read_to_string(&mut starter.errors).unwrap();
    assert!(said.contains("resets of the graphics card can't be counted: a test wants that."), "{said}");
    assert!(said.contains("all programs are ended, as nobody counts"), "{said}");
}

/// How often it was asked for a program's memory.
struct Faulty(AtomicU32);

impl Card for Faulty {
    fn resets(&self) -> Result<u32, String> {
        Ok(if self.0.load(Ordering::Relaxed) < 2 { 1 } else { 3 })
    }

    fn memory_of(&self, _: BorrowedHandle<'_>) -> Result<u64, String> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(5 << 20)
    }
}

fn look(starter: &mut MetStarter) -> Looked {
    pipe::send(&mut starter.asks, &ask_to_look()).unwrap();
    match FromStarter::read(&mut starter.answers).unwrap() {
        Some(FromStarter::Looked(looked)) => looked,
        other => panic!("{other:?}"),
    }
}

/// Meanwhile it takes their memory out of the guest.
#[test]
fn the_vmm_hears_that_the_card_was_reset_too_often_before_the_programs_end() {
    let mut starter = started_and_met(17, STARTER_OF_A_FAULTY_CARD, 2);
    assert_eq!(look(&mut starter), Looked::default(), "nobody has asked Windows before a program is there");
    let program = started(&mut starter, 7);
    let until = Instant::now() + PATIENCE;
    let mut memory = vec![];
    let too_many = loop {
        assert!(Instant::now() < until, "it never says so");
        let looked = look(&mut starter);
        if !looked.memory.is_empty() {
            memory = looked.memory;
        }
        if let Some(too_many) = looked.too_many {
            break too_many;
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert!(program.runs(), "it has ended before the VMM could do anything");
    assert_eq!(memory, [(number(&program.process), Some(5 << 20))]);
    let refused = ask(&mut starter, 8).unwrap();
    assert_eq!(refused, Some(FromStarter::Refused("the graphics card had to be reset too often".into())));
    assert_eq!(ends(&starter.process, PATIENCE), Some(too_many.code()));
    assert!(program.ends().is_some());
}
