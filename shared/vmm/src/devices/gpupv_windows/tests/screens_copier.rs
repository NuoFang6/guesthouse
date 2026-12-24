// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's screen, from the messages of a guest's kernel to the pixels in the guest's memory. Two processes are
//! in between, both jailed as for a real guest: the one of the guest's kernel, and the one that has the card copy
//! the screen. In the card's place is Windows' own renderer, which works in software. Where the second process is to
//! go wrong, this test program pretends to be it.

use std::cell::Cell;
use std::io::{self, Write};
use std::os::windows::io::AsHandle;
use std::ptr::null_mut;
use std::sync::atomic::AtomicU32;
use std::sync::mpsc::{Receiver, channel};

use guesthouse_gpupv::copier::HELLO;
use guesthouse_gpupv::copier::wire::{Made, Model, NotMade, Order, Screen, Word};
use guesthouse_gpupv::handles::{given_to, moved_from};
use guesthouse_gpupv::picture::alone::{Drawing, picture, warp};
use guesthouse_gpupv::standin::drawn::drawn;
use guesthouse_messages::queue::Rectangle;
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, UNICODE_STRING};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::super::copier::{Copier, check_surface};
use super::super::program::Out;
use super::processes::kill;
use super::*;
use crate::devices::vmbus::GuestBuffer;

/// This test program is the copier in this role. Behind it is how it's to behave, and which machine's it is.
pub const COPIER: &str = "copies-the-screen=";
/// It's the real one.
const RIGHT: &str = "right";
// The others start as it does, and refuse the first copy. This is what they do with the next.
const DIES: &str = "dies";
const IS_MUTE: &str = "is-mute";
/// It says that another copy is made.
const NAMES_ANOTHER: &str = "names-another";
/// It says so of this one, two times.
const SAYS_IT_TWICE: &str = "says-it-twice";
const TALKS_NONSENSE: &str = "talks-nonsense";
/// It refuses this one too, and says each time what it was told since the last.
const TELLS: &str = "tells";
/// It never says that it's there.
const SLEEPS: &str = "sleeps";
/// It makes this one after [`LATE`], and all others at once.
const IS_LATE: &str = "is-late";

/// Longer than the guest waits for a copy, and shorter than the copier may take for one.
const LATE: Duration = Duration::from_secs(3);
/// A guest hears of a copy that fails within this time, and the copier is gone by then. It has 5.5 seconds for one. The
/// rest is for a PC that is busy with other tests.
const SOON: Duration = Duration::from_secs(10);
const MEMORY: usize = 8 << 20;
/// What is everywhere that no copy may write to.
const GUARD: u8 = 0xA5;
const PRIMARY: u32 = 1;
const STAGING: u32 = 3;
const SMALL: (u32, u32) = (50, 30);

thread_local! {
    /// For the machine that this thread makes next.
    static NEXT: Cell<(&'static str, u32)> = const { Cell::new((RIGHT, 0)) };
}

/// The role of the copier of the machine that is being made. No other process on the PC has the same.
pub fn next() -> String {
    let (how, number) = NEXT.get();
    format!("{COPIER}{how},{}.{number}.", std::process::id())
}

/// The real one of no machine in particular.
pub fn right() -> String {
    format!("{COPIER}{RIGHT}")
}

/// Is the copier.
pub fn run(how: &str) -> io::Result<()> {
    match how.split(',').next() {
        Some(RIGHT) => guesthouse_gpupv::copier::run(),
        Some(how) => pretend(how),
        None => Ok(()),
    }
}

fn pretend(how: &str) -> io::Result<()> {
    let (mut input, mut output) = (io::stdin().lock(), io::stdout());
    if how == SLEEPS {
        loop {
            thread::sleep(PATIENCE);
        }
    }
    output.write_all(HELLO)?;
    let Some(Word::Start(_)) = Word::read(&mut input)? else { return Err(io::ErrorKind::InvalidData.into()) };
    Word::Ready("nothing, as it only pretends".into()).send(&mut output)?;
    output.flush()?;
    let (mut told, mut is_first, mut takes) = (Vec::new(), true, LATE);
    while let Some(word) = Word::read(&mut input)? {
        // It can't be had from one that only pretends, and the surface is made without it.
        if let Word::Model(Model { number, .. }) = word {
            Word::NotCopied { number, kind: NotMade::Refused, why: "it only pretends".into() }
                .send(&mut output)?;
            output.flush()?;
            continue;
        }
        let text = format!("{word:?}");
        told.push(text.split([' ', '(']).next().unwrap_or_default().to_owned());
        let Word::Copy(Order { number, .. }) = word else { continue };
        let copied = |number| Word::Copied { number, made: MADE };
        let answers = match how {
            _ if is_first || how == TELLS => {
                let why = std::mem::take(&mut told).join(" ");
                vec![Word::NotCopied { number, kind: NotMade::Refused, why }]
            }
            DIES => std::process::exit(7),
            NAMES_ANOTHER => vec![copied(number + 1)],
            SAYS_IT_TWICE => vec![copied(number), copied(number)],
            IS_LATE => {
                thread::sleep(std::mem::take(&mut takes));
                vec![copied(number)]
            }
            TALKS_NONSENSE => {
                // As long as it says, and then no word that there is.
                output.write_all(&[8, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0])?;
                Vec::new()
            }
            _ => Vec::new(),
        };
        is_first = false;
        answers.iter().try_for_each(|word| word.send(&mut output))?;
        output.flush()?;
    }
    Ok(())
}

const MADE: Made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };

