//! The copier as the VMM sees it: starts its process, checks what the guest's programs ask of it, looks after the
//! time, and ends it.
//!
//! What comes from either side is checked. The copier does one thing at a time, for whichever program is next in the
//! line, and each has its limit from the moment that the copier gets it. The time in the line has another one, and
//! isn't the copy's fault. Once the copier has failed at something or that limit is up, the process is ended, and no
//! other one is started for this guest.
//!
//! The programs don't see each other: each has numbers of its own for its surfaces, and a buffer of its own.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::HELLO;
use super::wire::{Model, NotMade, Order, Screen, Word, is_direct3ds};
use crate::picture::pages::section;
use crate::process::wait_for_hello;

/// How long the process and the card's driver may take to start.
const START: Duration = Duration::from_secs(20);
/// How long the guest waits for that or for others, with what it asks for.
const FIRST: Duration = Duration::from_millis(1500);
/// How long a copy may take. The copier's own limits are shorter, so that it can say what went wrong. The guest hears
/// much earlier that it has none. A copier that is ended counts as a failure of the card's, so it gets time for one that
/// is only late.
const LIMIT: Duration = Duration::from_millis(5500);
/// Surfaces of one program that are held for it at once. It has fewer.
const MOST_SURFACES: usize = 16;
/// Programs that have something copied at once. It's the desktop's and maybe one that has the screen to itself.
const MOST_ASKERS: usize = 8;
/// Words on their way to it. It reads at once what comes while it isn't at a copy, and then only a few are for it.
const MOST_WORDS: usize = 2 * MOST_SURFACES * MOST_ASKERS;

/// Where the copier runs.
pub trait Place: Send + Sync + 'static {
    type Process: Process;

    /// Starts it, and doesn't wait until it says that it's there. [`ErrorKind::WouldBlock`] is that it can't be now, and
    /// may be the next time. After any other error there is no copier for this guest. It may take its time: a thread of
    /// its own waits for it.
    fn start(&self) -> io::Result<(Self::Process, Pipes)>;
}

/// To the copier and from it.
pub type Pipes = (Box<dyn Write + Send>, Box<dyn Read + Send>);

/// A copier that runs. Dropping it ends it, whatever it is at.
pub trait Process: Send + 'static {
    /// Puts a handle to the same surface in it, to own, and says its number there.
    fn give_surface(&self, surface: BorrowedHandle<'_>) -> io::Result<u64>;

    /// The same with a section, to read and to write.
    fn give_buffer(&self, section: BorrowedHandle<'_>) -> io::Result<u64>;
}

/// Whom the copier belongs to.
pub trait Owner: Send + 'static {
    /// For the VMM's log. No other copier is to be started for this guest once one was ended.
    fn now(&self, state: State);

    /// One was ended before, maybe in an earlier run of the guest's.
    fn is_over(&self) -> bool;
}

/// Who asks for the copies: the process of one of the guest's programs.
pub trait Asker: Send + 'static {
    /// Gives it a section to read the pictures from.
    fn buffer(&self, section: BorrowedHandle<'_>, bytes: u64);

    /// [`Word::Copied`] or [`Word::NotCopied`], one for each order, and [`Word::Begun`] before the first. For a model it's
    /// [`Word::Modelled`] or [`Word::NotCopied`].
    fn answer(&self, word: Word);
}

/// What became of the copier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// It's ready, on this card.
    Started(String),
    /// Nothing of it runs any more, and no other is started.
    Ended {
        why: String,
        /// It had a copy to make, so the card may be the reason.
        at_work: bool,
    },
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started(card) => write!(
                f,
                "a process of its own copies the screen, on {card}. The processor copies each picture twice, so that \
                 this process gets none of the guest's memory"
            ),
            Self::Ended { why, .. } => {
                write!(f, "the process that copies the screen was ended, and there is no other: {why}")
            }
        }
    }
}

