//! Where a program's memory is mapped. Each run of addresses costs the card and Windows something, and one
//! allocation can be at any number of them, so they count like what they lead to.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, Weak};

use guesthouse_messages::Status;
use guesthouse_messages::address::PAGE_SIZE;

use super::Session;
use crate::goods::{Goods, Taken};
use crate::objects::{Memory, lock};

/// How many runs of memory that is gone may pile up before somebody looks for them.
const MOST_STALE: usize = 1024;

/// What the card's tables need for a page. Those above them are few.
const TABLES_FOR_A_PAGE: u64 = 8;

/// What a run counts for: that it's there, and the card's tables for it.
pub type Cost = [Taken; 2];

/// Changes of addresses that a context or a paging queue was given in one go. Whoever has it does so until that is
/// through with them, and only then is anything really there, or gone.
pub struct Change {
    /// Which context or queue. It does things in their order. Zero is none of them.
    on: u64,
    /// What those counted for that won't be there any more.
    gone: Mutex<Vec<Taken>>,
}

impl Change {
    pub fn new(on: u64) -> Arc<Self> {
        Arc::new(Self { on, gone: Mutex::default() })
    }

    fn lets_go(&self, of: impl IntoIterator<Item = Taken>) {
        lock(&self.gone).extend(of);
    }
}

enum Of {
    /// It goes with this memory, which has what it counts for, by this number. The last is which allocation it is.
    Memory(Weak<Memory>, u64, u32),
    /// Nothing is behind it, or it isn't known what, so it stays until the program gives it back.
    Bare(Cost),
}

struct Run {
    end: u64,
    of: Of,
    /// What put it there. It's gone once that is done.
    by: Weak<Change>,
    on: u64,
}

impl Run {
    /// Whether it may get there only after this change, which then doesn't take it away.
    fn may_come_after(&self, change: &Change) -> bool {
        self.by.strong_count() > 0 && (self.on == 0 || self.on != change.on)
    }

    fn has_memory(&self) -> bool {
        match &self.of {
            Of::Memory(memory, ..) => memory.strong_count() > 0,
            Of::Bare(_) => true,
        }
    }
}

/// Contexts and queues don't wait for each other. So what one was given to map stays when another is given to unmap it
/// or to map something else there, until a change that is given once the first is through.
#[derive(Default)]
pub struct Runs {
    /// By where they start. No two of them overlap.
    known: BTreeMap<u64, Run>,
    /// Those that stayed like that, with where they start. There may be any number of them at an address.
    stayed: Vec<(u64, Run)>,
    /// How many there may be before those of memory that is gone are thrown out.
    most: usize,
    last_number: u64,
}

impl Session {
    pub(super) fn cost_of_run(&self, bytes: u64) -> Result<Cost, Status> {
        Ok([self.take(Goods::Addresses, 1)?, self.room_for_tables(bytes)?])
    }

    /// The card's tables for so many bytes of addresses count as memory.
    pub(super) fn room_for_tables(&self, bytes: u64) -> Result<Taken, Status> {
        self.take(Goods::Memory, tables_for(bytes) as usize)
    }
}

impl Runs {
    /// There is one at this address after the change, in the place of what was there. `spare` is for what `free` needs
    /// it for.
    pub fn add(
        &mut self,
        at: u64,
        bytes: u64,
        memory: Option<(&Arc<Memory>, u32)>,
        cost: Cost,
        spare: Taken,
        change: &Arc<Change>,
    ) {
        self.free(at, bytes, Some(spare), change);
        let by = (Arc::downgrade(change), change.on);
        let run = self.run(at.saturating_add(bytes), memory, cost, by);
        self.known.insert(at, run);
        if self.known.len() + self.stayed.len() > self.most.max(MOST_STALE) {
            self.known.retain(|_, run| run.has_memory());
            self.stayed.retain(|(_, run)| run.has_memory());
            self.most = 2 * (self.known.len() + self.stayed.len());
        }
    }

    /// Nothing is at these addresses after the change. What reaches further is cut, and counts for what is left of it.
    /// Two runs are left if that was out of its middle, and `spare` is for the second. Without that it stays whole.
    ///
    /// The change gets what the rest counted for.
    pub fn free(&mut self, base: u64, bytes: u64, mut spare: Option<Taken>, change: &Change) {
        let end = base.saturating_add(bytes);
        for at in self.touched(base, end) {
            let Some(run) = self.known.remove(&at) else { continue };
            if run.may_come_after(change) {
                self.stayed.push((at, run));
            } else {
                let left = self.cut(at, run, base..end, &mut spare, change);
                self.known.extend(left);
            }
        }
        let is_over = |(at, run): &mut (u64, Run)| *at < end && base < run.end && !run.may_come_after(change);
        let over: Vec<(u64, Run)> = self.stayed.extract_if(.., is_over).collect();
        for (at, run) in over {
            let left = self.cut(at, run, base..end, &mut spare, change);
            self.stayed.extend(left);
        }
    }

