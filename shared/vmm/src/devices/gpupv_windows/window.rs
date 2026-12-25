// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The part of the guest's address space where it finds memory of its programs' processes.
//!
//! A process may go while its program in the guest still uses that memory. Then the place stays the program's, and
//! nobody else's memory comes there until the guest has given it up. A processor that gets to it finds memory with zeros.
//! So the guest's instruction works as on any memory, whichever it is.

use std::any::Any;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::os::windows::io::BorrowedHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use guesthouse_gpupv::ProgramId;
use guesthouse_gpupv::handles::this_process;
use guesthouse_gpupv::starter::LAST_WORD;

use super::block::{self, Block};
use super::log::Log;
use crate::error::VmmError;
use crate::hypervisor::whp::{WhpForeignMemory, WhpReservation};

const PAGE: u64 = 4 << 10;
/// The processor uses larger pages of its own where both addresses allow it.
const BLOCK: u64 = 64 << 10;
const LARGE: u64 = 2 << 20;
/// Pieces shown at a time, of all programs. When the guest loses the card they are all taken out before the programs
/// end, and there is only [`LAST_WORD`] for that. Windows took 43 us for one on the PC where it was measured, by
/// `many_pieces_are_taken_out`.
///
/// This is the most that is sure to be out by then, and has room for far more than a desktop. Windows with a dozen
/// programs, some of them drawing in 3D, had fewer than 512. An allocation is one piece however large it is, so it's
/// more programs that take more, and not a larger screen: 256 programs, which is as many as can run, may have 128 each.
pub(crate) const MOST_SHOWN: usize = 1 << 15;
/// One program may have half of them, so that there's as much for the others whatever it does.
pub(super) const MOST_OF_ONE: usize = MOST_SHOWN / 2;
/// What one may take, so that a slower PC is through in time too.
const FOR_EACH: Duration = Duration::from_micros(100);
/// The VMM hears that the card is lost by its next look, and the answer to that takes a moment.
const UNTIL_HEARD: Duration = Duration::from_secs(1);
const _: () = assert!(
    MOST_SHOWN as u128 * FOR_EACH.as_micros() + UNTIL_HEARD.as_micros() < LAST_WORD.as_micros(),
    "the starter ends the programs before all is out of the guest"
);
/// From so many on the log says how many there are, and again each time there are twice as many.
const FIRST_TOLD: usize = 64;

/// A page that a processor can't use counts as gone after so many tries, and not before so long.
const TRIES: u32 = 6;
const UNTIL_GONE: Duration = Duration::from_millis(125);
/// If nobody was at it for so long, it has got better.
const FORGOTTEN: Duration = Duration::from_secs(1);
/// Such pages that are remembered at a time.
const MOST_UNUSABLE: usize = 1024;

/// A part of the guest's addresses that nothing else gets until this is dropped.
pub type Kept = Box<dyn Any + Send + Sync>;

/// Puts memory of other processes in the guest.
pub trait Mapper: Send + Sync {
    /// [`VmmError::Exists`] if something else has any of it.
    fn keep(&self, at: u64, bytes: u64) -> Result<Kept, VmmError>;

    fn map(
        &self,
        process: BorrowedHandle<'_>,
        address: u64,
        at: u64,
        bytes: u64,
        writable: bool,
    ) -> Result<(), VmmError>;

    fn unmap(&self, at: u64, bytes: u64) -> Result<(), VmmError>;
}

impl Mapper for WhpForeignMemory {
    fn keep(&self, at: u64, bytes: u64) -> Result<Kept, VmmError> {
        Ok(Box::new(WhpReservation::new(Arc::clone(self.partition()), at, bytes)?))
    }

    fn map(
        &self,
        process: BorrowedHandle<'_>,
        address: u64,
        at: u64,
        bytes: u64,
        writable: bool,
    ) -> Result<(), VmmError> {
        Self::map(self, process, address, at, bytes, writable)
    }

    fn unmap(&self, at: u64, bytes: u64) -> Result<(), VmmError> {
        Self::unmap(self, at, bytes)
    }
}

struct Piece {
    program: ProgramId,
    bytes: u64,
    /// The process' memory is gone from here. These are the places where the program's block is now, and how long each is.
    lost: Option<BTreeMap<u64, u64>>,
}

