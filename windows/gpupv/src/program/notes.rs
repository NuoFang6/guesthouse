//! What the log says of the surfaces that go from one program to another, like a window's pictures: how each lies in
//! memory, whether every program works with the same data for it, and what becomes of its addresses on the card. Of the
//! drivers' data only the word on a mapping is in there, which is a few flags, and no address.

use std::collections::BTreeSet;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};

use guesthouse_messages::allocation::UpdateAllocationProperty;

use super::Session;
use super::allocations::LARGE_PAGE;
use crate::driver::Locked;
use crate::objects::{Objects, lock};
use crate::picture::{described, layout_in_words};
use crate::{ProgramId, SURFACE_NOTE};

/// The least that both sides of a shared surface have for it to be noted. Programs share many small ones.
const LEAST_SIDE: u32 = 256;
/// How many lines one program may have for this.
const MOST_LINES: u32 = 200;
/// How many different things are told that aren't about one surface.
const MOST_ONCE: usize = 32;
/// How many surfaces of a program are followed at a time. Each change of an address looks through all of them.
const MOST_LIVING: usize = 64;
/// How many places of one surface are kept to know it by when they are taken back.
const MOST_PLACES: usize = 16;

/// Writes a program's notes, as long as there may be more.
pub(super) struct Pen {
    program: ProgramId,
    lines: AtomicU32,
    surfaces: AtomicU32,
    /// Those that are still there. They are few, so that a change of any address looks through these only.
    living: Mutex<Vec<Weak<Mutex<Story>>>>,
    /// What [`Pen::once`] has written.
    told: Mutex<BTreeSet<String>>,
    #[cfg(test)]
    pub said: Mutex<Vec<String>>,
}

impl Pen {
    pub fn new(program: ProgramId) -> Self {
        Self {
            program,
            lines: AtomicU32::new(0),
            surfaces: AtomicU32::new(0),
            living: Mutex::default(),
            told: Mutex::default(),
            #[cfg(test)]
            said: Default::default(),
        }
    }

    fn write(&self, what: fmt::Arguments<'_>) {
        let before = self.lines.fetch_add(1, Ordering::Relaxed);
        // A surface may go when nobody reads the log any more, and that's no reason to panic.
        let mut log = std::io::stderr();
        if before < MOST_LINES {
            let _ = writeln!(log, "{SURFACE_NOTE}{what}");
            #[cfg(test)]
            lock(&self.said).push(what.to_string());
        } else if before == MOST_LINES {
            let _ = writeln!(log, "{SURFACE_NOTE}program {:#x} has no lines left for this", self.program.0);
        }
    }

    /// For what a program does over and over, and what isn't about one surface.
    pub fn once(&self, what: String) {
        let mut told = lock(&self.told);
        if told.len() < MOST_ONCE && !told.contains(&what) {
            self.write(format_args!("{what}"));
            told.insert(what);
        }
    }

    fn living(&self) -> Vec<Arc<Mutex<Story>>> {
        let mut living = lock(&self.living);
        living.retain(|one| one.strong_count() > 0);
        living.iter().filter_map(Weak::upgrade).collect()
    }

    pub fn note_unmapped(&self, base: u64, bytes: u64) {
        for one in self.living() {
            lock(&one).unmap(base, bytes, "were taken back");
        }
    }

    /// The card's own list of addresses is copied from one place to another.
    pub fn note_copied(&self, from: u64, to: u64, bytes: u64) {
        for one in self.living() {
            let one = &mut *lock(&one);
            if one.is_at(from, bytes) && one.copied.is_noted() {
                let (number, times) = (one.number, one.copied.0);
                self.write(format_args!("surface {number}: its addresses were copied, time {times}"));
            }
            one.unmap(to, bytes, "lead to something else");
        }
    }
}

/// Something that happens to a surface again and again.
#[derive(Default)]
struct Count(u64);

