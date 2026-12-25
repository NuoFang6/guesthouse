// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The process of one guest program, as the VMM sees it: a queue of what it's to be told, and a thread that takes
//! in what it says. Nobody who has something for it waits for it.

use std::collections::HashMap;
use std::io::{self, BufReader, PipeReader, PipeWriter};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_gpupv::copier::wire::Word;
use guesthouse_gpupv::guest::Span;
use guesthouse_gpupv::handles::check_shared;
use guesthouse_gpupv::picture::wire;
use guesthouse_gpupv::pipe::{self, FromProgram, Shared, Sharing, Start, ToProgram};
use guesthouse_gpupv::process::wait_for_jail;
use guesthouse_gpupv::program::{Limits, refusal};
use guesthouse_gpupv::{ProgramId, Which};
use guesthouse_messages::notice::Notice;
use guesthouse_messages::{Command, Status};
use windows_sys::Win32::System::IO::CancelIoEx;
use windows_sys::Win32::System::Memory::{FILE_MAP_READ, FILE_MAP_WRITE};

use super::accounts::Accounts;
use super::brake::Brake;
use super::channel::{Line, Reply};
use super::copier::{Copier, Shared as SharedCopier};
use super::count::Count;
use super::gave_up::GaveUp;
use super::held::Records;
use super::log::{Log, each_line};
use super::notices::{Asks, Notices, Told, asked_for};
use super::outside::{self, Known, Outside, Seen};
use super::pc_memory::PcMemory;
use super::shares::{Shares, What};
use super::starter::{Process, Started, Starter};
use super::starts::{Caller, Place, Starts};
use super::window::Window;
use crate::mem::GuestMemory;

/// What messages may take that are on their way or unanswered, of one program and of all together. A guest that
/// sends more isn't waiting for its answers: a program's threads wait for most of theirs, so a busy one has some
/// hundred on the way. The longest has half a megabyte, and a surface in the guest's own pages needs several.
pub const MOST_ASKED: usize = 16 << 20;
pub const MOST_ASKED_BY_ALL: usize = 64 << 20;
/// What a message takes beside its bytes, in the table, in the queue and for its answer. It's rounded up, as most
/// messages are shorter than this and would count for next to nothing.
pub const MESSAGE_COST: usize = 512;
/// No packet of the guest's bus is longer, so a longer answer can't get there.
const LONGEST_ANSWER: usize = 512 << 10;
/// Questions of a process that it hasn't taken the answer to. Each of its threads waits for its own.
const MOST_QUESTIONS: usize = 1024;
/// How long a process may take to end by itself once the pipe is closed.
/// One whose device was just given up waits for the work of that, and tells how it went before it ends.
const LAST_LOOK: Duration = Duration::from_secs(7);
/// How often it's looked after. What it may take is counted in these and not by the clock, which goes on while the
/// PC sleeps.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// It may take so many to give everything back after its guest's last message. If it takes as long to say hello, or
/// to take in one packet, the log says so and nothing else happens: it has a thread that does nothing but read, but
/// on a PC that has too much to do that gets no turn either.
pub const MOST_LOOKS: u32 = 120;
/// The same once it's to end whatever it is at. Somebody waits for that, like a guest that restarts.
const LAST_LOOKS: u32 = 4;
/// How often it's tried again to take memory out of the guest, when Windows refuses that.
const HIDE_AGAIN: Duration = Duration::from_secs(1);
/// How often those are looked for that still wait at a pipe of a process that is over.
const CUT_AGAIN: Duration = Duration::from_millis(5);

/// For how long all processes may have far more than they asked for. Half a minute, as Windows frees memory a while
/// after its program has given it back.
pub fn patience(most_looks: u32) -> Duration {
    LOOK_EVERY * most_looks / 2
}

/// What all programs of a guest have in common.
pub struct Common {
    pub which: Which,
    pub starter: Starter,
    pub memory: Arc<GuestMemory>,
    pub window: Window,
    pub shares: Shares,
    /// What each program has of what the guest may have only so much of.
    pub accounts: Accounts,
    pub log: Arc<Log>,
    pub limits: Limits,
    /// Where work is recorded, if it isn't given to the card.
    pub records: Option<Records>,
    pub brake: Arc<Brake>,
    /// The process that copied the screen was ended, and there is no other as long as this VMM runs, even if the
    /// guest starts again.
    pub is_copier_over: AtomicBool,
    pub copier: SharedCopier,
    /// The guest's kernel hears from the host here.
    pub notices: Arc<Line>,
    /// What messages without an answer take, of all programs.
    pub asked: AtomicUsize,
    /// What the processes really have.
    pub outside: Outside,
    /// [`MOST_LOOKS`], but in a test that waits for them.
    pub most_looks: u32,
    pub pc: PcMemory,
    /// Where they wait for the start of their processes.
    pub starts: Arc<Starts>,
}