/// It's one page's and not one processor's: threads that take turns on a processor would begin anew each time.
struct Unusable {
    first: Instant,
    last: Instant,
    tries: u32,
}

#[derive(Default)]
struct Rooms {
    /// Where the guest has made room, and how much. Nothing else of the VMM's comes there meanwhile.
    place: Option<(u64, u64, Kept)>,
    /// The kernel that made it is gone. The room goes too, once nothing is shown there.
    is_left: bool,
    /// The guest has lost the card, and is shown nothing more.
    is_closed: bool,
    /// Free runs, by where they start. No two touch.
    free: BTreeMap<u64, u64>,
    /// All that has a place, by where it is.
    shown: BTreeMap<u64, Piece>,
    /// How many of those each program has.
    each: BTreeMap<ProgramId, usize>,
    /// How many there were in all when the log last told of it.
    told: usize,
    /// It was said that no more can be shown. Once is enough.
    said_full: bool,
    blocks: BTreeMap<ProgramId, Block>,
    /// Pages of what is shown that processors can't use, by where they are.
    unusable: BTreeMap<u64, Unusable>,
}

impl Rooms {
    fn is_at(&self, at: (u64, u64)) -> bool {
        self.place.as_ref().is_some_and(|&(start, bytes, _)| (start, bytes) == at)
    }

    /// Others may have the place from here on, as the next kernel's screen. Not before all is out of it: what is mapped
    /// there would be replaced without a word.
    fn give_up_place(&mut self) {
        if self.shown.is_empty() {
            self.free.clear();
            self.place = None;
        }
    }
}

/// It's locked while something is mapped, so that no two mappings can get the same place.
pub struct Window {
    mapper: Arc<dyn Mapper>,
    /// What the VMM keeps free of all else.
    bounds: Range<u64>,
    rooms: Mutex<Rooms>,
    /// Bytes that count for the guest, though they are on no program's account.
    kept: Arc<AtomicU64>,
    log: Arc<Log>,
}

impl Window {
    pub fn new(mapper: Arc<dyn Mapper>, bounds: Range<u64>, kept: Arc<AtomicU64>, log: Arc<Log>) -> Self {
        Self { mapper, bounds, rooms: Mutex::default(), kept, log }
    }

    fn rooms(&self) -> MutexGuard<'_, Rooms> {
        self.rooms.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The guest says where in the bounds it has made room. It does so before it shows anything. Its next kernel may
    /// say the same again while programs of the last one are still on their way out, and nothing changes then.
    ///
    /// It may also name a place where it has its screen's memory. Then it's shown nothing, and that is all.
    pub fn place(&self, start: u64, bytes: u64) -> bool {
        let fits = start.is_multiple_of(PAGE)
            && bytes.is_multiple_of(PAGE)
            && bytes != 0
            && start >= self.bounds.start
            && start.checked_add(bytes).is_some_and(|end| end <= self.bounds.end);
        let mut rooms = self.rooms();
        if !fits {
            return false;
        }
        if !rooms.is_at((start, bytes)) {
            // The new one may lie over a part of the last.
            rooms.give_up_place();
            if rooms.place.is_some() {
                return false;
            }
            match self.mapper.keep(start, bytes) {
                Ok(kept) => rooms.place = Some((start, bytes, kept)),
                Err(e) => {
                    let place = format_args!("{bytes:#x} bytes at {start:#x} can't be kept for it: {e}");
                    self.log.say_of_all(place);
                    return false;
                }
            }
            rooms.free = BTreeMap::from([(start, bytes)]);
        }
        rooms.is_left = false;
        true
    }

