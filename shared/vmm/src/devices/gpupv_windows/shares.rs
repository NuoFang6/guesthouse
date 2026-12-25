// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the guest's programs share with each other, by the numbers that the guest knows it by.
//!
//! Shared memory is on its maker's account as long as that has it. After that it counts for nobody but the guest,
//! until neither a program nor this process has anything to open it by. A process can share no more than is on its
//! account.

use std::collections::{BTreeMap, VecDeque, btree_map};
use std::os::windows::io::OwnedHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use guesthouse_gpupv::ProgramId;
use guesthouse_gpupv::driver::SharedKind;
use guesthouse_gpupv::link::Behind;

/// Below Windows' own numbers for shared things, which the guest puts in the same places.
const FIRST: u32 = 0x0100_0000;
const END: u32 = 0x0200_0000;
const STEP: u32 = 0x40;

/// Something shared, as this process has it, with its kind for whoever opens it.
pub struct What {
    pub handle: OwnedHandle,
    pub kind: SharedKind,
}

struct Entry {
    what: Arc<What>,
    /// The guest gave it this number by a message of its own, and ends that by another.
    named: bool,
    /// Whom the number was for.
    of: ProgramId,
    /// The memory that it is, if it's any.
    memory: Option<Piece>,
    /// How often each program has it open.
    uses: BTreeMap<ProgramId, u32>,
    /// How many messages that name it have no answer yet. Any of them may have it open by now, and the guest needn't
    /// wait for the answer before it takes the name back.
    asked: u32,
}

/// Memory, by whose process made it and that process' own number for it.
type Piece = (ProgramId, u64);

/// Memory that a process has shared, by however many numbers.
struct Memory {
    bytes: u64,
    /// Its process still has it. It's on that program's account.
    has_maker: bool,
    /// How many entries are for it.
    numbers: u32,
}

/// How many of the numbers one program may have, with those that others still use after it's gone. A quarter
/// of all, and far more than a program shares: a compositor shares some for each window.
const MOST_OF_ONE: u32 = (END - FIRST) / STEP / 4;

#[derive(Default)]
struct Table {
    /// Of all numbers so far.
    count: u32,
    /// How many each program has now.
    of: BTreeMap<ProgramId, u32>,
    /// Numbers to use again, the one longest out of use first.
    free: VecDeque<u32>,
    known: BTreeMap<u32, Entry>,
    memory: BTreeMap<Piece, Memory>,
    /// Bytes of what each program has made and shared, and still has.
    made: BTreeMap<ProgramId, u64>,
    /// How often each program has open what others made, or itself.
    open: BTreeMap<(ProgramId, Piece), u32>,
    /// How many bytes that are. Memory counts once for a program, however often it has it open.
    opened: BTreeMap<ProgramId, u64>,
    /// Bytes of what no maker has any more.
    kept: Arc<AtomicU64>,
}

#[derive(Default)]
pub struct Shares(Mutex<Table>);

impl Shares {
    fn table(&self) -> MutexGuard<'_, Table> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A number for something that a program may be about to share. It goes to [`Self::offered`] or back.
    pub fn new_number(&self, program: ProgramId) -> Option<u32> {
        let mut table = self.table();
        if table.of.get(&program).is_some_and(|&its| its >= MOST_OF_ONE) {
            return None;
        }
        let number = table.next_number()?;
        *table.of.entry(program).or_default() += 1;
        Some(number)
    }

    /// The number wasn't needed.
    pub fn unused(&self, program: ProgramId, number: u32) {
        self.table().give_back(program, number);
    }

