//! Copies that the guest's kernel asks for (`request.rs`). One of its threads waits for each.
//!
//! # The screen's picture
//!
//! It goes to the guest's own pages, which no card gets to see. A process of its own has the card copy it to memory
//! of the PC's (`crate::copier`), and the processor writes it from there to the pages (`pages.rs`). The guest hears that it's
//! done once all of it is there, and hears of an error otherwise. It waits for [`PATIENCE`] at most until its own
//! work before that is through, and as long again for the copy, from when the copier has it. Once it was told of an
//! error nothing is written to its pages any more, as it may use them for something else.
//!
//! With a target that the guest's kernel made on the card it's the same, but for where the processor writes.
//!
//! If the card or its driver fails at such a copy, or two of them in a row come too late, this process gives the card
//! no further one of any kind ([`Trouble`]), and the guest's screen stays as it is.
//!
//! The screen has a [`Copies`] of its own, so that no window's picture holds it up.
//!
//! # A window's picture, and the screen's for a program that duplicates it
//!
//! The card copies these from one surface to another. There are two ways, and each is tried in turn:
//!
//! 1. The graphics driver's own copy ([`Gpu::copy`]). It alone can read what an OpenGL or Vulkan program drew on.
//! 2. Direct3D (`direct3d.rs`). It opens nothing that no Direct3D made, so this is for the duplicated screen.
//!
//! With neither way the guest hears that it isn't supported.
//!
//! # All of them
//!
//! A copy starts when the card is through with the picture, and not before, so that one that waits for something
//! that never comes is in nobody's way. They are made one at a time, whichever is ready first. A thread of its
//! own makes them, as Windows and the driver may take as long as they like for each call. Another one looks after
//! the time, and tells the guest if it is up. What the card may still be at is held all the same, and as long as
//! it is there are no more copies. All of this is one program's: the others have processes of their own.

use std::mem;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use guesthouse_messages::Status;

use super::bounds::Size;
use super::describe::{InRows, layout_in_words};
use super::direct3d::keeper::{Keeper, PATIENCE, REST, Tried, Trouble, is_through};
use super::events::{Event, wait_for_any};
use super::log::Log;
use super::pages::{PIXEL, Rows, View, number_of};
use super::request::{Copy, Desktop, Onto};
use super::{Copier, Gpu, Held, Part, Reply, Said, next_number};
use crate::copier::wire::{Made, NotMade, Order};

/// How long a copy of the screen's is waited for. More than the guest waits, so that everything can be given back
/// if the card does get to its end. After this it's left as it is until the process ends. It's also more than the VMM
/// gives a copy in the line for the copier and at it (`crate::copier::host`), so that the VMM says how it went.
const LEFT_AFTER: Duration = Duration::from_secs(4 * PATIENCE.as_secs());
/// Copies that are waited for at once. Each has a thread of the guest behind it, or should have.
pub(super) const MOST_WAITING: usize = 16;
/// Surfaces of the screen's that the copier has at once. There are two or three.
const MOST_SURFACES: usize = 6;
/// The pixels of so many of the screen's copies are in the log as a number, and then of one in each second.
const FIRST_LOGGED: u32 = 10;

/// What to copy.
pub enum Work {
    /// From one surface on the card to another.
    Card(Copy),
    /// From the card to where the processor writes it.
    Screen(Desktop),
}

impl Work {
    fn queue(&self) -> u32 {
        match self {
            Self::Card(copy) => copy.part.queue,
            Self::Screen(desktop) => desktop.part.queue,
        }
    }

    fn is_screen(&self) -> bool {
        matches!(self, Self::Screen(_))
    }
}

struct Job {
    number: u64,
    work: Work,
    /// The card is through with the picture.
    through: Arc<Event>,
}

/// An answer that the guest waits for.
struct Owed {
    number: u64,
    until: Instant,
    reply: Reply<Status>,
}

#[derive(Default)]
struct State {
    jobs: Vec<Job>,
    owed: Vec<Owed>,
    /// Its number, and the context that it's for.
    under_way: Option<(u64, u32)>,
    /// The processor writes this one to the guest's pages, which takes no longer than that. It's answered after.
    is_written: Option<u64>,
    /// The one that is under way should have been over by now.
    is_stuck: bool,
    is_over: bool,
}