/// The processes of this program with this at the end of their command line. Those that start others have it in theirs
/// too, but behind something else.
fn processes_with(argument: &str) -> Vec<u32> {
    let this = std::env::current_exe().unwrap();
    let this = this.file_name().unwrap().to_str().unwrap();
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut found = Vec::new();
    // SAFETY: the entry says how long it is. The list is closed once, after its last use.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        assert_ne!(list, INVALID_HANDLE_VALUE);
        let mut is_one = Process32FirstW(list, &mut entry);
        while is_one != 0 {
            let name = entry.szExeFile.split(|&letter| letter == 0).next().unwrap_or_default();
            if String::from_utf16_lossy(name) == this
                && command_line(entry.th32ProcessID).is_some_and(|line| line.contains(argument))
            {
                found.push(entry.th32ProcessID);
            }
            is_one = Process32NextW(list, &mut entry);
        }
        CloseHandle(list);
    }
    found
}

/// `None` if there is no such process any more.
fn command_line(process: u32) -> Option<String> {
    let mut answer = vec![0u64; 0x2000];
    // SAFETY: the buffer is as long as said and aligned for the answer, which points into it.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if process.is_null() {
            return None;
        }
        let bytes = size_of_val(&*answer) as u32;
        let (what, to) = (ProcessCommandLineInformation, answer.as_mut_ptr().cast());
        let status = NtQueryInformationProcess(process, what, to, bytes, null_mut());
        CloseHandle(process);
        if status != 0 {
            return None;
        }
        let line = *answer.as_ptr().cast::<UNICODE_STRING>();
        let line = std::slice::from_raw_parts(line.Buffer, usize::from(line.Length) / 2);
        Some(String::from_utf16_lossy(line))
    }
}

#[track_caller]
fn no_process_with(argument: &str) {
    let until = Instant::now() + SOON;
    while !processes_with(argument).is_empty() {
        assert!(Instant::now() < until, "{argument} is still there");
        thread::sleep(Duration::from_millis(5));
    }
}

/// A guest whose copier behaves like this.
struct Machine {
    guest: Guest,
    /// What its copier's command line has, and no other's.
    argument: String,
}

impl Machine {
    fn new(how: &'static str, hold_in: Option<&Path>) -> Self {
        static MACHINES: AtomicU32 = AtomicU32::new(1);
        NEXT.set((how, MACHINES.fetch_add(1, Ordering::Relaxed)));
        let guest = Guest::with_ram(MEMORY, Kernel::StandIn, Vendor::Amd, hold_in, None);
        Self { guest, argument: format!("{ROLE}{}", next()) }
    }

    #[track_caller]
    fn copier(&self) -> u32 {
        let all = processes_with(&self.argument);
        assert_eq!(all.len(), 1, "{}", self.argument);
        all[0]
    }
}

/// A guest's kernel with a screen.
struct Desk {
    machine: Machine,
    device: u32,
    context: u32,
    lists: Cell<u32>,
}

/// In the guest's memory.
struct Target {
    number: u32,
    pages: Vec<u64>,
    pitch: usize,
}

fn all_of((width, height): (u32, u32)) -> Rectangle {
    Rectangle { left: 0, top: 0, right: width as i32, bottom: height as i32 }
}

