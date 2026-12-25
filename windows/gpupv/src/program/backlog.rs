//! How much the card still has to do for a program.
//!
//! Windows keeps what a context was given until the card gets there. So all that is queued counts until a point of ours
//! behind it is reached. No memory is given back because of a point. A context's point has no address on the card (see
//! `start_points`), and a hardware queue's has one.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use guesthouse_messages::queue::{PresentToken, SubmitToQueue};
use guesthouse_messages::sync::{SignalSharedFence, SignalSyncObject, WaitOnGpu};
use guesthouse_messages::wire::u32_at;
use guesthouse_messages::{Command, HEADER_SIZE};

use super::{Answered, Asked, Change, Failure, Handled, INVALID, Session, work};
use crate::goods::{Goods, Taken};
use crate::objects::{Backlog, Changer, Engine, Objects, PagingQueue, lock};

/// What each thing in a queue takes of Windows' memory, beside what its message brings along. An estimate.
pub(super) const EACH: usize = 1024;

/// How long a program waits for the card to get on before it's refused. Windows resets a card that works on one
/// thing for more than two seconds, so by then something is done, unless all of it waits for a fence. The program's
/// next messages wait meanwhile. If one of those is to raise that fence, the one that waits here is refused.
const PATIENCE: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 3000 });
const LOOK_AGAIN: Duration = Duration::from_millis(5);

/// How long a context that is about to be destroyed, or whose addresses are to be freed, may take for what it still
/// has to change of those.
const LAST_PATIENCE: Duration = Duration::from_millis(100);

/// What a message gives these contexts or queues to do, and the room it takes.
struct Queued {
    on: Vec<u32>,
    room: Arc<Taken>,
}

/// The contexts or queues that a message gives something to do. One that is cut short has none, and is refused
/// later.
fn queues_on(command: Command, m: &[u8]) -> Vec<u32> {
    let named = match command {
        Command::SubmitToContext => work::contexts_of(m).map(|list| list.iter().collect()),
        // None if it's the processor that signals.
        Command::SignalSyncObject => SignalSyncObject::parse(m).map(|ask| ask.contexts.iter().collect()),
        Command::SubmitToHardwareQueue => SubmitToQueue::parse(m).map(|ask| vec![ask.queue]),
        Command::SignalSharedFence => SignalSharedFence::parse(m).map(|ask| vec![ask.context]),
        Command::WaitOnGpu => WaitOnGpu::parse(m).map(|ask| vec![ask.queue_or_context]),
        Command::PresentToken => PresentToken::parse(m).map(|ask| vec![ask.context]),
        Command::UpdateGpuAddresses => u32_at(m, HEADER_SIZE + 12).map(|context| vec![context]),
        _ => return Vec::new(),
    };
    named.unwrap_or_default()
}

impl Session {
    /// Does what a message asks for, and counts what it has queued.
    pub(super) fn carry_out(&self, command: Command, asked: &Asked<'_>, out: &mut Answered) -> Handled {
        let queued = self.room_to_queue(command, asked.message)?;
        self.dispatch(command, asked, out)?;
        if let Some(queued) = queued {
            self.is_queued(&queued);
        }
        Ok(())
    }

    fn room_to_queue(&self, command: Command, m: &[u8]) -> Result<Option<Queued>, Failure> {
        let on = queues_on(command, m);
        if on.is_empty() {
            return Ok(None);
        }
        if on.len() > work::MOST_CONTEXTS {
            return Err(INVALID);
        }
        // Each of them may get a copy of its own.
        let bytes = on.len() * (EACH + m.len());
        if !self.purse.has_room(Goods::Queued, bytes as u64) {
            self.wait_for_room(bytes as u64);
        }
        let room = Arc::new(self.take(Goods::Queued, bytes)?);
        Ok(Some(Queued { on, room }))
    }