/// A message, on its way to a process.
pub struct Message {
    pub command: Command,
    pub bytes: Vec<u8>,
    /// The guest is Linux.
    pub linux: bool,
    /// The number of something shared that it names.
    pub names: Option<u32>,
    pub reply: Reply,
}

pub enum Out {
    Message {
        number: u64,
        linux: bool,
        share_by: u32,
        given: Option<Arc<What>>,
        bytes: Arc<[u8]>,
    },
    Packet(ToProgram),
    /// About the copies of the screen.
    Copier(Word),
    /// Nothing comes after this.
    End,
}

/// A message without an answer yet.
struct Asked {
    command: Command,
    bytes: Arc<[u8]>,
    names: Option<u32>,
    share_by: Option<u32>,
    /// What it has to do with what the guest is told later.
    asks: Option<Asks>,
    reply: Reply,
}

/// What a message of so many bytes counts for.
fn cost(bytes: &[u8]) -> usize {
    bytes.len() + MESSAGE_COST
}

#[derive(Default)]
struct Asking {
    next: u64,
    /// The process has got those before this.
    given: u64,
    open: HashMap<u64, Asked>,
    /// A message that the guest is yet to be told something for counts on after its answer, without its bytes.
    notices: Notices,
    cost: usize,
    /// The process is gone, and answers nothing any more.
    over: bool,
}

impl Asking {
    /// What the process was given and hasn't answered, the oldest first. If it ended by a fault, one of these is
    /// most likely why.
    fn at_work(&self) -> String {
        const MOST: usize = 4;
        let mut open: Vec<_> = self.open.iter().filter(|(number, _)| **number < self.given).collect();
        open.sort_unstable_by_key(|(number, _)| **number);
        let first: Vec<_> = open.iter().take(MOST).map(|(_, asked)| format!("{:?}", asked.command)).collect();
        match open.len().saturating_sub(MOST) {
            _ if first.is_empty() => String::new(),
            0 => format!(", at work on {}", first.join(", ")),
            more => format!(", at work on {} and {more} more", first.join(", ")),
        }
    }
}

pub struct Program {
    id: ProgramId,
    is_32_bit: bool,
    common: Arc<Common>,
    to: Sender<Out>,
    asking: Mutex<Asking>,
    /// Whether the guest may be shown anything more. It's held while that is done.
    may_show: Mutex<bool>,
    /// Its place in the line of those that are to be started.
    in_line: Caller,
    ended: Mutex<bool>,
    ending: Condvar,
    /// These hear that it has ended.
    last: Mutex<Vec<Reply>>,
    /// Answers to the process' own questions, on their way.
    questions: AtomicUsize,
    /// Copies of the screen that it wants and hasn't been told of how they went.
    copies: AtomicUsize,
    /// Windows' number of the process.
    process: AtomicU32,
    /// Its handle to the guest's memory, if it was given one.
    lent: AtomicU64,
    /// Goes up as the process is given something and once more when it has that, so it's odd meanwhile.
    given: AtomicU64,
    /// The guest has sent its last message.
    last_asked: AtomicBool,
    /// It's to end whatever it is at.
    stopping: AtomicBool,
    /// Nobody takes back the names of what it shares.
    is_forgotten: AtomicBool,
    /// The guest's kernel is gone, or has ended the program, so nobody uses its places any more.
    is_nobodys: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The guest makes something with these that others can open, if it wants that.
fn may_share(command: Command) -> bool {
    matches!(command, Command::CreateAllocation | Command::CreateSyncObject | Command::CreateSharedObject)
}

impl Program {
    /// It starts in its own time, after those have ended that were there `before`.
    pub fn start(
        common: Arc<Common>,
        id: ProgramId,
        is_32_bit: bool,
        before: Vec<Arc<Self>>,
        place: Place,
    ) -> io::Result<Arc<Self>> {
        let (to, queue) = channel();
        let program = Arc::new(Self {
            id,
            is_32_bit,
            common,
            to,
            asking: Mutex::default(),
            may_show: Mutex::new(true),
            in_line: place.caller(),
            ended: Mutex::new(false),
            ending: Condvar::new(),
            last: Mutex::default(),
            questions: AtomicUsize::new(0),
            copies: AtomicUsize::new(0),
            process: AtomicU32::new(0),
            lent: AtomicU64::new(0),
            given: AtomicU64::new(0),
            last_asked: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            is_forgotten: AtomicBool::new(false),
            is_nobodys: AtomicBool::new(false),
        });
        let its = Arc::clone(&program);
        thread::Builder::new().name(format!("gpu-{:x}", id.0)).spawn(move || {
            for one in before {
                one.wait(None);
            }
            its.run(&queue, place);
        })?;
        Ok(program)
    }