enum Event {
    /// This one asks from now on, with the count of what it has asked.
    Join(u64, Box<dyn Asker>, Arc<AtomicUsize>),
    /// Nobody waits for its answers any more.
    Leave(u64),
    Asks(u64, Ask),
    /// The start of its process is through, however it went.
    Begun,
    Heard(Word),
    /// The copier says nothing more, for this reason.
    Gone(String),
    End,
}

enum Ask {
    Prepare,
    Open(u64, OwnedHandle),
    Forget(u64),
    Task(Task),
}

/// What the copier does one of at a time.
#[derive(Clone, Copy)]
enum Task {
    Copy(Order),
    Model(Model),
}

impl Task {
    fn number(&self) -> u64 {
        match self {
            Self::Copy(order) => order.number,
            Self::Model(model) => model.number,
        }
    }

    fn is_like(&self, other: &Self) -> bool {
        matches!((self, other), (Self::Copy(_), Self::Copy(_)) | (Self::Model(_), Self::Model(_)))
    }
}

/// Dropping it ends the copier.
pub struct Host {
    to: Sender<Event>,
    askers: AtomicU64,
    thread: Option<JoinHandle<()>>,
}

impl Host {
    /// Nothing is started before the first word that needs it.
    pub fn new<P: Place>(place: P, screen: Screen, owner: impl Owner) -> io::Result<Self> {
        let (to, events) = mpsc::channel();
        let hears = to.clone();
        let work = move || {
            let mut work = Work {
                place: Arc::new(place),
                screen,
                owner,
                hears,
                askers: BTreeMap::new(),
                numbers: 0,
                starting: None,
                running: None,
                surfaces: BTreeMap::new(),
                given: BTreeSet::new(),
                buffer_of: None,
                line: VecDeque::new(),
                under_way: None,
            };
            work.run(&events);
        };
        let thread = Some(thread::Builder::new().name("gpu-copier".into()).spawn(work)?);
        Ok(Self { to, askers: AtomicU64::new(0), thread })
    }