impl State {
    /// Takes the answers that these are for, but not one that is being written.
    fn take_owed(&mut self, which: impl Fn(&Owed) -> bool) -> Vec<Owed> {
        let is_written = self.is_written;
        self.owed.extract_if(.., |it| Some(it.number) != is_written && which(it)).collect()
    }
}

struct Common {
    gpu: Arc<dyn Gpu>,
    log: Arc<Log>,
    trouble: Arc<Trouble>,
    state: Mutex<State>,
    /// For the thread that looks after the time.
    changed: Condvar,
    /// For the thread that copies: there is a new job.
    knock: Event,
    /// For it too, and stays signaled.
    over: Event,
}

impl Common {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// No more copies. Whoever waits for one hears so.
    fn end(&self) {
        let mut state = self.state();
        state.is_over = true;
        let owed = state.take_owed(|_| true);
        let jobs = mem::take(&mut state.jobs);
        drop(state);
        self.over.signal();
        self.changed.notify_all();
        // Outside of the lock, as both have work to do.
        drop((owed, jobs));
    }

    /// Whether the guest still waits for this one.
    fn is_owed(&self, number: u64) -> bool {
        is_owed(&self.state(), number)
    }

    /// The copier has this one from now on, and only from here on its time counts.
    fn has_begun(&self, number: u64) {
        let mut state = self.state();
        let owed = state.owed.iter_mut().find(|it| it.number == number);
        owed.into_iter().for_each(|it| it.until = Instant::now() + PATIENCE);
        drop(state);
        self.changed.notify_all();
    }

    /// Whether the guest still waits for this one, and then it does so until the pages are written.
    fn may_write(&self, number: u64) -> bool {
        let mut state = self.state();
        let may = is_owed(&state, number);
        state.is_written = may.then_some(number);
        may
    }
}

fn is_owed(state: &State, number: u64) -> bool {
    let now = Instant::now();
    !state.is_over && state.owed.iter().any(|it| it.number == number && it.until > now)
}

/// Copies of one program, one at a time.
pub struct Copies {
    common: Arc<Common>,
    count: u64,
    watch: Option<JoinHandle<()>>,
}

impl Copies {
    pub fn new(gpu: Arc<dyn Gpu>, log: Arc<Log>, trouble: Arc<Trouble>) -> std::io::Result<Self> {
        let (state, changed) = (Mutex::default(), Condvar::new());
        let (knock, over) = (Event::new()?, Event::new()?);
        let common = Arc::new(Common { gpu, log, trouble, state, changed, knock, over });
        let of_watch = Arc::clone(&common);
        let watch = thread::Builder::new().name("copies' time".into()).spawn(move || watch(&of_watch))?;
        // From here on dropping it ends that thread.
        let copies = Self { common, count: 0, watch: Some(watch) };
        let of_work = Arc::clone(&copies.common);
        thread::Builder::new().name("copies".into()).spawn(move || Worker::new(of_work).run())?;
        Ok(copies)
    }

    /// The reply is for the caller to give if there is a status.
    pub fn start(&mut self, work: Work, reply: Reply<Status>) -> Result<(), (Status, Reply<Status>)> {
        let (common, is_screen) = (&self.common, work.is_screen());
        let state = common.state();
        let is_refused = state.is_over || common.trouble.refuses(is_screen);
        if is_refused || state.is_stuck || state.owed.len() >= MOST_WAITING {
            return Err((Status::UNSUCCESSFUL, reply));
        }
        drop(state);
        let begun = Event::new().map_err(|_| Status::NO_MEMORY).and_then(|through| {
            let point = common.gpu.point_after(work.queue())?;
            common.gpu.wake_at(&point, through.handle())?;
            Ok(Arc::new(through))
        });
        let through = match begun {
            Ok(through) => through,
            Err(status) => return Err((status, reply)),
        };
        self.count += 1;
        let (number, until) = (self.count, Instant::now() + PATIENCE);
        let mut state = common.state();
        if state.is_over {
            return Err((Status::UNSUCCESSFUL, reply));
        }
        state.jobs.push(Job { number, work, through });
        state.owed.push(Owed { number, until, reply });
        drop(state);
        common.changed.notify_all();
        common.knock.signal();
        Ok(())
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        self.common.end();
        if let Some(watch) = self.watch.take() {
            let _ = watch.join();
        }
        // The other thread goes too, but may be in a call that doesn't return. Nobody waits for that.
    }
}

