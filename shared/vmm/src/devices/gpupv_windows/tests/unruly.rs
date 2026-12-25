// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Processes that don't keep to what the VMM and ours have agreed on. Each is this test program.

use std::cell::Cell;
use std::fs::File;
use std::os::windows::io::{AsHandle, IntoRawHandle};
use std::ptr::null;

use guesthouse_gpupv::driver::SharedKind;
use guesthouse_gpupv::jailed::Jail;
use guesthouse_gpupv::link::Behind;
use guesthouse_gpupv::pipe::{self, FromProgram, Shared, Sharing, ToProgram};
use guesthouse_gpupv::process::say_hello;
use guesthouse_gpupv::program::refusal;
use guesthouse_messages::MessageHeader;
use guesthouse_messages::notice::Notice;
use guesthouse_messages::sync::WaitOnCpu;
use windows_sys::Win32::Foundation::{GetHandleInformation, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{CreateFileMappingW, MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};

use super::super::program::{MESSAGE_COST, MOST_ASKED, MOST_ASKED_BY_ALL, MOST_LOOKS};
use super::*;

/// It says that it has a card, and reads nothing after that.
const DEAF: &str = "deaf-program";
/// It takes long to say that it's there and longer to read, as on a PC that has too much to do. Then it answers.
const SLOW: &str = "slow-program";
/// It reads all, and answers nothing.
const MUTE: &str = "mute-program";
/// It finds that it's in no container, and answers whatever it's asked.
const LOOSE: &str = "loose-program";
/// It asks on and on, and doesn't listen to the answers.
const NOSY: &str = "nosy-program";
/// It answers the second message before it has got it.
const HASTY: &str = "hasty-program";
/// Its answers are longer than any packet to the guest can be.
const VERBOSE: &str = "verbose-program";
/// It has more of the PC's memory than all processes may have.
const GREEDY: &str = "greedy-program";
/// The same, in a section that it doesn't even map.
const HOARDER: &str = "hoarding-program";
/// It shares memory and gives it back at once, and doesn't say that it's gone.
const CHEAT: &str = "cheating-program";
/// They share an end of a pipe that they have with the VMM, as if it was something of the card's, and are gone.
const LENDS_OUTPUT: &str = "output-lending-program";
const LENDS_INPUT: &str = "input-lending-program";
/// It has the guest's kernel told of an event in the way that the event stands for.
const TELLING: &str = "telling-program";
/// Each sync object that it makes has the number 7. A wait has it say that the object was signaled whose number the
/// event is.
pub const RINGING: &str = "ringing-program";

/// As ours does.
const AFTER_ITS_ANSWER: u64 = 0x100;
const BEFORE_ITS_ANSWER: u64 = 0x200;
/// As ours never does.
const TWICE: u64 = 0x300;
const TWICE_BEFORE: u64 = 0x400;
const ANOTHER_EVENT: u64 = 0x500;
const NOT_LET_GO: u64 = 0x600;
const REFUSED: u64 = 0x700;
/// Once the program is to end, and after the guest has started anew.
const TOO_LATE: u64 = 0x800;

/// How long the slow one takes, twice.
const SLOWNESS: Duration = Duration::from_secs(3);
/// In less time a guest of these tests has started anew, and in more the VMM would end the process.
const LATENESS: Duration = Duration::from_millis(500);

/// What the cheating one shares.
const CHEATS_WITH: Behind = Behind { resource: 1, bytes: 8 << 20 };

thread_local! {
    /// What the processes of the next guest are, and how many looks they may take.
    static NEXT: Cell<(&'static str, u32)> = const { Cell::new((GPU_PROGRAM, MOST_LOOKS)) };
}

pub fn next() -> (&'static str, u32) {
    NEXT.get()
}

pub fn guest_with(child: &'static str, most_looks: u32) -> Guest {
    with_next(child, most_looks, || Guest::new(Vendor::Amd))
}

/// Has the next guest that `make` makes have such processes.
pub fn with_next<T>(child: &'static str, most_looks: u32, make: impl FnOnce() -> T) -> T {
    NEXT.set((child, most_looks));
    let made = make();
    NEXT.set((GPU_PROGRAM, MOST_LOOKS));
    made
}

/// Is such a process, if it's to be one.
pub fn run(what: &str) {
    let mut input = File::from(std::io::stdin().as_handle().try_clone_to_owned().unwrap());
    let mut output = File::from(std::io::stdout().as_handle().try_clone_to_owned().unwrap());
    let jail = Jail::of_this_process();
    if what == SLOW {
        thread::sleep(SLOWNESS);
    }
    say_hello(&mut output, Jail { container: jail.container && what != LOOSE, ..jail }).unwrap();
    let start = ToProgram::read(&mut input).unwrap();
    if what == LOOSE && start.is_none() {
        return;
    }
    assert!(matches!(start, Some(ToProgram::Start(_))));
    pipe::send(&mut output, &FromProgram::Ready { card: "no card".into(), own: 0, shared: 0 }.encode())
        .unwrap();
    let its_end = if what == LENDS_INPUT { &input } else { &output }.try_clone().unwrap();
    // What it says once the VMM has had enough of it goes nowhere.
    let mut say = |packet: FromProgram| _ = pipe::send(&mut output, &packet.encode());
    match what {
        DEAF => loop {
            thread::sleep(PATIENCE);
        },
        NOSY => loop {
            say(FromProgram::Hide { number: 1, at: 0 });
        },
        GREEDY => {
            // Windows only makes sure that there would be room, and none of it is used.
            // SAFETY: new memory, which nobody touches.
            let taken = unsafe { VirtualAlloc(std::ptr::null(), 5 << 30, MEM_COMMIT, PAGE_READWRITE) };
            assert!(!taken.is_null());
            thread::sleep(PATIENCE * 2);
        }
        HOARDER => {
            let (high, low) = (1, 1 << 30);
            // SAFETY: a new section of the paging file, with no attributes and no name.
            let taken = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    high,
                    low,
                    std::ptr::null(),
                )
            };
            assert!(!taken.is_null());
            thread::sleep(PATIENCE * 2);
        }
        HASTY => {
            say(FromProgram::Answer { number: 1, sharing: Sharing::None, bytes: vec![1; 4] });
            thread::sleep(PATIENCE * 2);
        }
        CHEAT => {
            say(FromProgram::Take { number: 1, goods: Goods::Memory, amount: CHEATS_WITH.bytes });
            while let Some(packet) = ToProgram::read(&mut input).unwrap() {
                let ToProgram::Message { number, .. } = packet else { continue };
                // What the stand-in shares is a section too, and the VMM looks at that.
                // SAFETY: no file, no attributes and no name.
                let section =
                    unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, 1, null()) };
                assert!(!section.is_null());
                let shared =
                    Shared { handle: section.expose_provenance() as u64, kind: SharedKind::Resource };
                let sharing = Sharing::Offered(shared, CHEATS_WITH);
                say(FromProgram::Answer { number, sharing, bytes: vec![1; 4] });
                say(FromProgram::GiveBack { goods: Goods::Memory, amount: CHEATS_WITH.bytes });
            }
        }
        LENDS_OUTPUT | LENDS_INPUT => {
            let Some(ToProgram::Message { number, .. }) = ToProgram::read(&mut input).unwrap() else {
                return;
            };
            let (handle, mut flags) = (its_end.into_raw_handle(), 0);
            let shared = Shared { handle: handle.expose_provenance() as u64, kind: SharedKind::OlderSync };
            let sharing = Sharing::Offered(shared, Behind::default());
            say(FromProgram::Answer { number, sharing, bytes: vec![1; 4] });
            // It has it no more once the VMM has taken it.
            // SAFETY: Windows checks the handle, and there is a place for the answer.
            while unsafe { GetHandleInformation(handle, &raw mut flags) } != 0 {
                thread::sleep(Duration::from_millis(1));
            }
        }
        TELLING => {
            let wake = |event, release| FromProgram::Notice(Notice::WakeEvent { event, release });
            let mut late = None;
            while let Some(packet) = ToProgram::read(&mut input).unwrap() {
                let ToProgram::Message { number, bytes, .. } = packet else { continue };
                let answer = |status: Status| {
                    let bytes = status.0.to_le_bytes().to_vec();
                    FromProgram::Answer { number, sharing: Sharing::None, bytes }
                };
                let yes = answer(Status::SUCCESS);
                let event = WaitOnCpu::parse(&bytes).map_or(0, |ask| ask.event);
                let ours = wake(event, 1);
                let all = match event {
                    AFTER_ITS_ANSWER => vec![yes, ours],
                    BEFORE_ITS_ANSWER => vec![ours, yes],
                    TWICE => vec![yes, ours.clone(), ours],
                    TWICE_BEFORE => vec![ours.clone(), ours, yes],
                    ANOTHER_EVENT => vec![yes, wake(event + 1, 1)],
                    NOT_LET_GO => vec![yes, wake(event, 0)],
                    REFUSED => vec![ours, answer(Status::UNSUCCESSFUL)],
                    TOO_LATE => {
                        late = Some(ours);
                        vec![yes]
                    }
                    _ => vec![yes],
                };
                all.into_iter().for_each(&mut say);
            }
            if let Some(notice) = late {
                thread::sleep(LATENESS);
                say(notice);
            }
        }
        RINGING => {
            while let Some(packet) = ToProgram::read(&mut input).unwrap() {
                let ToProgram::Message { number, bytes, .. } = packet else { continue };
                let command = MessageHeader::parse(&bytes).unwrap().command;
                let mut answer = vec![0; 4];
                if command == Command::CreateSyncObject {
                    answer = [[7, 0, 0, 0], [7, 0, 0, 0], [0; 4], [0; 4]].concat();
                } else if command == Command::WaitOnCpu {
                    say(FromProgram::Rang(WaitOnCpu::parse(&bytes).unwrap().event as u32));
                }
                say(FromProgram::Answer { number, sharing: Sharing::None, bytes: answer });
            }
        }
        MUTE => while ToProgram::read(&mut input).unwrap().is_some() {},
        SLOW | LOOSE | VERBOSE => {
            if what == SLOW {
                thread::sleep(SLOWNESS);
            }
            let bytes = vec![1; if what == VERBOSE { 600 << 10 } else { 4 }];
            while let Some(packet) = ToProgram::read(&mut input).unwrap() {
                let ToProgram::Message { number, .. } = packet else { continue };
                say(FromProgram::Answer { number, sharing: Sharing::None, bytes: bytes.clone() });
            }
        }
        other => panic!("{other} is no kind of process"),
    }
}