    /// One more who asks. If there are too many already it hears no to each order.
    pub fn asker(&self, asker: impl Asker) -> Caller {
        let number = self.askers.fetch_add(1, Ordering::Relaxed);
        let asked = Arc::new(AtomicUsize::new(0));
        let _ = self.to.send(Event::Join(number, Box::new(asker), Arc::clone(&asked)));
        Caller { number, to: self.to.clone(), asked }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // The other end is there until this is through.
        let _ = self.to.send(Event::End);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The way to the copier for one who asks. Nobody waits for its answers once this is dropped.
pub struct Caller {
    number: u64,
    to: Sender<Event>,
    asked: Arc<AtomicUsize>,
}

impl Caller {
    /// How many words of this one's nobody has come to yet, as while the process starts. Whoever passes them on has to
    /// see to it that there is an end to them.
    pub fn to_do(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }

    /// There will be copies soon.
    pub fn prepare(&self) {
        self.tell(Ask::Prepare);
    }

    /// The caller has made sure that the handle is one to a shared surface. If it has too many of them already, or one
    /// with this number, this one is closed.
    pub fn open(&self, surface: u64, handle: OwnedHandle) {
        self.tell(Ask::Open(surface, handle));
    }

    pub fn forget(&self, surface: u64) {
        self.tell(Ask::Forget(surface));
    }

    pub fn copy(&self, order: Order) {
        self.tell(Ask::Task(Task::Copy(order)));
    }

    pub fn model(&self, model: Model) {
        self.tell(Ask::Task(Task::Model(model)));
    }

    fn tell(&self, ask: Ask) {
        self.asked.fetch_add(1, Ordering::Relaxed);
        let _ = self.to.send(Event::Asks(self.number, ask));
    }
}

impl Drop for Caller {
    fn drop(&mut self) {
        let _ = self.to.send(Event::Leave(self.number));
    }
}

struct Running<P> {
    /// It goes first, so that nobody is left who would wait at the pipes.
    process: P,
    /// To the thread that writes to it, as it may not read.
    to: SyncSender<Word>,
    /// Until then it has to be there. `None` once it is.
    starts: Option<Instant>,
}

impl<P> Running<P> {
    fn tell(&self, word: Word) -> io::Result<()> {
        self.to.try_send(word).map_err(|_| io::Error::other("it doesn't listen"))
    }
}

/// Says so when the start is through, also if it panics.
struct SaysBegun(Sender<Event>);

impl Drop for SaysBegun {
    fn drop(&mut self) {
        let _ = self.0.send(Event::Begun);
    }
}

type Starting<P> = JoinHandle<io::Result<(<P as Place>::Process, Pipes)>>;

/// One who asks, as the copier's side knows it.
struct Known {
    asker: Box<dyn Asker>,
    /// See [`Caller::to_do`].
    to_do: Arc<AtomicUsize>,
    /// Our number for each of its surfaces, by its own.
    surfaces: BTreeMap<u64, u64>,
    buffer: Option<(OwnedHandle, u64)>,
}

/// What somebody waits for.
struct Job {
    asker: u64,
    task: Task,
    until: Instant,
}

struct Work<P: Place, O> {
    place: Arc<P>,
    screen: Screen,
    owner: O,
    hears: Sender<Event>,
    askers: BTreeMap<u64, Known>,
    /// The last one that was given to a surface or a task. The copier knows them by these.
    numbers: u64,
    /// The start that is under way, on a thread of its own, so that the time is looked at meanwhile.
    starting: Option<Starting<P>>,
    running: Option<Running<P::Process>>,
    surfaces: BTreeMap<u64, OwnedHandle>,
    /// Those that the copier has.
    given: BTreeSet<u64>,
    /// Whose buffer the copier has.
    buffer_of: Option<u64>,
    /// What the copier hasn't got yet, the oldest first.
    line: VecDeque<Job>,
    /// What it has, with our number for it.
    under_way: Option<(Job, u64)>,
}

impl<P: Place, O: Owner> Work<P, O> {
    fn run(&mut self, events: &Receiver<Event>) {
        loop {
            let starts = self.running.as_ref().and_then(|running| running.starts);
            let of_jobs =
                self.line.iter().chain(self.under_way.iter().map(|(job, _)| job)).map(|job| job.until);
            let until = starts.into_iter().chain(of_jobs).min();
            match self.next(events, until) {
                Ok(Event::End) | Err(RecvTimeoutError::Disconnected) => return self.finish(events),
                Ok(event) => self.take(event),
                Err(RecvTimeoutError::Timeout) => {}
            }
            // Also after an event, as somebody may always have one more.
            self.look_at_the_time();
        }
    }

    fn next(&self, events: &Receiver<Event>, until: Option<Instant>) -> Result<Event, RecvTimeoutError> {
        let event = match until {
            None => events.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(until) => events.recv_timeout(until.saturating_duration_since(Instant::now())),
        };
        if let Ok(Event::Asks(asker, _)) = &event
            && let Some(known) = self.askers.get(asker)
        {
            known.to_do.fetch_sub(1, Ordering::Relaxed);
        }
        event
    }

    /// All that asked are gone, and there may be others soon. A copy that is under way has its time, so that one that
    /// never ends counts as that. The card's resets are counted by the starter.
    fn finish(&mut self, events: &Receiver<Event>) {
        self.line.clear();
        while let Some((job, _)) = &self.under_way {
            match self.next(events, Some(job.until)) {
                Ok(event @ (Event::Heard(_) | Event::Gone(_))) => self.take(event),
                Ok(_) => {}
                Err(_) => self.look_at_the_time(),
            }
        }
        // One that is still being started is ended as soon as it's there, and nothing of it is left after this.
        if let Some(starting) = self.starting.take() {
            drop(starting.join());
        }
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Join(number, asker, to_do) => {
                let known = Known { asker, to_do, surfaces: BTreeMap::new(), buffer: None };
                self.askers.insert(number, known);
            }
            Event::Leave(number) => {
                let Some(known) = self.askers.remove(&number) else { return };
                self.line.retain(|job| job.asker != number);
                known.surfaces.values().for_each(|surface| drop(self.surfaces.remove(surface)));
                if self.buffer_of == Some(number) {
                    self.buffer_of = None;
                }
                self.forget();
            }
            Event::Asks(asker, ask) => self.asked(asker, ask),
            Event::Begun => self.begun(),
            Event::Heard(word) => self.heard(word),
            Event::Gone(why) if self.running.is_some() => {
                self.give_up(&format!("its process is gone: {why}"))
            }
            Event::Gone(_) | Event::End => {}
        }
    }

    fn asked(&mut self, asker: u64, ask: Ask) {
        let has_a_place = self.has_a_place(asker);
        let Some(known) = self.askers.get_mut(&asker) else { return };
        match ask {
            Ask::Prepare => self.start(),
            Ask::Open(surface, handle) => {
                let is_one_more =
                    known.surfaces.len() < MOST_SURFACES && !known.surfaces.contains_key(&surface);
                if is_one_more && has_a_place && !self.owner.is_over() {
                    self.numbers += 1;
                    known.surfaces.insert(surface, self.numbers);
                    self.surfaces.insert(self.numbers, handle);
                }
            }
            Ask::Forget(surface) => {
                if let Some(ours) = known.surfaces.remove(&surface) {
                    self.surfaces.remove(&ours);
                    self.forget();
                }
            }
            Ask::Task(task) => self.wanted(asker, task, has_a_place),
        }
    }

    /// Those that only ask for it to be ready take none, as every program does that makes a screen's surface. One that has
    /// had a copy keeps its place until it leaves, as it keeps its buffer.
    fn has_a_place(&self, asker: u64) -> bool {
        let waits = |number| {
            self.line.iter().chain(self.under_way.iter().map(|(job, _)| job)).any(|job| job.asker == number)
        };
        let others = self.askers.iter().filter(|(number, known)| {
            let has_something = !known.surfaces.is_empty() || known.buffer.is_some();
            **number != asker && (has_something || waits(**number))
        });
        others.count() < MOST_ASKERS
    }

    fn start(&mut self) {
        if self.starting.is_some() || self.running.is_some() || self.owner.is_over() {
            return;
        }
        let (place, says) = (Arc::clone(&self.place), SaysBegun(self.hears.clone()));
        let start = move || {
            let _says = says;
            place.start()
        };
        match thread::Builder::new().name("gpu-copier's start".into()).spawn(start) {
            Ok(starting) => self.starting = Some(starting),
            Err(e) => self.give_up(&format!("its process can't be started: {e}")),
        }
    }

    fn begun(&mut self) {
        let Some(starting) = self.starting.take() else { return };
        let started = starting.join().unwrap_or_else(|_| Err(io::Error::other("its start panicked")));
        if self.owner.is_over() {
            // It was given up meanwhile, and what has started ends here. It never got anything of the guest's.
            return;
        }
        let begun = started.and_then(|(process, (pipe, from))| {
            let hears = self.hears.clone();
            thread::Builder::new().name("gpu-copier's words".into()).spawn(move || listen(from, &hears))?;
            let (to, words) = mpsc::sync_channel(MOST_WORDS);
            thread::Builder::new().name("gpu-copier's orders".into()).spawn(move || speak(pipe, &words))?;
            let running = Running { process, to, starts: Some(Instant::now() + START) };
            running.tell(Word::Start(self.screen))?;
            Ok(running)
        });
        match begun {
            Ok(running) => self.running = Some(running),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                let why = format!("the process for it can't be started now: {e}");
                let line = std::mem::take(&mut self.line);
                line.iter().for_each(|job| self.not_made(job, NotMade::NotYet, &why));
            }
            Err(e) => self.give_up(&format!("its process can't be started: {e}")),
        }
    }