    pub fn id(&self) -> ProgramId {
        self.id
    }

    /// Windows' number of its process, once that is there.
    pub fn process(&self) -> u32 {
        self.process.load(Ordering::Relaxed)
    }

    /// Counts a message that is about to be sent, or says who has too many.
    fn count(&self, asking: &mut Asking, bytes: &[u8]) -> Result<(), &'static str> {
        let cost = cost(bytes);
        if asking.cost + cost > MOST_ASKED {
            return Err("it has");
        }
        let with_it = |all| Some(all + cost).filter(|&all| all <= MOST_ASKED_BY_ALL);
        let all = self.common.asked.try_update(Ordering::Relaxed, Ordering::Relaxed, with_it);
        all.map_err(|_| "the guest has")?;
        asking.cost += cost;
        Ok(())
    }

    fn count_less(&self, asking: &mut Asking, cost: usize) {
        asking.cost -= cost;
        self.common.asked.fetch_sub(cost, Ordering::Relaxed);
    }

    /// Whether the process will hear it. If not, it's answered here.
    pub fn ask(&self, message: Message) -> bool {
        let Message { command, bytes, linux, names, reply } = message;
        let shares = &self.common.shares;
        let named = names.and_then(|number| Some((number, shares.asked(number)?)));
        let (names, given) = named.unzip();
        let mut asking = lock(&self.asking);
        let counted = if asking.over { Err(None) } else { self.count(&mut asking, &bytes).map_err(Some) };
        if let Err(why) = counted {
            drop(asking);
            if let Some(who) = why {
                self.say(format_args!("{command:?} was refused: {who} too many messages without an answer"));
            }
            if let Some(number) = names {
                shares.answered(number);
            }
            reply.send(refusal(command, &bytes, Status::UNSUCCESSFUL));
            return false;
        }
        let share_by = if may_share(command) { shares.new_number(self.id) } else { None };
        if share_by.is_none() && may_share(command) {
            self.say(format_args!(
                "there is no number left to share what {command:?} makes, if that is to be"
            ));
        }
        let bytes: Arc<[u8]> = bytes.into();
        let number = asking.next;
        asking.next += 1;
        let asks = asked_for(command, &bytes);
        if let Some(asks) = asks {
            asking.notices.ask(asks, reply.is_wanted());
        }
        let asked = Asked { command, bytes: Arc::clone(&bytes), names, share_by, asks, reply };
        asking.open.insert(number, asked);
        // Still locked, so that messages get there in their order.
        let _ = self.to.send(Out::Message { number, linux, share_by: share_by.unwrap_or(0), given, bytes });
        true
    }

    /// The guest ends the program: `message` is the last, and is answered once nothing of it is left.
    pub fn end(&self, message: Message) {
        let Message { command, bytes, linux, names, reply } = message;
        // Before the look whether it has ended: one of the two sees the other.
        self.is_nobodys.store(true, Ordering::Relaxed);
        lock(&self.last).push(reply);
        if self.has_ended() {
            self.give_up_places();
            return self.answer_the_last();
        }
        self.last_asked.store(true, Ordering::Relaxed);
        self.in_line.look_again();
        // The process gives everything back before it answers this one.
        if !self.ask(Message { command, bytes, linux, names, reply: Reply::unwanted() }) {
            self.stop();
        }
    }