    /// `account` is how much memory the program has by its account. An error says what is wrong with that.
    pub fn offered(
        &self,
        program: ProgramId,
        number: u32,
        what: What,
        behind: Behind,
        named: bool,
        account: u64,
    ) -> Result<(), &'static str> {
        let mut table = self.table();
        let memory = (behind.resource != 0).then_some((program, behind.resource));
        if let Some(piece) = memory
            && let Err(why) = table.share(piece, behind.bytes, account)
        {
            table.give_back(program, number);
            return Err(why);
        }
        let uses = if named { BTreeMap::new() } else { BTreeMap::from([(program, 1)]) };
        let entry = Entry { what: Arc::new(what), named, of: program, memory, uses, asked: 0 };
        table.known.insert(number, entry);
        Ok(())
    }

    /// The program has destroyed this memory, which it made and shared. It stays for whoever has it open, or may still
    /// open it.
    pub fn unmade(&self, program: ProgramId, resource: u64) {
        self.table().unmake((program, resource));
    }

    /// How much memory the program has shared and still has, all of which has to be on its account.
    pub fn made_by(&self, program: ProgramId) -> u64 {
        self.table().made.get(&program).copied().unwrap_or(0)
    }

    /// How much of the card's memory a program has open by such numbers.
    pub fn opened_by(&self, program: ProgramId) -> u64 {
        self.table().opened.get(&program).copied().unwrap_or(0)
    }

    /// How much of the card's memory that is, for all of them.
    pub fn kept(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.table().kept)
    }

    /// Who shared what has this number, as the end of a line in the log.
    pub fn whose(&self, number: u32) -> String {
        match self.table().known.get(&number) {
            Some(entry) => format!(". Program {:#x} shared it", entry.of.0),
            None => ". Nobody shares it any more".into(),
        }
    }

    /// What this number stands for, for a message that names it. Whatever else happens, it stays until the message
    /// [was answered](Self::answered).
    pub fn asked(&self, number: u32) -> Option<Arc<What>> {
        let mut table = self.table();
        let entry = table.known.get_mut(&number)?;
        entry.asked += 1;
        Some(Arc::clone(&entry.what))
    }

    /// Such a message has its answer, or gets none any more.
    pub fn answered(&self, number: u32) {
        let mut table = self.table();
        if let Some(entry) = table.known.get_mut(&number) {
            entry.asked = entry.asked.saturating_sub(1);
        }
        table.drop_if_unused(number);
    }

    /// The program has opened it once more.
    pub fn opened(&self, program: ProgramId, number: u32) {
        let table = &mut *self.table();
        if let Some(entry) = table.known.get_mut(&number) {
            *entry.uses.entry(program).or_default() += 1;
            table.has_open(program, number);
        }
    }

    /// The program has closed it once.
    pub fn let_go(&self, program: ProgramId, number: u32) {
        let table = &mut *self.table();
        let Some(entry) = table.known.get_mut(&number) else { return };
        if let Some(count) = entry.uses.get_mut(&program) {
            *count -= 1;
            if *count == 0 {
                entry.uses.remove(&program);
            }
            table.has_closed(program, number);
        }
        table.drop_if_unused(number);
    }

    /// The guest takes back the name that it gave this.
    pub fn end_name(&self, number: u32) {
        let mut table = self.table();
        if let Some(entry) = table.known.get_mut(&number) {
            entry.named = false;
        }
        table.drop_if_unused(number);
    }

    /// Ends all names, or those of what one program made: nobody will take them back.
    pub fn end_names(&self, of: Option<ProgramId>) {
        let mut table = self.table();
        let mut numbers = Vec::new();
        for (&number, entry) in &mut table.known {
            if of.is_none_or(|of| entry.of == of) {
                entry.named = false;
                numbers.push(number);
            }
        }
        numbers.into_iter().for_each(|number| table.drop_if_unused(number));
    }

    /// The program is gone, and with it all that it had open. Names stay: the guest ends them itself.
    pub fn gone(&self, program: ProgramId) {
        let mut table = self.table();
        let its: Vec<Piece> =
            table.memory.range((program, 0)..=(program, u64::MAX)).map(|(&piece, _)| piece).collect();
        its.into_iter().for_each(|piece| table.unmake(piece));
        table.made.remove(&program);
        table.opened.remove(&program);
        table.open.retain(|&(of, _), _| of != program);
        let its = |entry: &mut Entry| entry.uses.remove(&program).is_some();
        let touched = table.known.iter_mut().filter_map(|(&number, entry)| its(entry).then_some(number));
        let touched: Vec<u32> = touched.collect();
        touched.into_iter().for_each(|number| table.drop_if_unused(number));
    }

    /// The guest has started anew, and no program of the last one is left.
    pub fn clear(&self) {
        let mut table = self.table();
        let known = std::mem::take(&mut table.known);
        for (number, entry) in known {
            table.give_back(entry.of, number);
        }
        table.memory.clear();
        table.made.clear();
        table.kept.store(0, Ordering::Relaxed);
        table.open.clear();
        table.opened.clear();
    }

    pub fn count(&self) -> usize {
        self.table().known.len()
    }
}