    /// Tells whoever asked for it, if that one is still there.
    fn not_made(&self, job: &Job, kind: NotMade, why: &str) {
        if let Some(known) = self.askers.get(&job.asker) {
            known.asker.answer(Word::NotCopied { number: job.task.number(), kind, why: why.into() });
        }
    }

    fn wanted(&mut self, asker: u64, task: Task, has_a_place: bool) {
        let job = Job { asker, task, until: Instant::now() + FIRST };
        if self.owner.is_over() {
            let why = "the process for it was ended, and there is no other until the VMM is started again";
            return self.not_made(&job, NotMade::Failed, why);
        }
        let mut of_jobs = self.line.iter().chain(self.under_way.iter().map(|(job, _)| job));
        let has_one = of_jobs.any(|other| other.asker == asker && other.task.is_like(&task));
        let is_right = match &task {
            Task::Copy(order) => order.bytes().is_some() && self.surface(asker, order).is_some(),
            Task::Model(model) => model.is_right(),
        };
        if has_one || !is_right || !has_a_place {
            return self.not_made(&job, NotMade::Refused, "the VMM doesn't pass such an order on");
        }
        self.line.push_back(job);
        self.start();
        self.hand_over();
    }

    /// Our number for the surface that is to be copied.
    fn surface(&self, asker: u64, order: &Order) -> Option<u64> {
        self.askers.get(&asker)?.surfaces.get(&order.surface).copied()
    }