/// More than the pipe has room for.
fn ask_a_lot(guest: &Guest, program: u32) -> Vec<u64> {
    const DATA: usize = 8192;
    let escape = Message::new(Command::DriverEscape).u32(16, DATA as u32).room_for(24 + DATA);
    (0..20).map(|_| guest.send(program, &escape)).collect()
}

#[test]
fn a_process_that_doesnt_listen_or_answer_ends_with_its_program() {
    for child in [DEAF, MUTE] {
        let guest = guest_with(child, 4);
        let one = guest.program();
        let asked = ask_a_lot(&guest, one);
        // This waits for the answer, which comes once nothing of the program is left.
        guest.end(one);
        for transaction in asked {
            guest.answer(transaction);
        }
        guest.is_at_rest();
    }
}

/// It's as healthy as any, and its guest's program would end with it. Here 2000 questions for a setting come at
/// once, and none is refused.
#[test]
fn a_process_that_is_slow_is_waited_for() {
    const LOOKS: u32 = 2;
    /// What Windows' question for a setting has in it: its name takes 520 bytes.
    const SETTING: usize = 552;
    assert!(SLOWNESS > 2 * LOOKS * Duration::from_millis(500));
    let guest = guest_with(SLOW, LOOKS);
    let one = guest.program();
    let mut asked = ask_a_lot(&guest, one);
    let setting = Message::new(Command::QueryAdapter).u32(8, SETTING as u32).room_for(16 + SETTING);
    asked.extend((0..2000).map(|_| guest.send(one, &setting)));
    for transaction in asked {
        assert_eq!(guest.answer(transaction), [1; 4]);
    }
    guest.end(one);
    guest.is_at_rest();
}