    /// Shows the guest memory of this program's process, and says where. The process says what it is, so it's
    /// checked here: a mistake in it must not end up in another program's memory.
    pub fn show(
        &self,
        program: ProgramId,
        process: BorrowedHandle<'_>,
        (address, bytes): (u64, u64),
        writable: bool,
    ) -> Option<u64> {
        if address == 0 || bytes == 0 || !address.is_multiple_of(PAGE) || !bytes.is_multiple_of(PAGE) {
            return None;
        }
        address.checked_add(bytes)?;
        let align = match bytes {
            LARGE.. => LARGE,
            BLOCK.. => BLOCK,
            _ => PAGE,
        };
        // On the same place in a large page as in the process, or the processor can't use one.
        let offset = address % align;
        let mut rooms = self.rooms();
        if rooms.is_closed {
            return None;
        }
        let (all, its) = (rooms.shown.len(), rooms.each.get(&program).copied().unwrap_or(0));
        if all >= MOST_SHOWN || its >= MOST_OF_ONE {
            if !std::mem::replace(&mut rooms.said_full, true) {
                self.log.say(
                    program,
                    format_args!(
                        "no more of its memory can be shown: {its} pieces are, and {all} of all programs"
                    ),
                );
            }
            return None;
        }
        let (start, room, at) = rooms.free.iter().find_map(|(&start, &room)| {
            let at = start - start % align + offset;
            let at = if at < start { at + align } else { at };
            (at.checked_add(bytes)? <= start + room).then_some((start, room, at))
        })?;
        if let Err(e) = self.mapper.map(process, address, at, bytes, writable) {
            self.log.say(program, format_args!("the guest can't be shown {bytes:#x} bytes of it: {e}"));
            return None;
        }
        rooms.free.remove(&start);
        if at > start {
            rooms.free.insert(start, at - start);
        }
        if at + bytes < start + room {
            rooms.free.insert(at + bytes, start + room - at - bytes);
        }
        rooms.shown.insert(at, Piece { program, bytes, lost: None });
        *rooms.each.entry(program).or_default() += 1;
        let count = rooms.shown.len();
        if count >= FIRST_TOLD.max(2 * rooms.told) {
            rooms.told = count;
            self.log.say_of_all(format_args!("{count} pieces of memory are shown to it at a time"));
        }
        Some(at)
    }

    /// Whether the guest can't reach it any more, if it was this program's at all.
    pub fn hide(&self, program: ProgramId, at: u64) -> bool {
        let mut rooms = self.rooms();
        match rooms.shown.get(&at) {
            Some(piece) if piece.program == program => {
                let taken = self.take_out(&mut rooms, at);
                taken.inspect_err(|e| self.say_left(program, 1, e)).is_ok()
            }
            _ => true,
        }
    }

    /// Hides all that is left of a program, whose places the guest has given up. Says whether that worked.
    pub fn hide_all_of(&self, program: ProgramId) -> bool {
        let left = self.hide_those(&mut self.rooms(), |piece| piece.program == program);
        left.inspect(|(count, why)| self.say_left(program, *count, why)).is_none()
    }

    /// The program's process is about to go, and takes its memory with it. Says whether the guest can't reach that any
    /// more. The program in the guest may still use the places.
    pub fn lose(&self, program: ProgramId) -> bool {
        let left = self.lose_those(&mut self.rooms(), |piece| piece.program == program);
        left.inspect(|(count, why)| self.say_left(program, *count, why)).is_none()
    }

    /// The same for all programs, and from now on the guest is shown nothing more. What is left stays known, and this may
    /// be tried again.
    pub fn close(&self) -> bool {
        let mut rooms = self.rooms();
        rooms.is_closed = true;
        let left = self.lose_those(&mut rooms, |_| true);
        left.inspect(|(count, why)| self.say_all_left(*count, why)).is_none()
    }

    /// The guest's kernel is gone, and with it whoever used places that lost their memory. Says whether nothing is left
    /// there. The room that it made goes with the last piece, now or later.
    pub fn give_up_lost(&self) -> bool {
        let mut rooms = self.rooms();
        rooms.is_left = true;
        let left = self.hide_those(&mut rooms, |piece| piece.lost.is_some());
        rooms.give_up_place();
        left.inspect(|(count, why)| self.say_all_left(*count, why)).is_none()
    }

    /// A processor of the guest got to where nothing is. Says whether something is there now, and it may try again.
    pub fn fill_in(&self, at: u64) -> bool {
        // Most of what a processor stops at are devices. They needn't wait here.
        if !self.bounds.contains(&at) {
            return false;
        }
        self.fill(&mut self.rooms(), at)
    }