    /// Has the copier close what nobody has any more use for, unless it's at a copy. Then it's done after that.
    fn forget(&mut self) {
        let Some(running) = self.running.as_ref().filter(|_| self.under_way.is_none()) else { return };
        let gone = self.given.extract_if(.., |it| !self.surfaces.contains_key(it));
        let told = gone.into_iter().try_for_each(|surface| running.tell(Word::Forget { surface }));
        if told.is_err() {
            self.give_up("it doesn't listen");
        }
    }

    /// Gives the copier what is next in the line, once it's there and has nothing to do.
    fn hand_over(&mut self) {
        while self.under_way.is_none()
            && self.running.as_ref().is_some_and(|running| running.starts.is_none())
            && let Some(job) = self.line.pop_front()
        {
            if let Task::Copy(order) = &job.task
                && self.surface(job.asker, order).is_none()
            {
                let why = "the surface went away before the process for it had started";
                self.not_made(&job, NotMade::Refused, why);
                continue;
            }
            self.numbers += 1;
            let number = self.numbers;
            match self.give(&job, number) {
                Ok(()) => {
                    if let (Task::Copy(order), Some(known)) = (&job.task, self.askers.get(&job.asker)) {
                        known.asker.answer(Word::Begun { number: order.number });
                    }
                    self.under_way = Some((Job { until: Instant::now() + LIMIT, ..job }, number));
                }
                Err(e) => {
                    self.line.push_front(job);
                    self.give_up(&format!("it can't be given a picture: {e}"));
                }
            }
        }
    }

    fn give(&mut self, job: &Job, number: u64) -> io::Result<()> {
        let gone = |what: &str| io::Error::other(format!("{what} is gone"));
        let running = self.running.as_ref().ok_or_else(|| gone("it"))?;
        let order = match job.task {
            Task::Model(model) => return running.tell(Word::Model(Model { number, ..model })),
            Task::Copy(order) => order,
        };
        let known = self.askers.get_mut(&job.asker).ok_or_else(|| gone("who asked"))?;
        let bytes = order.bytes().ok_or_else(|| io::Error::other("no such order"))?;
        if known.buffer.as_ref().is_none_or(|(_, there)| *there < bytes) {
            let new = section(bytes)?;
            known.asker.buffer(new.as_handle(), bytes);
            known.buffer = Some((new, bytes));
            self.buffer_of = None;
        }
        if self.buffer_of != Some(job.asker) {
            let (buffer, bytes) = known.buffer.as_ref().ok_or_else(|| gone("the buffer"))?;
            let handle = running.process.give_buffer(buffer.as_handle())?;
            running.tell(Word::Buffer { handle, bytes: *bytes })?;
            self.buffer_of = Some(job.asker);
        }
        let surface = known.surfaces.get(&order.surface).copied().ok_or_else(|| gone("the surface"))?;
        if !self.given.contains(&surface) {
            let handle = self.surfaces.get(&surface).ok_or_else(|| gone("the surface"))?;
            let handle = running.process.give_surface(handle.as_handle())?;
            running.tell(Word::Open { surface, handle })?;
            self.given.insert(surface);
        }
        running.tell(Word::Copy(Order { number, surface, ..order }))
    }