    /// Ends the process, whatever it is at.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.in_line.look_again();
        let _ = self.to.send(Out::End);
    }

    /// The guest's kernel that knew it is gone, or has lost the card. So the names of what it shares end with it.
    pub fn forget(&self) {
        self.is_forgotten.store(true, Ordering::Relaxed);
    }

    pub fn is_forgotten(&self) -> bool {
        self.is_forgotten.load(Ordering::Relaxed)
    }

    /// The guest has given up the places where it saw this program's memory.
    pub fn give_up_places(&self) {
        self.is_nobodys.store(true, Ordering::Relaxed);
        self.common.window.hide_all_of(self.id);
    }

    /// Waits until nothing of the program is left, and says whether that is so.
    pub fn wait(&self, until: Option<Instant>) -> bool {
        let mut ended = lock(&self.ended);
        while !*ended {
            ended = match until.map(|until| until.saturating_duration_since(Instant::now())) {
                None => self.ending.wait(ended).unwrap_or_else(|e| e.into_inner()),
                Some(Duration::ZERO) => return false,
                Some(left) => self.ending.wait_timeout(ended, left).unwrap_or_else(|e| e.into_inner()).0,
            };
        }
        true
    }

    pub fn has_ended(&self) -> bool {
        *lock(&self.ended)
    }

    fn answer_the_last(&self) {
        for reply in std::mem::take(&mut *lock(&self.last)) {
            reply.send(Status::SUCCESS.0.to_le_bytes().to_vec());
        }
    }

    fn say(&self, what: std::fmt::Arguments<'_>) {
        self.common.log.say(self.id, what);
    }

    /// Whether anybody still wants its process, which isn't there yet. If the guest has ended the program, there is
    /// nothing that a process would have to give back.
    fn is_wanted(&self) -> bool {
        let is_over = |sign: &AtomicBool| sign.load(Ordering::Relaxed);
        !is_over(&self.stopping) && !is_over(&self.last_asked) && !self.common.brake.is_on()
    }

    /// From the process' start to its end. There is none if nobody wants it any more before its turn comes.
    fn run(&self, queue: &Receiver<Out>, place: Place) {
        if let Some(turn) = place.turn(|| self.is_wanted()) {
            let launched = self.launch();
            drop(turn);
            match launched {
                Ok(process) => self.serve(process, queue),
                Err(e) => self.say(format_args!("its process can't be started: {e}")),
            }
        }
        // In this order, so that memory which others still have counts all the time.
        self.common.shares.gone(self.id);
        if self.is_forgotten() {
            // It may have shared something after all names were ended.
            self.common.shares.end_names(Some(self.id));
        }
        self.common.accounts.gone(self.id);
        self.common.outside.gone(self.id);
        let left = {
            let mut asking = lock(&self.asking);
            asking.over = true;
            self.common.asked.fetch_sub(std::mem::take(&mut asking.cost), Ordering::Relaxed);
            std::mem::take(&mut asking.open)
        };
        for asked in left.into_values() {
            if let Some(number) = asked.share_by {
                self.common.shares.unused(self.id, number);
            }
            if let Some(number) = asked.names {
                self.common.shares.answered(number);
            }
            asked.reply.send(refusal(asked.command, &asked.bytes, Status::UNSUCCESSFUL));
        }
        let mut ended = lock(&self.ended);
        if self.is_nobodys.load(Ordering::Relaxed) {
            // It may have lost them after they were given up. Once it has ended, another with its number may have some.
            self.give_up_places();
        }
        *ended = true;
        drop(ended);
        self.ending.notify_all();
        self.answer_the_last();
    }

    fn launch(&self) -> io::Result<Started> {
        let started = self.common.starter.start(self.id)?;
        self.process.store(started.process.number(), Ordering::Relaxed);
        Ok(started)
    }

    /// Waits until the process is there, and tells it what it is. One that isn't jailed as it should be hears
    /// nothing, of the guest neither.
    fn greet(&self, mut from: &PipeReader, mut to: &PipeWriter, process: &Process) -> io::Result<()> {
        let missing = self.while_it_listens(|| wait_for_jail(&mut from))?.missing();
        if !missing.is_empty() {
            return Err(io::Error::other(format!("its jail lacks {}", missing.join(", "))));
        }
        let memory = if self.id == ProgramId::KERNEL { Some(self.guest_memory(process)?) } else { None };
        let start = Start {
            which: self.common.which,
            program: self.id,
            is_32_bit: self.is_32_bit,
            limits: self.common.limits,
            memory,
        };
        self.while_it_listens(|| pipe::send(&mut to, &ToProgram::Start(start).encode()))
    }

    /// Does what takes as long as the process likes, and has [`Self::look_after`] see that.
    fn while_it_listens<T>(&self, what: impl FnOnce() -> T) -> T {
        self.given.fetch_add(1, Ordering::Relaxed);
        let done = what();
        self.given.fetch_add(1, Ordering::Relaxed);
        done
    }

    /// Why the process has to go for what it has, if it does.
    fn look_at(&self, process: &Process, count: &mut Count) -> Option<String> {
        let common = &self.common;
        let seen = outside::of_process(process.as_handle()).ok()?;
        let (its, most) = common.accounts.memory_of(self.id);
        let card = common.starter.memory_of(self.process());
        if let Some(line) = count.look(card, its) {
            self.say(format_args!("{line}"));
        }
        let card = card.flatten().unwrap_or(0);
        let sections = seen.sections.saturating_sub(self.lent_to(process));
        let known = Known { card: its, opened: common.shares.opened_by(self.id) };
        common.outside.note(self.id, Seen { card, sections, ..seen }, known, most, Instant::now())
    }

    /// How much of its sections is the guest's memory, which it has from us. It's taken off only while the process
    /// still has it.
    fn lent_to(&self, process: &Process) -> u64 {
        let (lent, memory) = (self.lent.load(Ordering::Relaxed), &self.common.memory);
        let has_it = lent != 0 && process.still_has(lent, section_of(memory));
        if has_it { memory.size() as u64 } else { 0 }
    }

    /// Ends the process if it keeps its program from ending, or if it has more than its account says. While its program
    /// goes on, one that is slow is waited for.
    ///
    /// However it ends, that is seen here, and what the guest was shown of its memory is taken back.
    fn look_after(&self, process: &Process, pipes: &[Pipe]) {
        let most = self.common.most_looks;
        let (mut before, mut stuck, mut ending) = (0, 0, 0);
        let mut count = Count::default();
        while !process.ends_within(LOOK_EVERY) {
            if let Some(why) = self.look_at(process, &mut count) {
                self.say(format_args!("its process is ended, as {why}"));
                break;
            }
            let given = self.given.load(Ordering::Relaxed);
            stuck = if given % 2 == 1 && given == before { stuck + 1 } else { 0 };
            before = given;
            if self.stopping.load(Ordering::Relaxed) && stuck >= LAST_LOOKS.min(most) {
                self.say(format_args!("its process doesn't listen any more"));
                break;
            }
            if stuck == most {
                let seconds = (LOOK_EVERY * most).as_secs();
                self.say(format_args!(
                    "its process has taken in nothing for {seconds} seconds. It's waited for, as the PC may be busy"
                ));
            }
            ending += u32::from(self.last_asked.load(Ordering::Relaxed));
            if ending == most {
                self.say(format_args!("its process doesn't give back what it has"));
                self.stop();
            }
        }
        self.hide_all();
        // It does nothing to one that has ended.
        process.kill();
        self.stop();
        cut_loose(pipes);
    }

    /// Gives the process the section that the guest's memory is, and says what is where in it.
    fn guest_memory(&self, process: &Process) -> io::Result<(u64, Vec<Span>)> {
        let memory = &self.common.memory;
        let section = process.give(section_of(memory), Some(FILE_MAP_READ | FILE_MAP_WRITE))?;
        self.lent.store(section, Ordering::Relaxed);
        let span = |span: crate::mem::GuestRamSpan| Span {
            guest: span.gpa,
            offset: span.mem_offset as u64,
            bytes: span.size as u64,
        };
        Ok((section, memory.ram_spans().into_iter().map(span).collect()))
    }

    fn serve(&self, started: Started, queue: &Receiver<Out>) {
        let Started { process, to, from, errors } = started;
        let process = &process;
        let (to, from, errors) = (Arc::new(to), Arc::new(from), Arc::new(errors));
        let pipes: [Pipe; 3] =
            [Arc::downgrade(&to) as _, Arc::downgrade(&from) as _, Arc::downgrade(&errors) as _];
        thread::scope(|scope| {
            scope.spawn(|| self.look_after(process, &pipes));
            scope.spawn(move || each_line(&*errors, |line| self.say(format_args!("{line}"))));
            match self.greet(&from, &to, process) {
                Err(e) => self.say(format_args!("its process can't be started: {e}")),
                Ok(()) => {
                    scope.spawn(move || {
                        let mut copier = None;
                        if let Err(e) = self.take_in(&from, process, &mut copier) {
                            self.say(format_args!("its process says what makes no sense: {e}"));
                        }
                        self.stop();
                        drop(from);
                        // The last one's takes its time if a copy is under way. The guest's next kernel starts after that.
                        drop(copier);
                    });
                    if let Err(e) = self.give(&to, process, queue) {
                        self.say(format_args!("its process doesn't listen: {e}"));
                    }
                }
            }
            self.hide_all();
            // Its sign to end, if it hasn't yet.
            drop(to);
            if !process.ends_within(LAST_LOOK) {
                self.say(format_args!("its process doesn't end by itself"));
                process.kill();
            }
        });
        // Nothing of it may be left once this is through, and Windows takes its time for one that was killed.
        while !process.ends_within(Duration::from_secs(1)) {}
        if let Ok(code @ 1..) = process.code() {
            self.say(format_args!("its process ended with {code:#x}{}", lock(&self.asking).at_work()));
        }
    }

    /// Takes all that is left of it out of the guest, while the process is still there. The places stay the
    /// program's, which may not know yet that it has no process.
    fn hide_all(&self) {
        *lock(&self.may_show) = false;
        while !self.common.window.lose(self.id) {
            thread::sleep(HIDE_AGAIN);
        }
    }

    /// Gives the process what is in the queue, until it's to end.
    fn give(&self, mut to: &PipeWriter, process: &Process, queue: &Receiver<Out>) -> io::Result<()> {
        for out in queue {
            // Whatever else there was for it, it's over.
            if self.stopping.load(Ordering::Relaxed) || self.common.brake.is_on() {
                break;
            }
            let packet = match out {
                Out::End => break,
                Out::Packet(packet) => {
                    self.questions.fetch_sub(1, Ordering::Relaxed);
                    packet
                }
                Out::Copier(word) => {
                    // There is one of these for each that it wanted.
                    if matches!(word, Word::Copied { .. } | Word::NotCopied { .. } | Word::Modelled { .. }) {
                        self.copies.fetch_sub(1, Ordering::Relaxed);
                    }
                    ToProgram::Copier(word)
                }
                Out::Message { number, linux, share_by, given, bytes } => {
                    lock(&self.asking).given = number + 1;
                    let given = match given.as_deref() {
                        None => None,
                        Some(What { handle, kind }) => {
                            Some(Shared { handle: process.give(handle.as_handle(), None)?, kind: *kind })
                        }
                    };
                    ToProgram::Message { number, linux, share_by, given, bytes: bytes.to_vec() }
                }
            };
            self.while_it_listens(|| pipe::send(&mut to, &packet.encode()))?;
        }
        Ok(())
    }

    /// Does what the process asks for, until it ends or says what it may not.
    fn take_in(&self, from: &PipeReader, process: &Process, copier: &mut Option<Copier>) -> io::Result<()> {
        let mut from = BufReader::new(from);
        let accounts = &self.common.accounts;
        let mut is_ready = false;
        let mut gave_up = GaveUp::default();
        while let Some(packet) = FromProgram::read(&mut from)? {
            match packet {
                // That was before all others.
                FromProgram::Jailed(_) => return Err(io::Error::other("it says twice what its jail is")),
                // It says this once, before it has read anything of the guest's.
                FromProgram::Ready { card, own, shared } => {
                    if std::mem::replace(&mut is_ready, true) {
                        return Err(io::Error::other("it says twice what the card is"));
                    }
                    self.say(format_args!("on {card}, in process {}", self.process()));
                    if let Some(most) = accounts.card_has(own, shared) {
                        let [own, shared, most] = [own, shared, most].map(|bytes| bytes >> 20);
                        self.common.log.say_of_all(format_args!(
                            "the card has {own} MiB of memory and may use {shared} MiB of the PC's. For sharing \
                             it out the value is {most} MiB (--gpu-memory-mb)"
                        ));
                    }
                }
                FromProgram::Failed(why) => {
                    self.say(format_args!("there is no card for it: {why}"));
                    return Ok(());
                }
                FromProgram::Answer { number, sharing, bytes } => {
                    self.answered(process, number, sharing, bytes)?;
                }
                FromProgram::Show { number, address, bytes, writable } => {
                    let may_show = lock(&self.may_show);
                    let window = &self.common.window;
                    let show = || window.show(self.id, process.as_handle(), (address, bytes), writable);
                    let at = if *may_show { show() } else { None };
                    drop(may_show);
                    self.reply(ToProgram::Shown { number, at })?;
                }
                // Without an answer the process keeps its memory, and that thread of it stands still. It can't go
                // on then, and at its end this is tried until it's done.
                FromProgram::Hide { number, at } => {
                    if self.common.window.hide(self.id, at) {
                        self.reply(ToProgram::Hidden { number })?;
                    } else {
                        self.stop();
                    }
                }
                FromProgram::Notice(notice) => self.told(notice)?,
                FromProgram::Rang(object) => self.rang(object)?,
                FromProgram::Tell(bytes) => match wire::FromProgram::parse(&bytes) {
                    Some(wire::FromProgram::Note(text)) => self.say(format_args!("{text}")),
                    Some(wire::FromProgram::Stands { fence, text }) => {
                        let whose = fence.map_or_else(String::new, |fence| self.common.shares.whose(fence));
                        self.say(format_args!("{text}{whose}"));
                    }
                    None => self.say(format_args!("its process says what makes no sense")),
                },
                FromProgram::Copier(word) => self.about_copies(process, copier, word)?,
                FromProgram::WorkFailed => self.common.brake.work_failed(Instant::now()),
                FromProgram::GaveUp => {
                    if gave_up.note(Instant::now()) {
                        self.say(format_args!(
                            "its driver gives up again and again, so it has no graphics any more"
                        ));
                        // What it still says on its way out counts.
                        self.stop();
                    }
                }
                FromProgram::Stuck(why) => {
                    self.say(format_args!("it can't go on, and is ended: {why}"));
                    return Ok(());
                }
                FromProgram::LetGo(number) => self.common.shares.let_go(self.id, number),
                FromProgram::Unmade(resource) => self.common.shares.unmade(self.id, resource),
                FromProgram::Take { number, goods, amount } => {
                    let taken = accounts.take(self.id, goods, amount);
                    let amount = taken.inspect_err(|refused| self.say(format_args!("{refused}"))).ok();
                    self.reply(ToProgram::Taken { number, amount })?;
                }
                FromProgram::Left { number, goods } => {
                    let amount = Some(accounts.left(self.id, goods));
                    self.reply(ToProgram::Taken { number, amount })?;
                }
                FromProgram::GiveBack { goods, amount } => {
                    if !accounts.give_back(self.id, goods, amount) {
                        return Err(io::Error::other("it gives back more than it has"));
                    }
                    // Ours says first that it's gone.
                    if accounts.memory_of(self.id).0 < self.common.shares.made_by(self.id) {
                        return Err(io::Error::other("it gives back memory that it shares"));
                    }
                }
                FromProgram::Held(record) => {
                    let written = self.common.records.as_ref().map(|records| records.add(self.id, &record));
                    if let Some(Err(e)) = written {
                        self.say(format_args!("its work can't be recorded: {e}"));
                    }
                }
            }
        }
        Ok(())
    }

    /// What the program has to say about copies of the screen. It's the desktop's mostly, or the guest's kernel.
    fn about_copies(&self, process: &Process, copier: &mut Option<Copier>, word: Word) -> io::Result<()> {
        if self.common.records.is_some() {
            return Err(io::Error::other("there are no copies of the screen for it"));
        }
        let is_order = matches!(word, Word::Copy(_) | Word::Model(_));
        if is_order && self.copies.fetch_add(1, Ordering::Relaxed) >= MOST_QUESTIONS {
            return Err(io::Error::other("it asks for copies and doesn't listen"));
        }
        let copier = match copier {
            Some(copier) => copier,
            None => copier.insert(Copier::new(&self.common, self.id, process.as_handle(), self.to.clone())?),
        };
        copier.take(process.as_handle(), word)
    }

    /// Answers a question of the process'. Only so many answers may wait for it.
    fn reply(&self, packet: ToProgram) -> io::Result<()> {
        if self.questions.fetch_add(1, Ordering::Relaxed) >= MOST_QUESTIONS {
            return Err(io::Error::other("it asks and doesn't listen"));
        }
        let _ = self.to.send(Out::Packet(packet));
        Ok(())
    }

    /// The process says that it's time to tell the guest this.
    fn told(&self, notice: Notice) -> io::Result<()> {
        let mut asking = lock(&self.asking);
        match asking.notices.told(notice) {
            Told::Never => return Err(io::Error::other("it tells the guest what no message asked for")),
            Told::Later => return Ok(()),
            Told::Now => self.count_less(&mut asking, MESSAGE_COST),
        }
        drop(asking);
        self.tell_guest(notice);
        Ok(())
    }

    /// The process says that an object was signaled which wakes an event.
    fn rang(&self, object: u32) -> io::Result<()> {
        // It's locked until the guest is told, as the answer that takes the object back may be on its way too.
        let asking = lock(&self.asking);
        let may = asking.notices.rang(object);
        let event = may.ok_or_else(|| io::Error::other("a sync object that isn't there wakes an event"))?;
        if let Some(event) = event.filter(|_| !self.stopping.load(Ordering::Relaxed)) {
            self.common.notices.wake(event);
        }
        Ok(())
    }

    /// Not once the program is to end: the guest may have started anew, and what this names isn't there any more.
    fn tell_guest(&self, notice: Notice) {
        if !self.stopping.load(Ordering::Relaxed) {
            self.common.notices.notice(notice);
        }
    }

    /// Something of the card's that the process shares by this handle of its own.
    fn shared_by(&self, process: &Process, handle: u64) -> io::Result<OwnedHandle> {
        let handle = process.take(handle)?;
        self.common.log.say_type(check_shared(handle.as_handle(), self.common.which.kernel)?);
        Ok(handle)
    }

    fn answered(&self, process: &Process, number: u64, sharing: Sharing, bytes: Vec<u8>) -> io::Result<()> {
        if bytes.len() > LONGEST_ANSWER {
            return Err(io::Error::other(format!("an answer of {} bytes", bytes.len())));
        }
        // While the message still waits for its answer: if this goes wrong, it's refused with all that do.
        let handle = match sharing {
            Sharing::Offered(Shared { handle, .. }, _) => Some(self.shared_by(process, handle)?),
            _ => None,
        };
        let (asked, told) = {
            let mut asking = lock(&self.asking);
            // One that it hasn't got yet is still in the queue, and has to count until it isn't.
            let is_given = number < asking.given;
            let asked = if is_given { asking.open.remove(&number) } else { None };
            let asked = asked.ok_or_else(|| io::Error::other("an answer to nothing"))?;
            let before = asking.notices.count();
            let told = asked.asks.map(|asks| asking.notices.answered(asks, &bytes));
            // An answer adds one at most, and that is as much as the message has counted for beside its bytes.
            let less = cost(&asked.bytes) + before * MESSAGE_COST - asking.notices.count() * MESSAGE_COST;
            self.count_less(&mut asking, less);
            (asked, told.transpose())
        };
        let shares = &self.common.shares;
        if let Some(number) = asked.names {
            if sharing == Sharing::Opened {
                shares.opened(self.id, number);
            }
            // It's in use by now, or nobody has it by this message.
            shares.answered(number);
        }
        let offered = match sharing {
            Sharing::None | Sharing::Opened => None,
            Sharing::Offered(Shared { kind, .. }, behind) => {
                handle.map(|handle| (What { handle, kind }, behind))
            }
        };
        match (asked.share_by, offered) {
            (Some(number), Some((what, behind))) => {
                let named = asked.command == Command::CreateSharedObject;
                let account = self.common.accounts.memory_of(self.id).0;
                if let Err(why) = shares.offered(self.id, number, what, behind, named, account) {
                    asked.reply.send(refusal(asked.command, &asked.bytes, Status::UNSUCCESSFUL));
                    return Err(io::Error::other(why));
                }
            }
            (Some(number), None) => shares.unused(self.id, number),
            (None, _) => {}
        }
        asked.reply.send(bytes);
        if let Some(notice) = told.map_err(io::Error::other)?.flatten() {
            self.tell_guest(notice);
        }
        if asked.command == Command::DestroyProcess {
            self.stop();
        }
        Ok(())
    }
}