    /// A processor of the guest can't go on at a place, and the VMM can't do for it what it's at. If the program's
    /// memory should still be there, Windows may be moving it, or its process may be ending. So it tries again. After a
    /// few tries at the same page all of that piece counts as lost. The same becomes of memory that the guest may only
    /// read, if its program keeps writing there.
    ///
    /// Plain moves don't come here, as the VMM can do them itself: they find ones there, and what they write is dropped.
    ///
    /// Says how long the processor waits before it tries again, or `None` if that's no use.
    pub fn replace(&self, at: u64, now: Instant) -> Option<Duration> {
        if !self.bounds.contains(&at) {
            return None;
        }
        let mut rooms = self.rooms();
        let Rooms { shown, unusable, .. } = &mut *rooms;
        let (&start, piece) = shown.range_mut(..=at).next_back()?;
        if at >= start + piece.bytes {
            return None;
        }
        if piece.lost.is_none() {
            if let Some(wait) = tried_again(unusable, at - at % PAGE, now) {
                return Some(wait);
            }
            let program = piece.program;
            if let Err(e) = self.mapper.unmap(start, piece.bytes) {
                self.say_left(program, 1, &e);
                return None;
            }
            forget(unusable, start, piece.bytes);
            piece.lost = Some(BTreeMap::new());
            self.log.say(
                program,
                format_args!("the guest can't use its memory at {start:#x}, and finds zeros there now"),
            );
        }
        self.fill(&mut rooms, at).then_some(Duration::ZERO)
    }

    fn fill(&self, rooms: &mut Rooms, at: u64) -> bool {
        let Rooms { shown, blocks, .. } = rooms;
        let Some((&start, piece)) = shown.range_mut(..=at).next_back() else { return false };
        let (program, end) = (piece.program, start + piece.bytes);
        let Some(filled) = piece.lost.as_mut().filter(|_| at < end) else { return false };
        let from = start.max(at - at % block::BLOCK);
        // Another processor was here first.
        if filled.contains_key(&from) {
            return true;
        }
        let bytes = end.min(at - at % block::BLOCK + block::BLOCK) - from;
        let mut put = || {
            let block = match blocks.entry(program) {
                Entry::Occupied(block) => block.into_mut(),
                Entry::Vacant(place) => {
                    let block = Block::new().map_err(|e| e.to_string())?;
                    self.kept.fetch_add(block::BLOCK, Ordering::Relaxed);
                    place.insert(block)
                }
            };
            let address = block.address() + from % block::BLOCK;
            self.mapper.map(this_process(), address, from, bytes, true).map_err(|e| e.to_string())
        };
        match put() {
            Ok(()) => {
                filled.insert(from, bytes);
                true
            }
            Err(e) => {
                self.log.say(program, format_args!("nothing can be put where its memory was: {e}"));
                false
            }
        }
    }

    /// How many of these are left, and why the last of them is.
    fn hide_those(&self, rooms: &mut Rooms, which: impl Fn(&Piece) -> bool) -> Option<(usize, VmmError)> {
        let all = those(rooms, which);
        let left = tried(all, |at| self.take_out(rooms, at));
        if !rooms.blocks.is_empty() {
            let have_places: BTreeSet<_> = rooms.shown.values().map(|piece| piece.program).collect();
            let before = rooms.blocks.len();
            rooms.blocks.retain(|program, _| have_places.contains(program));
            let gone = (before - rooms.blocks.len()) as u64;
            self.kept.fetch_sub(gone * block::BLOCK, Ordering::Relaxed);
        }
        left
    }

    fn lose_those(&self, rooms: &mut Rooms, which: impl Fn(&Piece) -> bool) -> Option<(usize, VmmError)> {
        let all = those(rooms, |piece| piece.lost.is_none() && which(piece));
        tried(all, |at| {
            let Some(piece) = rooms.shown.get_mut(&at) else { return Ok(()) };
            self.mapper.unmap(at, piece.bytes)?;
            forget(&mut rooms.unusable, at, piece.bytes);
            piece.lost = Some(BTreeMap::new());
            Ok(())
        })
    }

    fn say_all_left(&self, count: usize, why: &VmmError) {
        self.log.say_of_all(format_args!("{count} pieces of memory can't be taken from it: {why}"));
    }