/// There is a limit to what waits in the VMM for a process, and to what the process has itself.
#[test]
fn a_process_that_fills_the_pcs_memory_is_ended() {
    // The time for the last two is short here.
    let at_once = [NOSY, HASTY, VERBOSE].map(|child| (child, MOST_LOOKS));
    for (child, most_looks) in at_once.into_iter().chain([(GREEDY, 8), (HOARDER, 8)]) {
        let guest = guest_with(child, most_looks);
        let one = guest.program();
        for transaction in ask_a_lot(&guest, one) {
            let answer = guest.answer(transaction);
            assert!(answer.len() < 600 << 10 && answer != [1; 4], "{child} went on");
        }
        guest.end(one);
        guest.is_at_rest();
    }
}

/// Its kernel's process has the section that this is, and Windows counts all of it for that one.
#[test]
fn a_guest_with_much_memory_keeps_its_kernels_process() {
    const LOOKS: u32 = 4;
    NEXT.set((GPU_PROGRAM, LOOKS));
    let guest = Guest::with_ram(5 << 30, Kernel::StandIn, Vendor::Amd, None, None);
    NEXT.set((GPU_PROGRAM, MOST_LOOKS));
    let device = guest.device(0);
    thread::sleep(Duration::from_millis(500) * LOOKS * 3);
    assert_eq!(
        guest.status(0, &Message::new(Command::DestroyDevice).u32(0, device)),
        Status::SUCCESS,
        "it was ended"
    );
}