impl Count {
    /// Whether this time is noted: the first two are, and then each that is ten times as many.
    fn is_noted(&mut self) -> bool {
        self.0 += 1;
        self.0 <= 2 || self.0.checked_ilog10().is_some_and(|zeroes| 10u64.pow(zeroes) == self.0)
    }
}

/// A surface that is noted, for as long as its allocation is there.
pub struct Noted(Arc<Mutex<Story>>);

impl Noted {
    fn new(pen: &Arc<Pen>) -> Option<Self> {
        let mut living = lock(&pen.living);
        living.retain(|one| one.strong_count() > 0);
        if living.len() >= MOST_LIVING {
            drop(living);
            pen.once(format!("no more surfaces are followed while there are {MOST_LIVING}"));
            return None;
        }
        let story = Arc::new(Mutex::new(Story::new(pen)));
        living.push(Arc::downgrade(&story));
        Some(Self(story))
    }

    pub(super) fn made_resident(&self, is_done: bool) {
        lock(&self.0).made_resident(is_done);
    }

    pub(super) fn evicted(&self) {
        lock(&self.0).evicted();
    }

    pub(super) fn wished(&self, wish: String) {
        lock(&self.0).wished(wish);
    }
}

/// The flags of an allocation: its resource's and its own, as the guest had them and as Windows got them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Flags {
    pub asked: [u32; 2],
    pub passed: [u32; 2],
}

impl Flags {
    pub fn are_all_passed(self) -> bool {
        self.left_out() == [0; 2]
    }

    fn left_out(self) -> [u32; 2] {
        [0, 1].map(|at| self.asked[at] & !self.passed[at])
    }
}

impl fmt::Display for Flags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ([resource, own], [without, without_own]) = (self.asked, self.left_out());
        let [passed, own_passed] = self.passed;
        write!(
            f,
            "flags {resource:#x} for its resource and {own:#x} of its own, of which Windows got {passed:#x} and \
             {own_passed:#x}, so without {without:#x} and {without_own:#x}"
        )
    }
}

/// Where the guest's driver wants an allocation to be. Windows isn't asked, and the guest hears that it's done.
pub(super) fn wish_in_words(ask: &UpdateAllocationProperty) -> String {
    format!(
        "asked to be elsewhere, which is answered as done and not passed on: properties {:#x}, segments {:#x}, \
         rather {:#x}, flags {:#x}",
        ask.property_mask, ask.supported_segments, ask.segment_preference, ask.flags
    )
}

/// Addresses that lead to an allocation from now on.
pub(super) struct Mapped<'a> {
    pub address: u64,
    pub first_page: u64,
    pub bytes: u64,
    /// Who chose the address.
    pub who: &'a str,
    /// What may be done there, and the driver's own word on it. A change of addresses needn't say it.
    pub protection: Option<(u64, u64)>,
}

/// What became of a surface. It says in the end how often each thing happened, however it goes.
struct Story {
    number: u32,
    pen: Arc<Pen>,
    /// Where the card finds it, as address and length.
    places: Vec<(u64, u64)>,
    mapped: Count,
    unmapped: Count,
    copied: Count,
    resident: Count,
    evicted: Count,
    wishes: Count,
    /// The last of each, as another one is noted however many there were.
    protection: Option<(u64, u64)>,
    wish: String,
}

impl Story {
    fn new(pen: &Arc<Pen>) -> Self {
        Self {
            number: pen.surfaces.fetch_add(1, Ordering::Relaxed) + 1,
            pen: Arc::clone(pen),
            places: Vec::new(),
            mapped: Count::default(),
            unmapped: Count::default(),
            copied: Count::default(),
            resident: Count::default(),
            evicted: Count::default(),
            wishes: Count::default(),
            protection: None,
            wish: String::new(),
        }
    }

    fn is_at(&self, base: u64, bytes: u64) -> bool {
        self.places
            .iter()
            .any(|&(at, long)| at < base.saturating_add(bytes) && base < at.saturating_add(long))
    }

