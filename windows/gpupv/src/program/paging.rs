//! What a program's paging queues still have to do when it gives the card work.
//!
//! Windows puts memory on the card and changes addresses in its own time, and says which value of the queue's fence to
//! wait for. Before work goes to the card, its context gets a wait here for the last of these values, unless it has one
//! already. The card waits, and nobody here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use guesthouse_messages::{Command, Status};

use super::Session;
use super::addresses::PENDING;
use super::backlog::EACH;
use super::stands::Awaited;
use crate::driver::Until;
use crate::goods::Goods;
use crate::objects::{Engine, Objects, PagingQueue, lock};

/// So many times it's told that work came while a change was pending. The rest is only counted.
const MOST_TOLD: u64 = 5;
/// So many queues, and contexts, are told of after a fault.
const MOST_AT_A_FAULT: usize = 4;
/// A paging queue that work waits for is told of if it gets nowhere for so long.
const SLOW: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 2000 });

/// The value to wait for after an answer that went well. Windows documents that a mapping's value has to be waited for
/// whatever the status says, and that it's 0 if there is nothing to wait for. Other values count only if it says that
/// they do.
pub(super) fn done_at(command: Command, status: Status, value: u64) -> Option<u64> {
    (status == PENDING || (command == Command::MapGpuAddresses && value != 0)).then_some(value)
}

/// What a paging queue's guest was told so far.
#[derive(Default)]
pub struct Told {
    /// The largest value that it got for something that wasn't done yet.
    largest: u64,
    last: Option<(Command, Status, u64)>,
    /// How far the queue was at the last look, and since when. It's told of once.
    seen: Option<(u64, Instant)>,
    is_slow: bool,
}

/// What a context or a hardware queue was given, for this and for the log.
#[derive(Default)]
pub struct Order {
    /// For which values of the paging queues' fences it waits, by the queues' serials.
    waits: HashMap<u64, Waits>,
    /// How much work it got, and when the last of it came.
    work: u64,
    last: Option<Instant>,
    /// The last shared fence that the guest had it wait for.
    pub(super) awaited: Option<Awaited>,
}

#[derive(Default, Clone, Copy)]
struct Waits {
    by_the_guest: u64,
    by_us: u64,
}

impl Waits {
    fn most(self) -> u64 {
        self.by_the_guest.max(self.by_us)
    }
}

/// How often a program's work came in which way.
#[derive(Default)]
pub struct Tally {
    work: u64,
    early: u64,
    /// Changes that Windows never hears of, answered while an earlier one wasn't done.
    raised: u64,
    /// The same of Windows' own answers: done, with the value 0.
    zeroes: u64,
}

#[cfg(test)]
impl Told {
    pub fn is_slow(&self) -> bool {
        self.is_slow
    }
}

impl PagingQueue {
    /// Whether all is done that the guest was told of.
    pub fn is_through(&self) -> bool {
        self.has_reached(lock(&self.told).largest)
    }

    fn in_words(&self) -> String {
        let told = lock(&self.told);
        let last = match told.last {
            None => "It has given no answer yet".into(),
            Some((command, status, value)) => {
                format!("Its last answer was {:#x} with the value {value}, to {command:?}", status.0)
            }
        };
        format!("a paging queue is at {} of {}. {last}", self.reached(), told.largest)
    }
}

impl Session {
    /// The value that goes back for a change by this queue, which went well. Windows gave one, or never hears of such a
    /// change, and then it's done at once. The guest may keep only the last value that it got, so for those it gets the
    /// largest so far. To wait for that is always enough.
    pub(super) fn value_for(
        &self,
        queue: &PagingQueue,
        command: Command,
        status: Status,
        of_windows: Option<u64>,
    ) -> u64 {
        let is_through = queue.is_through();
        let mut told = lock(&queue.told);
        let value = of_windows.unwrap_or(told.largest);
        told.largest = told.largest.max(done_at(command, status, value).unwrap_or(0));
        told.last = Some((command, status, value));
        if status != PENDING && of_windows.is_some() && !queue.has_reached(value) {
            self.say_once(format!(
                "Windows says that {command:?} is done, and its paging queue isn't there yet"
            ));
        }
        if !is_through {
            let mut tally = lock(&self.tally);
            tally.raised += u64::from(of_windows.is_none());
            tally.zeroes += u64::from(of_windows == Some(0));
        }
        value
    }

    /// The guest has a context or a hardware queue wait for these.
    pub(super) fn note_waits(&self, objects: &Objects, engine: &Engine, fences: &[u32], values: &[u64]) {
        let mut order = lock(engine.order());
        for (&fence, &value) in fences.iter().zip(values) {
            if let Some(queue) = objects.paging_queues.values().find(|queue| queue.sync_object == fence) {
                let waits = order.waits.entry(queue.serial).or_default();
                waits.by_the_guest = waits.by_the_guest.max(value);
            } else if let Some(awaited) = Awaited::of(objects, fence, value) {
                order.awaited = Some(awaited);
            }
        }
    }