/// What is shared stays on its maker's account, so the maker has to keep it until the VMM says
/// otherwise.
#[test]
fn a_process_that_gives_back_what_it_shares_is_ended() {
    let guest = guest_with(CHEAT, MOST_LOOKS);
    let one = guest.program();
    let share = Message::new(Command::CreateSharedObject).u32(0, 1);
    assert_eq!(guest.ask(one, &share), [1; 4]);
    assert_ne!(guest.ask(one, &share), [1; 4], "it went on");
    guest.end(one);
    let accounts = &guest.card.programs.common().accounts;
    assert_eq!(accounts.all(Goods::Memory), CHEATS_WITH.bytes, "it still has a name");
    guest.is_at_rest();
}

/// An end of their own pipe isn't something of the card's, so the VMM doesn't take it as shared.
#[test]
fn a_process_cant_have_the_vmm_keep_an_end_of_their_pipe() {
    for child in [LENDS_OUTPUT, LENDS_INPUT] {
        let guest = guest_with(child, MOST_LOOKS);
        let one = guest.program();
        let create = create_fence(1);
        let created = guest.send(one, &create);
        let asked = ask_a_lot(&guest, one);
        let refused = refusal(create.command, &create.bytes, Status::UNSUCCESSFUL);
        assert_eq!(guest.answer(created), refused, "{child}");
        for transaction in asked {
            guest.answer(transaction);
        }
        guest.end(one);
        guest.is_at_rest();
    }
}

/// What the guest's kernel was told so far without having asked.
pub fn told(guest: &Guest) -> Vec<Vec<u8>> {
    let mut heard = guest.heard.borrow_mut();
    for channel in [&guest.global, &guest.vgpu] {
        heard.extend(std::iter::from_fn(|| channel.pop_to_guest()));
    }
    let notices = heard.iter().filter(|packet| packet.kind == VmbusPacketKind::Inband);
    notices.map(|packet| packet.payload.clone()).collect()
}