    fn map(&mut self, new: &Mapped<'_>) {
        const MIB: u64 = 1 << 20;
        let &Mapped { address, first_page, bytes, who, protection } = new;
        let is_known = self.places.contains(&(address, bytes));
        if !is_known && self.places.len() < MOST_PLACES {
            self.places.push((address, bytes));
        }
        let is_other = std::mem::replace(&mut self.protection, protection) != protection;
        if self.mapped.is_noted() | is_other {
            let protection = protection.map_or_else(
                || "no protection said".into(),
                |(protection, of_driver)| format!("protection {protection:#x}, the driver's {of_driver:#x}"),
            );
            self.pen.write(format_args!(
                "surface {}: mapped, time {}, {:#x} past 64 KiB, where {who} chose{}: {bytes:#x} bytes from page \
                 {first_page:#x}, {:#x} past 256 KiB, {:#x} past 2 MiB, {protection}",
                self.number,
                self.mapped.0,
                address % LARGE_PAGE,
                if is_known { ", at the same address as before" } else { "" },
                address % (MIB / 4),
                address % (2 * MIB),
            ));
        }
    }

    fn unmap(&mut self, base: u64, bytes: u64, how: &str) {
        if !self.is_at(base, bytes) {
            return;
        }
        self.places.retain(|&(at, long)| at < base || at.saturating_add(long) > base.saturating_add(bytes));
        if self.unmapped.is_noted() {
            let (number, times) = (self.number, self.unmapped.0);
            self.pen.write(format_args!("surface {number}: its addresses {how}, time {times}"));
        }
    }

    fn made_resident(&mut self, is_done: bool) {
        if self.resident.is_noted() {
            let (number, times) = (self.number, self.resident.0);
            let when = if is_done { "at once" } else { "later" };
            self.pen.write(format_args!("surface {number}: made resident, time {times}, done {when}"));
        }
    }

    fn evicted(&mut self) {
        if self.evicted.is_noted() {
            self.pen.write(format_args!("surface {}: evicted, time {}", self.number, self.evicted.0));
        }
    }

    fn wished(&mut self, wish: String) {
        let is_other = self.wish != wish;
        if self.wishes.is_noted() | is_other {
            self.pen.write(format_args!("surface {}: {wish}, time {}", self.number, self.wishes.0));
            self.wish = wish;
        }
    }
}

impl Drop for Story {
    fn drop(&mut self) {
        self.pen.write(format_args!(
            "surface {}: gone, after it was mapped {} times, unmapped {}, its addresses copied {}, made resident {}, \
             evicted {}, asked to be elsewhere {}",
            self.number,
            self.mapped.0,
            self.unmapped.0,
            self.copied.0,
            self.resident.0,
            self.evicted.0,
            self.wishes.0
        ));
    }
}

/// The same number for the same bytes.
fn mark(data: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    data.hash(&mut hasher);
    format!("{} bytes marked {:08x}", data.len(), hasher.finish() as u32)
}

/// How many bytes differ, and the place of the first.
fn difference(one: &[u8], other: &[u8]) -> (usize, usize) {
    let differ = || one.iter().zip(other).enumerate().filter(|(_, (one, other))| one != other);
    let beyond = one.len().abs_diff(other.len());
    (differ().count() + beyond, differ().next().map_or(one.len().min(other.len()), |(at, _)| at))
}

fn in_words(one: &[u8], other: &[u8]) -> String {
    match difference(one, other) {
        (0, _) => "the same".into(),
        (count, first) => format!("other in {count} bytes, the first at {first:#x}"),
    }
}

/// What describes a surface: its own data, its resource's and what Direct3D keeps with that.
pub(super) struct Described<'a> {
    pub private: &'a [u8],
    pub resource: &'a [u8],
    pub runtime: &'a [u8],
}

impl Described<'_> {
    fn marks(&self) -> String {
        let [own, resource, runtime] = [self.private, self.resource, self.runtime].map(mark);
        format!("Its data is {own}, its resource's {resource}, Direct3D's {runtime}")
    }
}