    /// Before work goes to a context or a hardware queue: has it wait for the changes that its device was promised and
    /// that aren't done, unless it waits for them already.
    ///
    /// Nothing can go around in a circle by this. A paging queue takes the guest's changes in their order and waits for
    /// no fence, as [`Self::wait_on_gpu`] knows only contexts and hardware queues. What this one was given before
    /// goes on, as the wait comes behind it.
    pub(super) fn wait_for_changes(&self, objects: &Objects, engine: &Engine) {
        let device = engine.device().handle;
        let mut order = lock(engine.order());
        order.work += 1;
        order.last = Some(Instant::now());
        lock(&self.tally).work += 1;
        let its = || objects.paging_queues.values().filter(|queue| queue.device.handle == device);
        let is_early = |queue: &&Arc<PagingQueue>| {
            let waits = order.waits.get(&queue.serial).copied().unwrap_or_default();
            let largest = lock(&queue.told).largest;
            waits.most() < largest && !queue.has_reached(largest)
        };
        let early: Vec<&Arc<PagingQueue>> = its().filter(is_early).collect();
        if early.is_empty() {
            return;
        }
        let first = {
            let mut tally = lock(&self.tally);
            tally.early += 1;
            tally.early <= MOST_TOLD
        };
        if first {
            let by_the_guest = order.waits.get(&early[0].serial).map_or(0, |waits| waits.by_the_guest);
            self.say(format_args!(
                "work came while a change was pending, so its context gets a wait: {}. By the guest it waits for \
                 {by_the_guest}",
                early[0].in_words()
            ));
        }
        let fences: Vec<u32> = early.iter().map(|queue| queue.sync_object).collect();
        let values: Vec<u64> = early.iter().map(|queue| lock(&queue.told).largest).collect();
        // Without room for the wait, the work is passed on now.
        let Ok(room) = self.take(Goods::Queued, EACH * fences.len()) else {
            self.say_once(
                "there's no room for work to wait for a paging queue, so it's passed on now".into(),
            );
            return;
        };
        let waits = match engine {
            Engine::Context(context) => {
                self.driver.wait_on_gpu(context.handle, &fences, Until::Each(&values))
            }
            Engine::Queue(queue) => self.driver.wait_in_queue(queue.handle, &fences, &values),
        };
        if let Err(why) = waits {
            self.say_once(format!("work can't be made to wait for a paging queue: {:#x}", why.0));
            return;
        }
        lock(engine.backlog()).add(Arc::new(room));
        // Queues that are gone have no serial that comes again.
        order.waits.retain(|&serial, _| its().any(|queue| queue.serial == serial));
        for (queue, value) in early.iter().zip(values) {
            order.waits.entry(queue.serial).or_default().by_us = value;
        }
    }

    /// Tells once of each paging queue that gets nowhere while work waits for it by our wish.
    pub(super) fn look_at_paging(&self, objects: &Objects) {
        for queue in objects.paging_queues.values() {
            let reached = queue.reached();
            {
                let mut told = lock(&queue.told);
                let since = match told.seen {
                    Some((then, since)) if then == reached && then < told.largest => since,
                    _ => told.seen.insert((reached, Instant::now())).1,
                };
                if told.is_slow || since.elapsed() < SLOW {
                    continue;
                }
            }
            let ours = |order: &Mutex<Order>| {
                let waits = lock(order).waits.get(&queue.serial).map_or(0, |waits| waits.by_us);
                (waits > reached).then_some(waits)
            };
            let contexts = objects.contexts.values().filter_map(|context| ours(&context.order));
            let waits: Vec<u64> =
                contexts.chain(objects.queues.values().filter_map(|queue| ours(&queue.order))).collect();
            if let Some(until) = waits.iter().max() {
                lock(&queue.told).is_slow = true;
                self.say(format_args!(
                    "OUR WAIT ISN'T THROUGH: {} contexts wait for a paging queue until {until}, and it got nowhere \
                     for {} ms. {}",
                    waits.len(),
                    SLOW.as_millis(),
                    queue.in_words()
                ));
            }
        }
    }

    /// How a device's paging queues and its contexts are, for the log after a fault.
    pub(super) fn paging_in_words(&self, objects: &Objects, device: u32) -> Vec<String> {
        let mut lines = Vec::new();
        let queues: Vec<_> =
            objects.paging_queues.values().filter(|queue| queue.device.handle == device).collect();
        lines.extend(queues.iter().take(MOST_AT_A_FAULT).map(|queue| queue.in_words()));
        let contexts = objects.contexts.values().map(|context| Engine::Context(Arc::clone(context)));
        let hardware = objects.queues.values().map(|queue| Engine::Queue(Arc::clone(queue)));
        let mut engines: Vec<Engine> = contexts.chain(hardware).collect();
        engines.retain(|engine| engine.device().handle == device && lock(engine.order()).last.is_some());
        // The one with the latest work first.
        engines.sort_by_key(|engine| std::cmp::Reverse(lock(engine.order()).last));
        for engine in engines.iter().take(MOST_AT_A_FAULT) {
            let order = lock(engine.order());
            let ago = order.last.map_or(0, |last| last.elapsed().as_millis());
            let waits: Vec<String> = queues
                .iter()
                .filter_map(|queue| order.waits.get(&queue.serial))
                .map(|waits| format!("{} by the guest and {} by us", waits.by_the_guest, waits.by_us))
                .collect();
            let waits = if waits.is_empty() { "nothing".into() } else { waits.join(", ") };
            lines.push(format!(
                "a context got {} pieces of work, the last {ago} ms ago, and waited for these values: {waits}",
                order.work
            ));
        }
        lines
    }

    /// All of it, once, when the program goes.
    pub(super) fn say_tally(&self) {
        let Tally { work, early, raised, zeroes } = std::mem::take(&mut *lock(&self.tally));
        if work > 0 {
            self.say(format_args!(
                "it gave the card {work} pieces of work, {early} of them while a change was pending that the context \
                 had no wait for yet. Meanwhile {raised} answers of ours had the last value, and {zeroes} of \
                 Windows' the value 0"
            ));
        }
    }
}

/// How often work came, how often while a change was pending, and how many answers had the last value or 0 meanwhile.
#[cfg(test)]
pub fn told(session: &Session) -> [u64; 4] {
    let tally = lock(&session.tally);
    [tally.work, tally.early, tally.raised, tally.zeroes]
}