    /// Whether anything stays there after such a change, as it may come later.
    pub fn may_come_after(&self, base: u64, bytes: u64, change: &Change) -> bool {
        let end = base.saturating_add(bytes);
        let mut stayed = self.stayed.iter().filter(|(at, run)| *at < end && base < run.end);
        self.touched(base, end).iter().any(|at| self.known[at].may_come_after(change))
            || stayed.any(|(_, run)| run.may_come_after(change))
    }

    /// How far into which run an address is, how long that is, and whether it still has memory.
    pub fn at(&self, address: u64) -> Option<(u64, u64, bool)> {
        let (&at, run) = self.known.range(..=address).next_back().filter(|(_, run)| address < run.end)?;
        Some((address - at, run.end - at, run.has_memory()))
    }

    /// Which allocation all of these addresses lead to, and its memory. None if they aren't all in one run.
    pub fn allocation_at(&self, address: u64, bytes: u64) -> Option<(u32, Arc<Memory>)> {
        let end = address.checked_add(bytes)?;
        let (_, run) = self.known.range(..=address).next_back().filter(|(_, run)| end <= run.end)?;
        match &run.of {
            Of::Memory(memory, _, allocation) => Some((*allocation, memory.upgrade()?)),
            Of::Bare(_) => None,
        }
    }

    /// Whether what put it there isn't seen to be done.
    pub fn is_awaited(&self, address: u64) -> bool {
        let run = self.known.range(..=address).next_back().filter(|(_, run)| address < run.end);
        run.is_some_and(|(_, run)| run.by.strong_count() > 0)
    }

    /// How far past the end of the last run before it an address is that is in none.
    pub fn end_before(&self, address: u64) -> Option<u64> {
        let (_, run) = self.known.range(..=address).next_back()?;
        address.checked_sub(run.end)
    }

    /// Where those start that no other has taken the place of, and that reach in there.
    fn touched(&self, base: u64, end: u64) -> Vec<u64> {
        let before = self.known.range(..base).next_back().filter(|(_, run)| base < run.end);
        before.into_iter().chain(self.known.range(base..end)).map(|(&at, _)| at).collect()
    }

    /// What is left of a run without these addresses.
    fn cut(
        &mut self,
        at: u64,
        run: Run,
        out: Range<u64>,
        spare: &mut Option<Taken>,
        change: &Change,
    ) -> Vec<(u64, Run)> {
        let run_end = run.end;
        if at < out.start && out.end < run_end && spare.is_none() {
            return vec![(at, run)];
        }
        let Run { of, by, on, .. } = run;
        let (memory, cost) = match of {
            Of::Bare(cost) => (None, Some(cost)),
            Of::Memory(memory, number, allocation) => {
                let memory = memory.upgrade();
                let cost = memory.as_ref().and_then(|memory| lock(&memory.runs).remove(&number));
                (memory.map(|memory| (memory, allocation)), cost)
            }
        };
        // Without a cost its memory is gone, and the run with it.
        let Some([one, mut tables]) = cost else { return Vec::new() };
        let mut left = Vec::new();
        let mut ones = [Some(one), spare.take()].into_iter().flatten();
        for piece in [at..out.start, out.end..run_end] {
            if piece.start < piece.end
                && let Some(one) = ones.next()
            {
                let cost = [one, tables.split_off(tables_for(piece.end - piece.start))];
                let memory = memory.as_ref().map(|(memory, allocation)| (memory, *allocation));
                left.push((piece.start, self.run(piece.end, memory, cost, (by.clone(), on))));
            }
        }
        if left.is_empty() {
            change.lets_go(ones.next());
        }
        *spare = ones.next();
        change.lets_go([tables]);
        left
    }

    fn run(
        &mut self,
        end: u64,
        memory: Option<(&Arc<Memory>, u32)>,
        cost: Cost,
        (by, on): (Weak<Change>, u64),
    ) -> Run {
        let of = match memory {
            Some((memory, allocation)) => {
                self.last_number += 1;
                lock(&memory.runs).insert(self.last_number, cost);
                Of::Memory(Arc::downgrade(memory), self.last_number, allocation)
            }
            None => Of::Bare(cost),
        };
        Run { end, of, by, on }
    }
}

fn tables_for(bytes: u64) -> u64 {
    bytes.div_ceil(PAGE_SIZE) * TABLES_FOR_A_PAGE
}