impl Table {
    fn drop_if_unused(&mut self, number: u32) {
        let is_unused = |entry: &Entry| !entry.named && entry.uses.is_empty() && entry.asked == 0;
        if self.known.get(&number).is_some_and(is_unused)
            && let Some(gone) = self.known.remove(&number)
        {
            if let Some(piece) = gone.memory
                && let Some(memory) = self.memory.get_mut(&piece)
            {
                memory.numbers -= 1;
                if memory.numbers == 0 && !memory.has_maker {
                    self.kept.fetch_sub(memory.bytes, Ordering::Relaxed);
                    self.memory.remove(&piece);
                }
            }
            self.give_back(gone.of, number);
        }
    }

    /// The memory behind a number, if it's any, and how much it is.
    fn behind(&self, number: u32) -> Option<(Piece, u64)> {
        let piece = self.known.get(&number)?.memory?;
        Some((piece, self.memory.get(&piece)?.bytes))
    }

    fn has_open(&mut self, program: ProgramId, number: u32) {
        let Some((piece, bytes)) = self.behind(number) else { return };
        let count = self.open.entry((program, piece)).or_default();
        *count += 1;
        if *count == 1 {
            let its = self.opened.entry(program).or_default();
            *its = its.saturating_add(bytes);
        }
    }

    fn has_closed(&mut self, program: ProgramId, number: u32) {
        let Some((piece, bytes)) = self.behind(number) else { return };
        let Some(count) = self.open.get_mut(&(program, piece)) else { return };
        *count -= 1;
        if *count == 0 {
            self.open.remove(&(program, piece));
            if let Some(its) = self.opened.get_mut(&program) {
                *its = its.saturating_sub(bytes);
            }
        }
    }