impl Desk {
    fn new(how: &'static str, hold_in: Option<&Path>) -> Self {
        Self::of(Machine::new(how, hold_in))
    }

    fn of(machine: Machine) -> Self {
        let device = machine.guest.device(0);
        let mut create = Message::new(Command::CreateContext).u32(4, device).u32(12, 1).u32(24, 0x40);
        let private = create.bytes.len();
        create.bytes.resize(private + 0x40, 0);
        set_u32(&mut create.bytes, private, 0x40);
        let context = u32_at(&machine.guest.ask(0, &create), HEADER_SIZE).unwrap();
        assert_ne!(context, 0);
        Self { machine, device, context, lists: Cell::new(1) }
    }

    /// The private data that the guest gets for such a surface.
    fn described(&self, kind: u32, size: (u32, u32)) -> Vec<u8> {
        const X8R8G8B8: u32 = 22;
        let ask = Message::new(Command::DescribeStandardAllocation).u32(0, kind).u32(4, 1024).u32(8, 0);
        let ask = ask.u32(16, size.0).u32(20, size.1).u32(24, X8R8G8B8).room_for(40);
        let answer = self.machine.guest.ask(0, &ask);
        assert_eq!(u32_at(&answer, 0), Ok(Status::SUCCESS.0));
        let bytes = u32_at(&answer, 4).unwrap() as usize;
        answer[36..36 + bytes].to_vec()
    }

    fn create(&self, message: Message, runtime_data: &[u8], data: &[u8]) -> u32 {
        let message = message.u32(0, self.device).u32(8, runtime_data.len() as u32).u32(12, 0).u32(16, 1);
        let mut message = message.u32(44, data.len() as u32).u32(48, 0);
        message.bytes.extend_from_slice(runtime_data);
        message.bytes.extend_from_slice(data);
        let answer = self.machine.guest.ask(0, &message);
        let number = u32_at(&answer, 0x10).unwrap();
        assert_ne!(number, 0, "{:#x}", u32_at(&answer, 0).unwrap());
        number
    }

    /// A screen's surface. Direct3D knows it if `runtime_data` is from [`drawn`].
    fn screen(&self, size: (u32, u32), runtime_data: &[u8]) -> u32 {
        const NEW_RESOURCE: u32 = 1;
        const OF_A_SCREEN: u32 = 1;
        let create = Message::new(Command::CreateAllocation).u32(20, NEW_RESOURCE).u32(40, OF_A_SCREEN);
        self.create(create, runtime_data, &self.described(PRIMARY, size))
    }

    /// Its pages are in the wrong order, with one before them.
    fn target(&self, size: (u32, u32)) -> Target {
        const IN_THE_GUEST: u32 = 0x20020;
        let create = Message::new(Command::CreateAllocation).u32(20, IN_THE_GUEST).u32(40, 0);
        let number = self.create(create, &[], &self.described(STAGING, size));
        let pitch = (size.0 as usize * 4).next_multiple_of(256);
        let count = (pitch as u64 * u64::from(size.1)).div_ceil(PAGE);
        let pages: Vec<u64> = (1..=count).rev().collect();
        let (guest, list) = (&self.machine.guest, self.lists.replace(self.lists.get() + 1));
        guest.vgpu.lend(list, GuestBuffer::of(&guest.card.programs.common().memory, &pages));
        let set = Message::new(Command::SetGuestPageList).u32(0, self.device).u32(4, number).u32(8, list);
        assert_eq!(guest.status(0, &set), Status::SUCCESS);
        Target { number, pages, pitch }
    }

    fn send(&self, source: u32, target: &Target, part: Rectangle, to: (u32, u32)) -> u64 {
        let copy = Message::new(Command::CopyToStaging).u32(4, self.context).u32(8, source);
        let sides = [part.left, part.top, part.right, part.bottom].map(|side| side as u32);
        let copy = copy.u32(12, target.number).u32(16, sides[0]).u32(20, sides[1]).u32(24, sides[2]);
        let copy = copy.u32(28, sides[3]).u32(32, to.0).u32(36, to.1).u32(52, 0);
        self.machine.guest.send(0, &copy)
    }

    fn answer(&self, sent: u64) -> Status {
        Status(u32_at(&self.machine.guest.answer(sent), 0).unwrap())
    }