    /// Waits for the card to get on, without keeping anybody else from the objects meanwhile. A program that has
    /// waited for nothing doesn't wait again until there was room once more.
    fn wait_for_room(&self, bytes: u64) {
        let start = Instant::now();
        loop {
            self.look_at_queues();
            if self.purse.has_room(Goods::Queued, bytes) {
                self.is_stuck.store(false, Ordering::Relaxed);
                return;
            }
            if self.is_stuck.load(Ordering::Relaxed) {
                return;
            }
            if start.elapsed() > PATIENCE {
                break;
            }
            std::thread::sleep(LOOK_AGAIN);
        }
        self.is_stuck.store(true, Ordering::Relaxed);
        self.say(format_args!("the card isn't getting on with what was queued, so nothing more is taken"));
    }

    /// Finds out how far each context and queue is, and has those say it that haven't been asked to.
    pub(super) fn look_at_queues(&self) {
        let objects = &mut *lock(&self.objects);
        let contexts = objects.contexts.values().map(|context| Engine::Context(Arc::clone(context)));
        let queues = objects.queues.values().map(|queue| Engine::Queue(Arc::clone(queue)));
        let engines: Vec<Engine> = contexts.chain(queues).collect();
        for engine in &engines {
            if lock(engine.backlog()).is_open() {
                // Without a point it goes on counting.
                let _ = self.raise_point(objects, engine);
            }
            engine.settle();
        }
    }

    /// These are about to be destroyed. They get a moment for what they were given to map and to unmap, and what isn't
    /// done by then counts until the program ends.
    pub(super) fn let_change(&self, objects: &mut Objects, changers: Vec<Changer>) {
        let end = Instant::now() + LAST_PATIENCE;
        for changer in changers {
            self.look_at_changes(objects, &changer);
            while lock(changer.backlog()).changes().next().is_some() && Instant::now() < end {
                std::thread::sleep(LOOK_AGAIN);
                changer.settle();
            }
            let left = lock(changer.backlog());
            if left.changes().next().is_some() {
                self.say(format_args!(
                    "a context goes before it has changed its addresses, so those go on counting"
                ));
                objects.never_done.extend(left.changes().cloned());
            }
        }
    }

    /// A paging queue is about to be destroyed. It gets a moment for what the guest was told of, as work may wait for
    /// its fence, by the guest's wish or by ours.
    pub(super) fn let_page(&self, queue: &PagingQueue) {
        let end = Instant::now() + LAST_PATIENCE;
        while !queue.is_through() && Instant::now() < end {
            std::thread::sleep(LOOK_AGAIN);
        }
        if !queue.is_through() {
            self.say(format_args!("a paging queue goes before it has done all that it was given"));
        }
    }

    /// Finds out how far it is with its changes, and has a context say it that hasn't been asked to.
    fn look_at_changes(&self, objects: &mut Objects, changer: &Changer) {
        changer.settle();
        let is_unsaid = |backlog: &Backlog| backlog.is_open() && backlog.changes().next().is_some();
        if let Changer::Context(context) = changer
            && is_unsaid(&lock(&context.backlog))
        {
            // Without a point it goes on counting.
            let _ = self.raise_point(objects, &Engine::Context(Arc::clone(context)));
            changer.settle();
        }
    }

    /// Addresses are about to be freed, by nobody that has an order with those that map. A program does that once
    /// they are through, and this is for what nobody has seen yet.
    pub(super) fn let_map(&self, objects: &mut Objects, base: u64, bytes: u64, change: &Change) {
        let end = Instant::now() + LAST_PATIENCE;
        let changers = objects.changers();
        changers.iter().for_each(|changer| self.look_at_changes(objects, changer));
        while objects.runs.may_come_after(base, bytes, change) && Instant::now() < end {
            std::thread::sleep(LOOK_AGAIN);
            changers.iter().for_each(Changer::settle);
        }
    }

    /// Something was queued, and counts until the last of these is through with it.
    fn is_queued(&self, queued: &Queued) {
        let objects = &mut *lock(&self.objects);
        for &handle in &queued.on {
            let Ok(engine) = objects.engine(handle) else { continue };
            engine.settle();
            let is_much = lock(engine.backlog()).add(Arc::clone(&queued.room));
            if is_much {
                let _ = self.raise_point(objects, &engine);
            }
        }
    }
}