    /// Counts one more number for this memory.
    fn share(&mut self, piece: Piece, bytes: u64, account: u64) -> Result<(), &'static str> {
        match self.memory.entry(piece) {
            btree_map::Entry::Occupied(known) => {
                let known = known.into_mut();
                if known.bytes != bytes || !known.has_maker {
                    return Err("it shares memory again, and that is not what it was");
                }
                known.numbers += 1;
            }
            btree_map::Entry::Vacant(new) => {
                let made = self.made.entry(piece.0).or_default();
                let all = made.checked_add(bytes).filter(|&all| all <= account);
                *made = all.ok_or("it shares more memory than it has")?;
                new.insert(Memory { bytes, has_maker: true, numbers: 1 });
            }
        }
        Ok(())
    }

    fn next_number(&mut self) -> Option<u32> {
        if self.count < (END - FIRST) / STEP {
            self.count += 1;
            return Some(FIRST + (self.count - 1) * STEP);
        }
        self.free.pop_front()
    }

    fn give_back(&mut self, program: ProgramId, number: u32) {
        if let Some(its) = self.of.get_mut(&program) {
            *its -= 1;
            if *its == 0 {
                self.of.remove(&program);
            }
        }
        self.free.push_back(number);
    }

    /// Its process doesn't have this memory any more.
    fn unmake(&mut self, piece: Piece) {
        let Some(memory) = self.memory.get_mut(&piece).filter(|memory| memory.has_maker) else { return };
        memory.has_maker = false;
        if let Some(made) = self.made.get_mut(&piece.0) {
            *made -= memory.bytes;
        }
        if memory.numbers == 0 {
            self.memory.remove(&piece);
        } else {
            self.kept.fetch_add(memory.bytes, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
impl What {
    /// Something, for the tests that only count.
    pub fn anything() -> Self {
        let (pipe, _) = std::io::pipe().unwrap();
        Self { handle: pipe.into(), kind: SharedKind::Resource }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: ProgramId = ProgramId(0x100);
    const TWO: ProgramId = ProgramId(0x140);
    const LOTS: u64 = 1 << 30;

    fn share(shares: &Shares, resource: u64, bytes: u64, account: u64) -> Result<u32, &'static str> {
        let number = shares.new_number(ONE).unwrap();
        let behind = Behind { resource, bytes };
        shares.offered(ONE, number, What::anything(), behind, true, account).map(|()| number)
    }

    fn kept(shares: &Shares) -> u64 {
        shares.kept().load(Ordering::Relaxed)
    }

    #[test]
    fn memory_with_two_numbers_is_there_once() {
        let shares = Shares::default();
        let numbers = [0; 2].map(|_| share(&shares, 7, 5, 9).unwrap());
        assert_eq!((shares.made_by(ONE), kept(&shares)), (5, 0));
        shares.unmade(ONE, 7);
        shares.unmade(ONE, 7);
        assert_eq!((shares.made_by(ONE), kept(&shares)), (0, 5));
        shares.end_name(numbers[0]);
        assert_eq!(kept(&shares), 5);
        shares.end_name(numbers[1]);
        assert_eq!((kept(&shares), shares.count()), (0, 0));

        // All its numbers are gone, and its maker still has it.
        let number = share(&shares, 8, 5, 9).unwrap();
        shares.end_name(number);
        assert_eq!((shares.made_by(ONE), kept(&shares)), (5, 0));
        let number = share(&shares, 8, 5, 9).unwrap();
        shares.gone(ONE);
        assert_eq!((shares.made_by(ONE), kept(&shares)), (0, 5));
        shares.end_name(number);
        assert_eq!(kept(&shares), 0);
    }

    #[test]
    fn the_log_says_who_shared_something_as_long_as_its_there() {
        let shares = Shares::default();
        let number = share(&shares, 7, 5, 9).unwrap();
        assert_eq!(shares.whose(number), ". Program 0x100 shared it");
        shares.gone(ONE);
        assert_eq!(shares.whose(number), ". Program 0x100 shared it", "others may still open it");
        shares.end_name(number);
        assert_eq!(shares.whose(number), ". Nobody shares it any more");
    }

    #[test]
    fn a_process_shares_only_what_is_on_its_account() {
        let shares = Shares::default();
        share(&shares, 1, 5, 9).unwrap();
        assert_eq!(share(&shares, 2, 5, 9), Err("it shares more memory than it has"));
        assert!(share(&shares, 2, u64::MAX, u64::MAX).is_err());
        share(&shares, 2, 4, 9).unwrap();
        assert!(share(&shares, 2, 3, LOTS).is_err(), "it had 4");
        shares.unmade(ONE, 2);
        assert!(share(&shares, 2, 4, LOTS).is_err(), "it's gone");
        assert_eq!((shares.made_by(ONE), kept(&shares), shares.count()), (5, 4, 2));
        // The numbers of those that were refused can be used again.
        assert_eq!(shares.table().of[&ONE], 2);
    }

    /// As Windows counts it, once for each process.
    #[test]
    fn memory_that_is_open_twice_counts_once() {
        let shares = Shares::default();
        let numbers = [7, 7, 8].map(|resource| share(&shares, resource, 5, 10).unwrap());
        for number in [numbers[0], numbers[0], numbers[1]] {
            shares.opened(TWO, number);
        }
        assert_eq!(shares.opened_by(TWO), 5);
        shares.opened(TWO, numbers[2]);
        shares.opened(ONE, numbers[2]);
        assert_eq!([ONE, TWO].map(|program| shares.opened_by(program)), [5, 10]);
        shares.let_go(TWO, numbers[0]);
        shares.let_go(TWO, numbers[1]);
        assert_eq!(shares.opened_by(TWO), 10, "it has the first open once more");
        shares.let_go(TWO, numbers[0]);
        assert_eq!(shares.opened_by(TWO), 5);
        shares.gone(TWO);
        shares.gone(ONE);
        assert_eq!([ONE, TWO].map(|program| shares.opened_by(program)), [0, 0]);
        assert!(shares.table().open.is_empty());
    }

    #[test]
    fn what_a_message_names_stays_until_it_is_answered() {
        let shares = Shares::default();
        let number = share(&shares, 1, 5, 5).unwrap();
        assert!(shares.asked(number).is_some() && shares.asked(number).is_some());
        shares.end_name(number);
        shares.gone(ONE);
        assert_eq!((shares.count(), kept(&shares)), (1, 5));
        // One has opened it, and the other couldn't.
        shares.opened(TWO, number);
        shares.answered(number);
        assert_eq!((shares.count(), kept(&shares), shares.opened_by(TWO)), (1, 5, 5));
        shares.let_go(TWO, number);
        assert_eq!((shares.count(), kept(&shares), shares.opened_by(TWO)), (1, 5, 0));
        shares.answered(number);
        assert_eq!((shares.count(), kept(&shares)), (0, 0));
        assert!(shares.asked(number).is_none());
        shares.answered(number);
    }
}