    /// The whole surface.
    fn flip(&self, source: u32, target: &Target, size: (u32, u32)) -> Status {
        self.answer(self.send(source, target, all_of(size), (0, 0)))
    }

    /// The first pictures may come before the copier is there, and then the guest hears that they weren't copied.
    #[track_caller]
    fn first_flip(&self, source: u32, target: &Target, size: (u32, u32)) -> Status {
        let until = Instant::now() + PATIENCE;
        loop {
            let status = self.flip(source, target, size);
            if status != Status::UNSUCCESSFUL {
                return status;
            }
            assert!(!processes_with(&self.machine.argument).is_empty(), "the copier is gone");
            assert!(Instant::now() < until, "the copier doesn't start");
        }
    }

    /// Copies a part of [`picture`], and looks at all of the guest's memory.
    #[track_caller]
    fn is_right(
        &self,
        (source, number, size): (u32, u32, (u32, u32)),
        target: &Target,
        part: Rectangle,
        to: (u32, u32),
    ) {
        let memory = &self.machine.guest.card.programs.common().memory;
        let mut wanted = vec![GUARD; MEMORY];
        memory.write_bytes(0, &wanted).unwrap();
        assert_eq!(self.answer(self.send(source, target, part, to)), Status::SUCCESS);
        let picture = picture(size, number);
        let [left, top, right, bottom] = [part.left, part.top, part.right, part.bottom].map(|it| it as usize);
        for y in top..bottom {
            for x in left..right {
                let from = (y * size.0 as usize + x) * 4;
                let to = (y - top + to.1 as usize) * target.pitch + (x - left + to.0 as usize) * 4;
                let to = target.pages[to / PAGE as usize] as usize * PAGE as usize + to % PAGE as usize;
                wanted[to..to + 4].copy_from_slice(&picture[from..from + 4]);
            }
        }
        let mut there = vec![0; MEMORY];
        memory.read_bytes(0, &mut there).unwrap();
        let wrong = there.iter().zip(&wanted).position(|(is, wanted)| is != wanted);
        assert_eq!(wrong, None, "the first wrong byte of {size:?}, part {part:?}");
    }

    /// The process of the guest's kernel is the same as before, and works.
    #[track_caller]
    fn lives(&self, process: u32) {
        assert_ne!(self.machine.guest.device(0), 0);
        assert_eq!(self.machine.guest.windows_number(0), process);
    }
}

#[test]
fn the_guests_memory_gets_the_screen_through_both_processes() {
    let desk = Desk::new(RIGHT, None);
    let mut copier = None;
    // The rows of the first are longer in the guest's memory than the picture is wide.
    for (index, size) in [SMALL, (800, 600), (1024, 768)].into_iter().enumerate() {
        let target = desk.target(size);
        let numbers = [2 * index as u32 + 1, 2 * index as u32 + 2];
        let screens = numbers.map(|number| (desk.screen(size, &drawn(size, number)), number, size));
        assert_eq!(desk.first_flip(screens[0].0, &target, size), Status::SUCCESS);
        for screen in [screens[1], screens[0], screens[1]] {
            desk.is_right(screen, &target, all_of(size), (0, 0));
        }
        let part = Rectangle { left: 10, top: 5, right: 40, bottom: 25 };
        desk.is_right(screens[0], &target, part, (3, 2));
        // It's the same one all the time.
        let now = desk.machine.copier();
        assert_eq!(*copier.get_or_insert(now), now);
    }
    let argument = desk.machine.argument.clone();
    drop(desk);
    no_process_with(&argument);
}

#[test]
fn a_copier_that_goes_wrong_costs_the_guest_no_more_than_its_copies() {
    let failed = Status::UNSUCCESSFUL;
    for (how, status) in [
        (DIES, failed),
        (IS_MUTE, failed),
        (NAMES_ANOTHER, failed),
        (TALKS_NONSENSE, failed),
        (SAYS_IT_TWICE, Status::SUCCESS),
    ] {
        let desk = Desk::new(how, None);
        let (screen, target) = (desk.screen(SMALL, &[]), desk.target(SMALL));
        assert_eq!(desk.first_flip(screen, &target, SMALL), Status::NOT_SUPPORTED, "{how}");
        desk.machine.copier();
        let process = desk.machine.guest.windows_number(0);
        let begun = Instant::now();
        assert_eq!(desk.flip(screen, &target, SMALL), status, "{how}");
        assert!(begun.elapsed() < SOON, "{how}: the guest waited for {:?}", begun.elapsed());
        no_process_with(&desk.machine.argument);
        // No other is started.
        for _ in 0..3 {
            assert_eq!(desk.flip(screen, &target, SMALL), failed, "{how}");
        }
        assert!(processes_with(&desk.machine.argument).is_empty(), "{how}");
        desk.lives(process);
    }
}