/// Answers the guest where the card or Windows takes too long.
fn watch(common: &Common) {
    let mut state = common.state();
    while !state.is_over {
        let now = Instant::now();
        let late = state.take_owed(|it| it.until <= now);
        if !late.is_empty() {
            let is_late = |number| late.iter().any(|it| it.number == number);
            let given_up: Vec<Job> = state.jobs.extract_if(.., |job| is_late(job.number)).collect();
            let stuck = state.under_way.filter(|&(number, _)| is_late(number)).map(|(_, queue)| queue);
            let is_stuck = stuck.is_some();
            state.is_stuck |= is_stuck;
            drop(state);
            let waits_in_vain = stuck.or_else(|| given_up.first().map(|job| job.work.queue()));
            if !given_up.is_empty() {
                common.log.note("the card doesn't get to the end of a picture that is to be copied".into());
            }
            if is_stuck {
                let text = format!(
                    "a copy doesn't end in {} s, as the card or its driver is slow or hangs. Until it does the \
                     program gets no other",
                    PATIENCE.as_secs()
                );
                common.log.note(text);
            }
            drop(given_up);
            late.into_iter().for_each(|it| it.reply.send(Status::UNSUCCESSFUL));
            // The guest doesn't wait for this.
            waits_in_vain.into_iter().for_each(|queue| common.log.stands(queue));
            state = common.state();
            continue;
        }
        let is_written = state.is_written;
        let others = state.owed.iter().filter(|it| Some(it.number) != is_written);
        state = match others.map(|it| it.until).min() {
            None => common.changed.wait(state).unwrap_or_else(|e| e.into_inner()),
            Some(until) => {
                let waited = common.changed.wait_timeout(state, until - now);
                waited.unwrap_or_else(|e| e.into_inner()).0
            }
        };
    }
}

/// Writes the picture to the kernel's surface.
///
/// # Safety
///
/// `rows` has as many rows and pixels as the part.
unsafe fn gpu_writes(gpu: &dyn Gpu, part: &Part, into: &InRows, rows: &Rows) -> Result<(), String> {
    // SAFETY: as the caller says.
    unsafe { gpu.write_rows(&part.target, into, rows, &part.from, part.to) }
}

struct Worker {
    common: Arc<Common>,
    direct3d: Keeper,
    /// The guest's memory, from the screen's first copy on.
    memory: Option<View>,
    /// The screen's surfaces that the copier has, with their numbers there. The one that was used last is the last.
    /// While one is held its Windows handles are nobody else's.
    given: Vec<(Held, u64)>,
    /// How many of them there have been.
    surfaces: u64,
    /// How many of the screen's copies have their pixels in the log, and since when the last one.
    logged: u32,
    last_logged: Option<Instant>,
    /// So many of the screen's came too late, one after the other.
    late: u32,
}

/// One of the screen's copies that is with the guest, for the log.
struct Written {
    /// It keeps the picture until the next copy.
    buffer: Arc<View>,
    made: Made,
    size: Size,
    by_processor: Duration,
    took: Duration,
}

impl Worker {
    fn new(common: Arc<Common>) -> Self {
        let direct3d = Keeper::new(Arc::clone(&common.gpu), Arc::clone(&common.trouble));
        let (given, surfaces, logged) = (Vec::new(), 0, 0);
        Self { common, direct3d, memory: None, given, surfaces, logged, last_logged: None, late: 0 }
    }