/// Our end of one, until the thread that uses it is through with it.
type Pipe = Weak<dyn AsHandle + Send + Sync>;

/// Has nobody wait any more at the pipes of a process that is over. What it has written before that is still read.
fn cut_loose(pipes: &[Pipe]) {
    loop {
        let in_use: Vec<_> = pipes.iter().filter_map(Weak::upgrade).collect();
        if in_use.is_empty() {
            return;
        }
        for pipe in in_use {
            // SAFETY: the handle is open. Without an `OVERLAPPED`, all that waits there is meant, on any thread.
            unsafe { CancelIoEx(pipe.as_handle().as_raw_handle(), std::ptr::null()) };
        }
        thread::sleep(CUT_AGAIN);
    }
}

/// The section that the guest's memory is.
fn section_of(memory: &GuestMemory) -> BorrowedHandle<'_> {
    // SAFETY: the guest's memory has its section open for as long as it is there itself.
    unsafe { BorrowedHandle::borrow_raw(memory.as_raw_object() as _) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_ends_was_at_work_on_what_it_had_not_answered() {
        let mut asking = Asking::default();
        assert_eq!(asking.at_work(), "");
        let commands =
            [Command::CreateContext, Command::CreateDevice, Command::Evict, Command::CreateContext];
        for (number, command) in (0..).zip(commands.into_iter().cycle().take(6)) {
            let (bytes, reply) = (Arc::default(), Reply::unwanted());
            asking
                .open
                .insert(number, Asked { command, bytes, names: None, share_by: None, asks: None, reply });
        }
        assert_eq!(asking.at_work(), "", "it has got none of them yet");
        asking.given = 2;
        assert_eq!(asking.at_work(), ", at work on CreateContext, CreateDevice");
        asking.open.remove(&0);
        asking.given = 6;
        assert_eq!(
            asking.at_work(),
            ", at work on CreateDevice, Evict, CreateContext, CreateContext and 1 more"
        );
    }
}