/// As when a program's work failed, and the card gets to the copy only after that.
#[test]
fn a_copy_that_comes_late_after_a_failure_leaves_the_guest_its_card_and_its_copier() {
    let desk = Desk::new(IS_LATE, None);
    let (screen, target) = (desk.screen(SMALL, &[]), desk.target(SMALL));
    assert_eq!(desk.first_flip(screen, &target, SMALL), Status::NOT_SUPPORTED);
    let (copier, process) = (desk.machine.copier(), desk.machine.guest.windows_number(0));
    desk.machine.guest.card.programs.common().brake.work_failed(Instant::now());
    let begun = Instant::now();
    assert_eq!(desk.flip(screen, &target, SMALL), Status::UNSUCCESSFUL, "the guest doesn't wait for so long");
    // Until it's over there are no others, and then there are.
    while desk.flip(screen, &target, SMALL) != Status::SUCCESS {
        assert!(begun.elapsed() < LATE + SOON, "there are no more copies");
        thread::sleep(Duration::from_millis(50));
    }
    assert!(begun.elapsed() >= LATE);
    assert_eq!(desk.flip(screen, &target, SMALL), Status::SUCCESS);
    assert_eq!(desk.machine.copier(), copier);
    let common = desk.machine.guest.card.programs.common();
    assert!(!common.is_copier_over.load(Ordering::SeqCst));
    assert!(!common.brake.is_on(), "it was one failure");
    desk.lives(process);
}

/// One that never comes is a failure like any other.
#[test]
fn a_copy_that_hangs_after_a_failure_takes_the_card_from_the_guest() {
    let desk = Desk::new(IS_MUTE, None);
    let (screen, target) = (desk.screen(SMALL, &[]), desk.target(SMALL));
    assert_eq!(desk.first_flip(screen, &target, SMALL), Status::NOT_SUPPORTED);
    let brake = &desk.machine.guest.card.programs.common().brake;
    brake.work_failed(Instant::now());
    assert!(!brake.is_on());
    let begun = Instant::now();
    desk.send(screen, &target, all_of(SMALL), (0, 0));
    while !brake.is_on() {
        assert!(begun.elapsed() < SOON, "the guest still has the card");
        thread::sleep(Duration::from_millis(5));
    }
    no_process_with(&desk.machine.argument);
    desk.machine.guest.is_at_rest();
}

/// How a guest can end while a copy is under way.
#[derive(Debug, Clone, Copy)]
enum End {
    ItsProcessDies,
    ItIsReset,
    TheMachineGoes,
}

#[test]
fn a_guest_that_ends_in_the_middle_takes_its_copier_with_it() {
    for how in [IS_MUTE, SLEEPS] {
        for end in [End::ItsProcessDies, End::ItIsReset, End::TheMachineGoes] {
            let desk = Desk::new(how, None);
            let (screen, target) = (desk.screen(SMALL, &[]), desk.target(SMALL));
            if how == IS_MUTE {
                assert_eq!(desk.first_flip(screen, &target, SMALL), Status::NOT_SUPPORTED);
            }
            let sent = desk.send(screen, &target, all_of(SMALL), (0, 0));
            let until = Instant::now() + PATIENCE;
            while processes_with(&desk.machine.argument).is_empty() {
                assert!(Instant::now() < until, "there is no copier");
                thread::sleep(Duration::from_millis(1));
            }
            let (guest, argument) = (&desk.machine.guest, desk.machine.argument.clone());
            match end {
                End::ItsProcessDies => {
                    kill(guest.windows_number(0));
                    assert_eq!(desk.answer(sent), Status::UNSUCCESSFUL, "{how}");
                }
                End::ItIsReset => {
                    guest.card.channels.iter().for_each(|channel| channel.on_reset());
                    guest.is_at_rest();
                }
                End::TheMachineGoes => drop(desk),
            }
            no_process_with(&argument);
        }
    }
}