    fn run(mut self) {
        let common = Arc::clone(&self.common);
        loop {
            let waited_for: Vec<_> = common.state().jobs.iter().map(|job| Arc::clone(&job.through)).collect();
            let has_rest = (self.direct3d.is_open() || !self.given.is_empty()) && waited_for.is_empty();
            let rest = has_rest.then(|| Instant::now() + REST);
            let events = [&common.over, &common.knock].into_iter().chain(waited_for.iter().map(|it| &**it));
            if let Err(e) = wait_for_any(events, rest) {
                common.log.note(format!("the copies end, as Windows can't wait for them: {e}"));
                return common.end();
            }
            if common.over.is_signaled() {
                return;
            }
            let knocked = common.knock.take();
            let mut state = common.state();
            let ready = state.jobs.iter().position(|job| job.through.is_signaled());
            let job = ready.map(|at| state.jobs.remove(at));
            state.under_way = job.as_ref().map(|job| (job.number, job.work.queue()));
            if let Some(Job { number, work: Work::Screen(_), .. }) = &job {
                // What came before it may have taken most of the time, and that isn't the copy's fault.
                let owed = state.owed.iter_mut().find(|it| it.number == *number);
                owed.into_iter().for_each(|it| it.until = Instant::now() + PATIENCE);
            }
            drop(state);
            let Some(job) = job else {
                // It wasn't waiting for anything else then. The time isn't looked at, as Windows may be early.
                if rest.is_some() && !knocked {
                    self.direct3d.close();
                    self.forget_some();
                }
                continue;
            };
            let begun = Instant::now();
            let mut written = None;
            let Job { number, work, .. } = job;
            let status = match &work {
                // One before it failed.
                work if common.trouble.refuses(work.is_screen()) => Status::UNSUCCESSFUL,
                Work::Card(copy) => self.copy(copy),
                Work::Screen(desktop) => self.show(number, desktop, &mut written),
            };
            let mut state = common.state();
            state.under_way = None;
            state.is_written = None;
            state.is_stuck = false;
            let owed: Vec<Owed> = state.owed.extract_if(.., |it| it.number == number).collect();
            let was_late = owed.is_empty() && !state.is_over;
            drop(state);
            if was_late && status == Status::SUCCESS {
                // The guest has heard of an error, and that doesn't say that it was no more than this.
                let took = begun.elapsed().as_millis();
                let text = format!("a copy was only late: it ended without a fault, after {took} ms");
                common.log.note_of("a late copy".into(), &text);
            }
            // Before the answer, as the guest may destroy them then and count on having the memory back.
            drop(work);
            owed.into_iter().for_each(|it| it.reply.send(status));
            // The guest doesn't wait for this.
            if let Some(written) = written {
                self.log(number, &written);
            }
        }
    }

    fn copy(&mut self, Copy { part, what, about }: &Copy) -> Status {
        let log = Arc::clone(&self.common.log);
        let driver = match self.by_driver(part) {
            Tried::Done(()) => {
                log.note_of(
                    format!("{what} by the driver"),
                    &format!("{about}: the graphics driver copies it"),
                );
                return Status::SUCCESS;
            }
            Tried::Left => return Status::UNSUCCESSFUL,
            Tried::NotNow(why) | Tried::Refused(why) => why,
        };
        let direct3d = match self.by_direct3d(part) {
            Tried::Done(()) => {
                let text = format!("{about}: Direct3D copies it, as the graphics driver doesn't ({driver})");
                log.note_of(format!("{what} by Direct3D"), &text);
                return Status::SUCCESS;
            }
            Tried::Left => return Status::UNSUCCESSFUL,
            Tried::NotNow(why) | Tried::Refused(why) => why,
        };
        let text = format!("{about}: isn't copied. The graphics driver: {driver}. Direct3D: {direct3d}");
        log.note_of(format!("{what} not: {driver}, {direct3d}"), &text);
        // A line of its own, as one can only be so long.
        let source = format!("{what} that isn't copied is {}", self.source_in_words(&part.source));
        log.note_of(format!("{what} not, its source"), &source);
        Status::NOT_SUPPORTED
    }

    /// What another way to copy it would have to go by.
    fn source_in_words(&self, source: &Held) -> String {
        let gpu = &self.common.gpu;
        let layout = layout_in_words(gpu.vendor(), &source.private_data);
        let layout = layout.unwrap_or_else(|| "in a layout that isn't known here".into());
        let locked = if gpu.is_locked(source) { "locked" } else { "not locked" };
        let shared = if source.is_shareable { "made to be shared" } else { "not made to be shared" };
        format!("{locked}, {shared}, {layout}")
    }