impl Session {
    fn layout(&self, is: &Described<'_>) -> String {
        let layout = layout_in_words(self.card.vendor, is.private);
        layout.unwrap_or_else(|| "nobody knows how it lies there".into())
    }

    /// A screen's surface was made. `sent` is its own data as the guest had it, and `is` what the guest gets back.
    pub(super) fn note_made(
        &self,
        sent: &[u8],
        is: &Described<'_>,
        locked: Option<Locked>,
        flags: Flags,
    ) -> Option<Noted> {
        let noted = Noted::new(&self.pen)?;
        self.pen.write(format_args!(
            "surface {}: a screen's, made here: {}. Its data came back {}. {}. The processor sees it: {}, cached: {}. \
             Made with {flags}",
            lock(&noted.0).number,
            self.layout(is),
            in_words(sent, is.private),
            is.marks(),
            locked.is_some(),
            locked.is_some_and(|locked| locked.cached),
        ));
        Some(noted)
    }

    /// A surface that some program shares was opened. The guest doesn't get this data: it has its own from when the
    /// surface was made.
    pub(super) fn note_opened(&self, objects: &Objects, is: &Described<'_>) -> Option<Noted> {
        described(self.card.vendor, is.private).filter(|it| it.width.min(it.height) >= LEAST_SIDE)?;
        let own = objects.allocations.values().filter(|one| one.surface.primary);
        let own = own.map(|one| &one.surface.private_data[..]).filter(|own| own.len() == is.private.len());
        let nearest = own.min_by_key(|own| difference(own, is.private).0);
        let beside = nearest.map(|own| {
            format!(". Beside the nearest that this program made it's {}", in_words(own, is.private))
        });
        let noted = Noted::new(&self.pen)?;
        self.pen.write(format_args!(
            "surface {}: shared, opened here: {}. {}{}",
            lock(&noted.0).number,
            self.layout(is),
            is.marks(),
            beside.unwrap_or_default()
        ));
        Some(noted)
    }

    /// How a surface lies to the card's larger pages. A card may take sixteen small pages for a large one, and then the
    /// address and the memory have to begin alike.
    pub(super) fn note_place(&self, objects: &Objects, allocation: u32, mapped: &Mapped<'_>) {
        let own = objects.allocations.get(&allocation).and_then(|one| one.noted.as_ref());
        for one in self.pen.living() {
            if own.is_some_and(|own| Arc::ptr_eq(&own.0, &one)) {
                lock(&one).map(mapped);
            } else {
                lock(&one).unmap(mapped.address, mapped.bytes, "lead to something else");
            }
        }
    }
}