/// It stays over for the guest's next kernel too.
#[test]
fn a_guest_that_starts_again_in_the_middle_of_a_copy_that_hangs_gets_no_other_copier() {
    let desk = Desk::new(IS_MUTE, None);
    let (screen, target) = (desk.screen(SMALL, &[]), desk.target(SMALL));
    assert_eq!(desk.first_flip(screen, &target, SMALL), Status::NOT_SUPPORTED);
    desk.send(screen, &target, all_of(SMALL), (0, 0));
    let is_over = || desk.machine.guest.card.programs.common().is_copier_over.load(Ordering::SeqCst);
    assert!(!is_over());
    // The process that asks for the copy gets to it first.
    thread::sleep(Duration::from_millis(500));
    let guest = &desk.machine.guest;
    guest.card.channels.iter().for_each(|channel| channel.on_reset());
    guest.is_at_rest();
    assert!(is_over());
    no_process_with(&desk.machine.argument);
    guest.open();
    let desk = Desk::of(desk.machine);
    let (screen, target) = (desk.screen(SMALL, &[]), desk.target(SMALL));
    for _ in 0..3 {
        assert_eq!(desk.flip(screen, &target, SMALL), Status::UNSUCCESSFUL);
        assert!(processes_with(&desk.machine.argument).is_empty());
    }
    assert!(!desk.machine.guest.card.programs.common().brake.is_on(), "it was one failure");
}

#[test]
fn work_that_is_only_recorded_starts_no_copier() {
    let folder = tempfile::tempdir().unwrap();
    let desk = Desk::new(RIGHT, Some(folder.path()));
    let (screen, target) = (desk.screen(SMALL, &drawn(SMALL, 1)), desk.target(SMALL));
    let process = desk.machine.guest.windows_number(0);
    for _ in 0..3 {
        assert_eq!(desk.flip(screen, &target, SMALL), Status::NOT_SUPPORTED);
        assert!(processes_with(&desk.machine.argument).is_empty());
    }
    // A word about copies would have ended it.
    desk.lives(process);
}

/// The stand-in's own memory is shared by a handle too, but Direct3D doesn't know it.
#[test]
fn a_surface_that_direct3d_cant_open_ends_the_real_copier_and_no_more() {
    let desk = Desk::new(RIGHT, None);
    // One that comes without any data would get some that Direct3D knows.
    let (screen, target) = (desk.screen(SMALL, b"not Direct3D's"), desk.target(SMALL));
    let process = desk.machine.guest.windows_number(0);
    let until = Instant::now() + PATIENCE;
    loop {
        assert_eq!(desk.flip(screen, &target, SMALL), Status::UNSUCCESSFUL);
        if processes_with(&desk.machine.argument).is_empty() {
            break;
        }
        assert!(Instant::now() < until, "the copier is still there");
    }
    assert_eq!(desk.flip(screen, &target, SMALL), Status::UNSUCCESSFUL);
    desk.lives(process);
}

/// The name that this process has for itself.
fn this() -> BorrowedHandle<'static> {
    // SAFETY: it's always good, and there is nothing to close.
    unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) }
}

/// Memory to share, as a handle that whoever gets the number is to close.
fn section() -> u64 {
    // SAFETY: no attributes, no name and no file.
    let section = unsafe {
        CreateFileMappingW(INVALID_HANDLE_VALUE, null_mut(), PAGE_READWRITE, 0, PAGE as u32, null_mut())
    };
    assert!(!section.is_null());
    section as u64
}

/// The VMM's side of a copier, with this test in the place of the process of the guest's kernel.
struct Asker {
    copier: Copier,
    said: Receiver<Out>,
    number: Cell<u64>,
    machine: Machine,
}

impl Asker {
    fn new(how: &'static str) -> Self {
        let machine = Machine::new(how, None);
        let (to, said) = channel();
        let copier =
            Copier::new(&machine.guest.card.programs.shared(), ProgramId::KERNEL, this(), to).unwrap();
        Self { copier, said, number: Cell::new(0), machine }
    }

    fn says(&self, word: Word) -> io::Result<()> {
        self.copier.take(this(), word)
    }

    fn opens(&self, surface: u64) {
        self.says(Word::Open { surface, handle: section() }).unwrap();
    }