    /// The screen's picture gets to its target.
    fn show(&mut self, number: u64, desktop: &Desktop, written: &mut Option<Written>) -> Status {
        let (status, why) = match self.copy_by_copier(number, desktop) {
            Ok(copied) => {
                self.late = 0;
                *written = copied;
                return Status::SUCCESS;
            }
            Err((NotMade::Refused, why)) => (Status::NOT_SUPPORTED, why),
            Err((NotMade::NotYet, why)) => (Status::UNSUCCESSFUL, why),
            Err((NotMade::Failed, why)) => {
                self.common.trouble.is_spent();
                self.given.clear();
                (Status::UNSUCCESSFUL, format!("{why}. The card gets no more copies from this process"))
            }
        };
        let what = match desktop.target {
            Onto::Pages(_) => "the guest's pages",
            Onto::Rows(_) => "the kernel's surface",
        };
        self.common.log.note(format!("the screen's picture isn't copied to {what}: {why}"));
        status
    }

    /// The copier closes those that the guest has destroyed, as soon as there is no copy under way.
    fn forget_some(&mut self) {
        let Some(copier) = self.common.gpu.copier() else { return };
        for (_, surface) in self.given.extract_if(.., |(held, _)| held.is_the_last()) {
            copier.forget(surface);
        }
    }

    /// What the copier knows the surface by.
    fn give(&mut self, copier: &dyn Copier, source: &Held) -> Result<u64, (NotMade, String)> {
        let given = match self.given.iter().position(|(held, _)| held.backing == source.backing) {
            Some(at) => self.given.remove(at),
            None => {
                let handle = self.common.gpu.share(source);
                let no_handle = |status: Status| format!("the surface can't be shared: {:#x}", status.0);
                // That's about this surface. The next one may be another.
                let handle = handle.map_err(|status| (NotMade::Refused, no_handle(status)))?;
                self.surfaces += 1;
                copier.open(self.surfaces, handle);
                (source.clone(), self.surfaces)
            }
        };
        let surface = given.1;
        self.forget_some();
        if self.given.len() >= MOST_SURFACES {
            copier.forget(self.given.remove(0).1);
        }
        self.given.push(given);
        Ok(surface)
    }

    /// Too late for the guest, but the card did it. Twice in a row is as good as a card that fails.
    fn came_too_late(&mut self) -> (NotMade, String) {
        self.late += 1;
        let kind = if self.late > 1 { NotMade::Failed } else { NotMade::NotYet };
        (kind, "it took too long".into())
    }