    fn say_left(&self, program: ProgramId, count: usize, why: &VmmError) {
        self.log.say(program, format_args!("{count} pieces of it can't be taken from the guest: {why}"));
    }

    fn take_out(&self, rooms: &mut Rooms, at: u64) -> Result<(), VmmError> {
        let Some(piece) = rooms.shown.get_mut(&at) else { return Ok(()) };
        let (program, bytes) = (piece.program, piece.bytes);
        // If that fails it stays known, and its room taken: something may still be there.
        match &mut piece.lost {
            None => self.mapper.unmap(at, bytes)?,
            Some(filled) => {
                while let Some((&from, &bytes)) = filled.first_key_value() {
                    self.mapper.unmap(from, bytes)?;
                    filled.remove(&from);
                }
            }
        }
        rooms.shown.remove(&at);
        let its = rooms.each.entry(program).or_default();
        *its = its.saturating_sub(1);
        if *its == 0 {
            rooms.each.remove(&program);
        }
        forget(&mut rooms.unusable, at, bytes);
        let (mut start, mut room) = (at, bytes);
        if let Some(after) = rooms.free.remove(&(at + bytes)) {
            room += after;
        }
        if let Some((&before, &its_room)) = rooms.free.range(..at).next_back()
            && before + its_room == at
        {
            rooms.free.remove(&before);
            start = before;
            room += its_room;
        }
        rooms.free.insert(start, room);
        if rooms.is_left {
            rooms.give_up_place();
        }
        Ok(())
    }

    /// How many pieces of the processes' memory the guest sees, and how many have lost that and keep their place.
    #[cfg(test)]
    pub fn shown(&self) -> (usize, usize) {
        let rooms = self.rooms();
        let lost = rooms.shown.values().filter(|piece| piece.lost.is_some()).count();
        (rooms.shown.len() - lost, lost)
    }
}

/// How long until a processor tries this page again. `None` once that has been enough.
fn tried_again(unusable: &mut BTreeMap<u64, Unusable>, page: u64, now: Instant) -> Option<Duration> {
    let is_old = |one: &Unusable| now.saturating_duration_since(one.last) >= FORGOTTEN;
    if unusable.get(&page).is_none_or(is_old) {
        unusable.retain(|_, one| !is_old(one));
        if unusable.len() >= MOST_UNUSABLE {
            return Some(UNTIL_GONE);
        }
        unusable.insert(page, Unusable { first: now, last: now, tries: 0 });
    }
    let one = unusable.get_mut(&page)?;
    if one.tries >= TRIES && now.saturating_duration_since(one.first) >= UNTIL_GONE {
        return None;
    }
    one.last = now;
    one.tries += 1;
    Some(Duration::from_millis(1 << one.tries.min(TRIES)))
}

/// Something else is there now, or nothing.
fn forget(unusable: &mut BTreeMap<u64, Unusable>, at: u64, bytes: u64) {
    while let Some((&page, _)) = unusable.range(at..at + bytes).next() {
        unusable.remove(&page);
    }
}

/// Where these are.
fn those(rooms: &Rooms, which: impl Fn(&Piece) -> bool) -> Vec<u64> {
    rooms.shown.iter().filter(|(_, piece)| which(piece)).map(|(&at, _)| at).collect()
}

/// Does it for each, whatever became of the one before. There is one line in the log for them all, as there may be very
/// many, and it's tried again and again.
fn tried(all: Vec<u64>, mut one: impl FnMut(u64) -> Result<(), VmmError>) -> Option<(usize, VmmError)> {
    let refused = all.into_iter().filter_map(|at| one(at).err());
    refused.fold(None, |left, why| Some((left.map_or(1, |(count, _)| count + 1), why)))
}

impl Drop for Rooms {
    fn drop(&mut self) {
        // A block that is still shown to the guest is kept, so that its memory is used for nothing else.
        let filled = |piece: &Piece| piece.lost.as_ref().is_some_and(|filled| !filled.is_empty());
        if self.shown.values().any(filled) {
            std::mem::take(&mut self.blocks).into_values().for_each(std::mem::forget);
        }
    }
}