    /// Why there is no copy.
    fn asks(&self, surface: u64, size: (u32, u32), part: Rectangle) -> (NotMade, String) {
        let number = self.number.replace(self.number.get() + 1);
        let order = Order { number, surface, size, part, pitch: None, within: 2000 };
        self.says(Word::Copy(order)).unwrap();
        loop {
            match self.said.recv_timeout(PATIENCE).expect("an answer") {
                Out::Copier(Word::Buffer { handle, bytes }) => {
                    assert!(bytes >= u64::from(size.0) * u64::from(size.1) * 4);
                    drop(moved_from(this(), handle).unwrap());
                }
                Out::Copier(Word::Begun { number: of }) => assert_eq!(of, number),
                Out::Copier(Word::NotCopied { number: of, kind, why }) => {
                    assert_eq!(of, number);
                    return (kind, why);
                }
                _ => panic!("something else came"),
            }
        }
    }

    /// What the copier was told for it.
    fn told(&self, surface: u64, size: (u32, u32)) -> String {
        let until = Instant::now() + PATIENCE;
        loop {
            match self.asks(surface, size, all_of(size)) {
                (NotMade::Refused, told) => return told,
                (NotMade::NotYet, _) => assert!(Instant::now() < until, "it doesn't start"),
                (NotMade::Failed, why) => panic!("{why}"),
            }
        }
    }
}

#[test]
fn the_copier_hears_only_of_what_the_vmm_has_checked() {
    let asker = Asker::new(TELLS);
    // What isn't a surface goes nowhere, nor does a handle that is none.
    let event = crate::os::new_notify_event().unwrap();
    let event = given_to(this(), event.as_handle(), None).unwrap();
    for handle in [event, 0, 0xFFFF_FFFF_FFFF_FFFF] {
        assert!(asker.says(Word::Open { surface: 1, handle }).is_err(), "{handle:#x}");
    }
    // These are for others to say.
    for word in [
        Word::Start(Screen::Warp),
        Word::Buffer { handle: 4, bytes: 4 },
        Word::Copied { number: 1, made: MADE },
    ] {
        assert!(asker.says(word).is_err());
    }

    let is_the_vmms = |answer: (NotMade, String)| {
        assert_eq!(answer, (NotMade::Refused, "the VMM doesn't pass such an order on".into()));
    };
    is_the_vmms(asker.asks(1, SMALL, all_of(SMALL)));
    asker.opens(1);
    for part in [
        all_of((51, 30)),
        all_of((50, 31)),
        all_of((0, 0)),
        Rectangle { left: -1, ..all_of(SMALL) },
        Rectangle { left: 40, right: 30, ..all_of(SMALL) },
        Rectangle { left: i32::MIN, top: i32::MIN, right: i32::MAX, bottom: i32::MAX },
    ] {
        is_the_vmms(asker.asks(1, SMALL, part));
    }
    // Inside of the surface as the guest says it, and larger than any screen.
    is_the_vmms(asker.asks(1, (20_000, 20_000), all_of((20_000, 20_000))));
    assert!(processes_with(&asker.machine.argument).is_empty(), "nothing of that needs a copier");

    assert_eq!(asker.told(1, SMALL), "Buffer Open Copy");
    assert_eq!(asker.told(1, SMALL), "Copy");
    asker.opens(2);
    assert_eq!(asker.told(2, (10, 10)), "Open Copy");
    assert_eq!(asker.told(1, (800, 600)), "Buffer Copy");
    asker.says(Word::Forget { surface: 1 }).unwrap();
    is_the_vmms(asker.asks(1, SMALL, all_of(SMALL)));
    assert_eq!(asker.told(2, SMALL), "Forget Copy");

    let argument = asker.machine.argument.clone();
    asker.machine.copier();
    drop(asker);
    no_process_with(&argument);
}

#[test]
fn only_a_surface_of_the_cards_is_one_where_there_is_a_card() {
    let kinds = [Kernel::StandIn, Kernel::Windows];
    let is_one = |handle: BorrowedHandle<'_>| kinds.map(|kernel| check_surface(handle, kernel).is_ok());
    let drawing = Drawing::on(warp().unwrap(), SMALL).unwrap();
    assert_eq!(is_one(drawing.handle.as_handle()), [true, true]);
    let section = moved_from(this(), section()).unwrap();
    assert_eq!(is_one(section.as_handle()), [true, false]);
    let event = crate::os::new_notify_event().unwrap();
    let event = moved_from(this(), given_to(this(), event.as_handle(), None).unwrap()).unwrap();
    assert_eq!(is_one(event.as_handle()), [false, false]);
}