    fn copy_by_copier(
        &mut self,
        number: u64,
        desktop: &Desktop,
    ) -> Result<Option<Written>, (NotMade, String)> {
        let failed = |why: String| (NotMade::Failed, why);
        let refused = |why: String| (NotMade::Refused, why);
        let Desktop { part, whole, target } = desktop;
        let common = Arc::clone(&self.common);
        #[cfg(any(test, feature = "testing"))]
        if common.gpu.screens_copies() == super::ScreensCopies::TakenForMade {
            return Ok(None);
        }
        let copier = common.gpu.copier().ok_or_else(|| refused("nobody is there to copy it".into()))?;
        if self.memory.is_none() && matches!(target, Onto::Pages(_)) {
            let section = common.gpu.guest_memory();
            let section = section.ok_or_else(|| refused("the guest's memory isn't here".into()))?;
            let view = View::of(section);
            self.memory = Some(view.map_err(|e| refused(format!("the guest's memory can't be seen: {e}")))?);
        }
        let surface = self.give(&*copier, &part.source)?;
        // The card may have taken long over the picture.
        if !common.is_owed(number) {
            return Err((NotMade::NotYet, "the guest doesn't wait for it any more".into()));
        }
        let end = Arc::new(Event::new().map_err(|e| failed(e.to_string()))?);
        let (says, said) = mpsc::channel();
        let (ends, begun) = (Arc::clone(&end), Instant::now());
        let within = PATIENCE.as_millis() as u32;
        let pitch = part.source.rows;
        let order = Order { number: next_number(), surface, size: *whole, part: part.from, pitch, within };
        let of_order = Arc::clone(&common);
        copier.copy(
            order,
            Box::new(move |how| {
                if matches!(how, Said::Begun) {
                    return of_order.has_begun(number);
                }
                // Nobody listens any more if it took too long.
                let _ = says.send(how);
                ends.signal();
            }),
        );
        if !is_through(&common.over, &end, Some(begun + LEFT_AFTER)) {
            return Err(failed("a copy doesn't end".into()));
        }
        let (made, buffer) = match said.try_recv() {
            Ok(Said::Copied(made, buffer)) => (made, buffer),
            Ok(Said::Not(kind, why)) => return Err((kind, why)),
            Ok(Said::Begun | Said::Model(_)) | Err(_) => {
                return Err(failed("nobody says how it went".into()));
            }
        };
        let took = begun.elapsed();
        if !common.may_write(number) {
            return Err(self.came_too_late());
        }
        let size @ (width, height) = order.picture();
        let pitch = width as usize * PIXEL;
        let first = buffer.at(0, pitch * height as usize);
        let first = first.ok_or_else(|| failed("the buffer is too small".into()))?.cast_const();
        let rows = Rows { first, pitch, has_red_first: made.has_red_first, format: made.format };
        // SAFETY: the buffer has as many rows as the part, which was only taken inside of both, and it stays while
        // `buffer` does. The copier is told to write there only by the next order. What is in it is only copied as
        // pixels, and nothing goes by it.
        let written = unsafe {
            match (target, &self.memory) {
                (Onto::Rows(into), _) => gpu_writes(&*common.gpu, part, into, &rows),
                (Onto::Pages(pages), Some(memory)) => {
                    pages.write(memory, &rows, &part.from, part.to).map_err(|e| e.to_string())
                }
                (Onto::Pages(_), None) => Err("the guest's memory isn't here".into()),
            }
        };
        // The card did its part, so the next one may be made.
        written.map_err(|e| refused(format!("the processor can't write it: {e}")))?;
        let by_processor = begun.elapsed() - took;
        Ok(Some(Written { buffer, made, size, by_processor, took }))
    }

    /// The first ones, and then one in each second.
    fn log(&mut self, number: u64, written: &Written) {
        if self.logged >= FIRST_LOGGED && self.last_logged.is_some_and(|at| at.elapsed().as_secs() < 1) {
            return;
        }
        (self.logged, self.last_logged) = (self.logged.saturating_add(1), Some(Instant::now()));
        let Written { buffer, made, size: size @ (width, height), by_processor, took } = written;
        let pitch = *width as usize * PIXEL;
        let Some(first) = buffer.at(0, pitch * *height as usize) else { return };
        let rows = Rows { first, pitch, has_red_first: made.has_red_first, format: made.format };
        // SAFETY: the buffer has so many rows, and stays while it's held.
        let pixels = unsafe { number_of(&rows, *size) };
        eprintln!(
            "the screen's copy {number}: {width}x{height}, pixels {pixels:016x}, from format {}, {} us by the card, {} us \
             by the processor to the buffer and {} us from there. In all {} us to the buffer",
            made.format,
            made.by_card,
            made.by_processor,
            by_processor.as_micros(),
            took.as_micros()
        );
    }

    fn by_driver(&self, part: &Part) -> Tried {
        let gpu = &self.common.gpu;
        let begun = Event::new().map_err(|_| Status::NO_MEMORY).and_then(|end| {
            let point = gpu.copy(part)?;
            gpu.wake_at(&point, end.handle())?;
            Ok((point, end))
        });
        match begun {
            // The point is held too, as its fence is what signals the end.
            Ok((_point, end)) if is_through(&self.common.over, &end, None) => Tried::Done(()),
            Ok(_) => Tried::Left,
            // That's our own answer, and the driver never heard of it.
            Err(Status::NOT_SUPPORTED) => Tried::Refused("it isn't asked, as that isn't written yet".into()),
            Err(status) => Tried::Refused(format!("{:#x}", status.0)),
        }
    }

    fn by_direct3d(&mut self, part: &Part) -> Tried {
        if part.target.runtime_data.is_empty() {
            return Tried::Refused("it didn't make the target".into());
        }
        self.direct3d.copy(&self.common.over, |direct3d, gpu, end| direct3d.start(gpu, part, end))
    }
}

#[cfg(test)]
mod tests;