    fn heard(&mut self, word: Word) {
        let Some(running) = &mut self.running else { return };
        let task = self.under_way.as_ref().map(|(job, number)| (*number, job.task));
        let answer = match (word, task) {
            (Word::Ready(name), _) if running.starts.take().is_some() => {
                self.owner.now(State::Started(name));
                return self.hand_over();
            }
            (Word::NoCard(why), _) if running.starts.is_some() => return self.give_up(&why),
            (Word::Copied { number, made }, Some((ours, Task::Copy(order)))) if number == ours => {
                Word::Copied { number: order.number, made }
            }
            (Word::Modelled { number, data }, Some((ours, Task::Model(model))))
                if number == ours && is_direct3ds(&data) =>
            {
                Word::Modelled { number: model.number, data }
            }
            (Word::NotCopied { number, kind, why }, Some((ours, task))) if number == ours => match kind {
                NotMade::Refused => Word::NotCopied { number: task.number(), kind, why },
                NotMade::NotYet | NotMade::Failed => return self.give_up(&why),
            },
            _ => return self.give_up("it says what it wasn't asked"),
        };
        if let Some((job, _)) = self.under_way.take()
            && let Some(known) = self.askers.get(&job.asker)
        {
            known.asker.answer(answer);
        }
        self.forget();
        self.hand_over();
    }

    fn look_at_the_time(&mut self) {
        let now = Instant::now();
        let starts = self.running.as_ref().and_then(|running| running.starts);
        if starts.is_some_and(|until| until <= now) {
            return self.give_up("it doesn't start");
        }
        if self.under_way.as_ref().is_some_and(|(job, _)| job.until <= now) {
            return self.give_up("a copy doesn't end");
        }
        let is_there = self.running.is_some() && starts.is_none();
        let why = if is_there { "others are before it" } else { "the process for it is still starting" };
        let line = std::mem::take(&mut self.line);
        let (late, line): (VecDeque<Job>, _) = line.into_iter().partition(|job| job.until <= now);
        self.line = line;
        // The next one may go well. The copier hasn't got these.
        late.iter().for_each(|job| self.not_made(job, NotMade::NotYet, why));
    }

    /// Ends it for good. The guest hears that once nothing of it runs any more, but for a process that is still being
    /// started. That one ends as soon as it's there, and gets nothing of the guest's.
    fn give_up(&mut self, why: &str) {
        let under_way = self.under_way.take().map(|(job, _)| job);
        self.running = None;
        self.surfaces.clear();
        self.askers.values_mut().for_each(|known| known.surfaces.clear());
        self.owner.now(State::Ended { why: why.into(), at_work: under_way.is_some() });
        let line = std::mem::take(&mut self.line);
        under_way.iter().chain(&line).for_each(|job| self.not_made(job, NotMade::Failed, why));
    }
}

/// Until there is nobody to write to, or nobody who has anything to say.
fn speak(mut pipe: Box<dyn Write + Send>, words: &Receiver<Word>) {
    for word in words {
        if word.send(&mut pipe).is_err() {
            return;
        }
    }
}

fn listen(from: Box<dyn Read + Send>, hears: &Sender<Event>) {
    let mut from = BufReader::new(from);
    let why = wait_for_hello(&mut from, HELLO).and_then(|()| {
        while let Some(word) = Word::read(&mut from)? {
            if hears.send(Event::Heard(word)).is_err() {
                break;
            }
        }
        Ok("it ended by itself".into())
    });
    let _ = hears.send(Event::Gone(why.unwrap_or_else(|e| e.to_string())));
}

#[cfg(test)]
mod tests;