/// The guest's kernel hears only of events that it named itself in a message.
#[test]
fn the_guests_kernel_hears_only_what_a_message_asked_for() {
    let one_each = |event| vec![processes::wake(event)];
    for (event, heard, goes_on) in [
        (AFTER_ITS_ANSWER, one_each(AFTER_ITS_ANSWER), true),
        (BEFORE_ITS_ANSWER, one_each(BEFORE_ITS_ANSWER), true),
        (REFUSED, vec![], true),
        (TWICE, one_each(TWICE), false),
        (TWICE_BEFORE, vec![], false),
        (ANOTHER_EVENT, vec![], false),
        (NOT_LET_GO, vec![], false),
    ] {
        let guest = guest_with(TELLING, MOST_LOOKS);
        let (one, two) = (guest.program(), guest.program());
        // That one of another program's is waited for makes no difference.
        assert_eq!(guest.status(two, &wait_on_cpu(1, 1, 1, event + 1)), Status::SUCCESS);
        guest.answer(guest.send(one, &wait_on_cpu(1, 1, 1, event)));
        // What came before this has been dealt with then.
        let next = guest.status(one, &wait_on_cpu(1, 1, 1, 0));
        assert_eq!(next == Status::SUCCESS, goes_on, "{event:#x}");
        assert_eq!(told(&guest), heard, "{event:#x}");
        guest.end(one);
        guest.end(two);
        guest.is_at_rest();
        assert_eq!(told(&guest), heard, "{event:#x}");
        assert_eq!(guest.card.programs.common().asked.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn a_guest_that_has_started_anew_hears_nothing_of_what_the_last_one_asked_for() {
    let guest = guest_with(TELLING, MOST_LOOKS);
    let one = guest.program();
    assert_eq!(guest.status(one, &wait_on_cpu(1, 1, 1, TOO_LATE)), Status::SUCCESS);
    guest.card.channels.iter().for_each(|channel| channel.on_reset());
    guest.open();
    guest.is_at_rest();
    assert_eq!(told(&guest), Vec::<Vec<u8>>::new());
}

/// They are short, so what counts is what each takes beside its bytes.
#[test]
fn only_so_many_messages_can_wait_for_an_answer() {
    let guest = guest_with(MUTE, 4);
    let common = guest.card.programs.common();
    let one_costs = submit(1).to(1).len() - 16 + MESSAGE_COST;
    let most = MOST_ASKED / one_costs;
    let programs = [0; 5].map(|_| guest.program());
    let count = |program| {
        let sent = (0..most + 10).map(|_| guest.send(program, &submit(1))).collect::<Vec<_>>();
        // The last of them is refused, and the refusal comes at once.
        guest.answer(*sent.last().unwrap());
        common.asked.load(Ordering::Relaxed)
    };
    assert_eq!(count(programs[0]), most * one_costs);
    for program in &programs[1..] {
        count(*program);
    }
    let of_all = common.asked.load(Ordering::Relaxed);
    assert!((MOST_ASKED_BY_ALL - one_costs..=MOST_ASKED_BY_ALL).contains(&of_all), "{of_all:#x}");
    programs.into_iter().for_each(|program| guest.end(program));
    guest.is_at_rest();
    assert_eq!(common.asked.load(Ordering::Relaxed), 0);
}

#[test]
fn a_process_whose_jail_isnt_whole_gets_nothing_of_the_guests() {
    let guest = guest_with(LOOSE, MOST_LOOKS);
    let one = guest.program();
    // From the VMM, as the process would have answered with something else.
    assert_eq!(guest.ask(one, &Message::new(Command::CreateDevice).u32(0, 0)), [0; 4]);
    guest.end(one);
    guest.is_at_rest();
}

#[test]
fn a_process_that_doesnt_listen_doesnt_hold_up_a_restart() {
    let guest = guest_with(DEAF, MOST_LOOKS);
    let one = guest.program();
    ask_a_lot(&guest, one);
    let begun = Instant::now();
    while guest.card.programs.process_number(ProgramId(one)).is_none() {
        assert!(begun.elapsed() < PATIENCE, "it doesn't start");
        thread::sleep(Duration::from_millis(1));
    }
    // It has long stopped to read then.
    thread::sleep(Duration::from_secs(1));
    guest.card.channels.iter().for_each(|channel| channel.on_reset());
    guest.is_at_rest();
}