impl Objects {
    /// Those of a list that are noted.
    pub(super) fn noted(&self, list: &[u32]) -> impl Iterator<Item = &Noted> {
        list.iter().filter_map(|one| self.allocations.get(one)?.noted.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_difference_has_its_length_and_its_first_place() {
        assert_eq!(difference(b"same", b"same").0, 0);
        assert_eq!(difference(b"abcdef", b"abXdeX"), (2, 2));
        assert_eq!(difference(b"abc", b"abcde"), (2, 3));
        assert_eq!(in_words(b"abc", b"abc"), "the same");
        assert_eq!(in_words(b"abc", b"aXc"), "other in 1 bytes, the first at 0x1");
        assert_eq!(mark(b"abc"), mark(b"abc"));
        assert_ne!(mark(b"abc"), mark(b"abd"));
        assert!(!mark(b"abc").contains("abc"));
    }

    #[test]
    fn what_happens_all_the_time_has_few_lines() {
        let mut count = Count::default();
        let noted: Vec<u64> = (1..=1000).filter(|_| count.is_noted()).collect();
        assert_eq!(noted, [1, 2, 10, 100, 1000]);
    }

    /// Each surface has its number, and says at the end what became of it, also if its program just goes.
    #[test]
    fn a_surface_says_what_became_of_its_addresses() {
        let pen = Arc::new(Pen::new(ProgramId(0x40)));
        let (mut one, mut two) = (Story::new(&pen), Story::new(&pen));
        let mapped = |address, who| {
            let protection = Some((1, 0));
            Mapped { address, first_page: 0, bytes: 0x4000, who, protection }
        };
        one.map(&mapped(0x7000_0001_8000, "Windows"));
        one.map(&mapped(0x7000_0001_8000, "Windows"));
        two.map(&mapped(0x7000_0002_0000, "the guest"));
        assert!(one.is_at(0x7000_0001_b000, 0x1000) && !one.is_at(0x7000_0001_c000, 0x1000));
        one.unmap(0x7000_0001_8000, 0x4000, "were taken back");
        assert!(!one.is_at(0x7000_0001_8000, 0x4000));
        two.made_resident(false);
        drop((one, two));
        let said = pen.said.lock().unwrap();
        assert_eq!(said.len(), 7);
        assert!(
            said[0].starts_with("surface 1: mapped, time 1, 0x8000 past 64 KiB, where Windows chose: 0x4000")
        );
        assert!(
            said[1]
                .contains("time 2, 0x8000 past 64 KiB, where Windows chose, at the same address as before")
        );
        assert!(said[2].starts_with("surface 2: mapped, time 1, 0x0 past 64 KiB, where the guest chose"));
        assert_eq!(said[3], "surface 1: its addresses were taken back, time 1");
        assert_eq!(said[4], "surface 2: made resident, time 1, done later");
        assert!(said[5].starts_with("surface 1: gone, after it was mapped 2 times, unmapped 1, "));
        assert!(!said.iter().any(|line| line.contains("0x7000")), "no address is told");
    }

    /// It's noted out of turn if it isn't as the last time, and only then.
    #[test]
    fn another_protection_and_another_wish_are_noted_however_late() {
        let pen = Arc::new(Pen::new(ProgramId(0x40)));
        let mut one = Story::new(&pen);
        for protection in [Some((1, 0)); 5].into_iter().chain([Some((1, 0x7)), Some((1, 0x7)), None]) {
            one.map(&Mapped { address: 0x74_8000, first_page: 0, bytes: 0x1000, who: "Windows", protection });
        }
        for wish in ["here", "here", "here", "there", "there"] {
            one.wished(wish.into());
        }
        let said = pen.said.lock().unwrap();
        let has = |line: usize, part| assert!(said[line].contains(part), "{said:?}");
        assert_eq!(said.len(), 7, "{said:?}");
        has(0, "time 1, 0x8000 past 64 KiB");
        has(0, "0x8000 past 256 KiB, 0x148000 past 2 MiB, protection 0x1, the driver's 0x0");
        has(2, "time 6, ");
        has(2, "protection 0x1, the driver's 0x7");
        has(3, "time 8, ");
        has(3, "no protection said");
        assert_eq!(
            said[4..],
            ["surface 1: here, time 1", "surface 1: here, time 2", "surface 1: there, time 4"]
        );
    }

    /// One that is gone makes room for the next.
    #[test]
    fn only_so_many_surfaces_are_followed_at_a_time() {
        let pen = Arc::new(Pen::new(ProgramId(0x40)));
        let mut all: Vec<Noted> = (0..2 * MOST_LIVING).filter_map(|_| Noted::new(&pen)).collect();
        assert_eq!((all.len(), pen.living().len()), (MOST_LIVING, MOST_LIVING));
        let said = lock(&pen.said).clone();
        assert_eq!(said, ["no more surfaces are followed while there are 64"], "and that is said once");
        all.pop();
        assert!(Noted::new(&pen).is_some());
    }

    #[test]
    fn a_program_has_only_so_many_lines_for_this() {
        let pen = Pen::new(ProgramId(0x40));
        (0..2 * MOST_LINES).for_each(|_| pen.write(format_args!("a line")));
        assert_eq!(pen.said.lock().unwrap().len(), MOST_LINES as usize);
    }
}
