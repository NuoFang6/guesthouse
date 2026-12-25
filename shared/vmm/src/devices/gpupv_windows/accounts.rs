// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! An account for each of the guest's programs, of the card's memory, devices and the like that it was given, and the
//! limits to that. Each program's process asks here before it takes any. `outside.rs` holds Windows' own count against
//! the accounts.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use guesthouse_gpupv::ProgramId;
use guesthouse_gpupv::goods::Goods;

/// What the guest may have of the card's memory if Windows doesn't say how much there is.
const WITHOUT_SIZES: u64 = 4 << 30;

type Amounts = [u64; Goods::COUNT];

/// How much of something one program may have, and all of them together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Most {
    each: u64,
    all: u64,
}

/// How many of these the guest may have. They are estimates with much room: a browser draws all its pages in one
/// process, and a large game may keep some ten thousand allocations, each mapped once or twice. Each limit is
/// several times that, and what all may have is that of a few such programs beside a crowd of small ones. If a
/// real program is refused, the log says so with the number to raise. A queue counts for 64 fences and more, as
/// those fill up the page of its own.
fn most_of(goods: Goods) -> Option<Most> {
    let (each, all) = match goods {
        // This one depends on the card.
        Goods::Memory => return None,
        Goods::Devices => (256, 4096),
        Goods::Queues => (1024, 0x4000),
        Goods::Fences => (0x1_0000, 0x4_0000),
        Goods::Allocations => (0x2_0000, 0x8_0000),
        Goods::Addresses => (0x4_0000, 0x10_0000),
        // An estimate: room for some 40,000 small things in the queues of one program.
        Goods::Queued => (64 << 20, 256 << 20),
        // An estimate with much room, as a driver sets far more aside than it uses.
        Goods::SetAside => (4 << 40, 32 << 40),
        // An estimate: about 1 KiB for each of as many as a program may have. They are counted by their bytes.
        Goods::Descriptions => (128 << 20, 512 << 20),
    };
    Some(Most { each, all })
}

/// What the guest may have of a card's memory if nobody has said, with how much the card has of its own and may
/// use of the PC's.
///
/// The card draws the owner's screen too, so a quarter of its own memory stays for that. Of the PC's, Windows
/// lets a card use half or more, and a quarter of that is an eighth of the PC's memory or a little more: a game
/// that spills over goes on, and the PC doesn't stand still. A card without much of its own, as one in a processor is, would leave
/// too little that way for a desktop with a browser and a video, so the guest gets 4 GiB there, or half of all.
fn most_memory(own: u64, shared: u64) -> u64 {
    let all = own.saturating_add(shared);
    if all == 0 {
        return WITHOUT_SIZES;
    }
    (own / 4 * 3 + shared / 4).max(WITHOUT_SIZES.min(all / 2))
}

/// Why a program doesn't get what it wants.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused {
    goods: Goods,
    wanted: u64,
    /// What it has, and what all have.
    its: u64,
    all: u64,
    most: Most,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { goods, wanted, its, all, most } = self;
        let Most { each, all: most } = most;
        write!(f, "{wanted} more {} were refused: ", goods.name())?;
        write!(f, "it has {its} of {each}, and the guest {all} of {most}")
    }
}

#[derive(Default)]
struct Table {
    /// `None` until the first process has said how much memory the card has.
    most_memory: Option<u64>,
    each: BTreeMap<ProgramId, Amounts>,
    all: Amounts,
}

pub struct Accounts {
    table: Mutex<Table>,
    /// Shared memory whose maker has let go of it, while others still have it. It's on no program's account.
    kept: Arc<AtomicU64>,
}

impl Accounts {
    /// `most_memory` is what somebody has said.
    pub fn new(most_memory: Option<u64>, kept: Arc<AtomicU64>) -> Self {
        Self { table: Mutex::new(Table { most_memory, ..Table::default() }), kept }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The card has so much memory of its own, and may use so much of the PC's. It's what the guest may have if
    /// that is news.
    pub fn card_has(&self, own: u64, shared: u64) -> Option<u64> {
        let mut table = self.table();
        let news = table.most_memory.is_none().then(|| most_memory(own, shared));
        table.most_memory = table.most_memory.or(news);
        news
    }

    /// At least so much for a program, and a little more if there is some, so that it needn't ask each time.
    pub fn take(&self, program: ProgramId, goods: Goods, wanted: u64) -> Result<u64, Refused> {
        let mut table = self.table();
        let (its, all, most) = self.standing(&table, program, goods);
        let left = left(its, all, most);
        if wanted > left {
            return Err(Refused { goods, wanted, its, all, most });
        }
        let given = wanted.checked_next_multiple_of(goods.at_once()).unwrap_or(wanted).min(left);
        table.each.entry(program).or_default()[goods as usize] += given;
        table.all[goods as usize] += given;
        Ok(given)
    }

    /// How much more a program could have now.
    pub fn left(&self, program: ProgramId, goods: Goods) -> u64 {
        let (its, all, most) = self.standing(&self.table(), program, goods);
        left(its, all, most)
    }

    /// What a program has of the card's memory by its account, and what the guest may have.
    pub fn memory_of(&self, program: ProgramId) -> (u64, u64) {
        let table = self.table();
        let (its, _, most) = self.standing(&table, program, Goods::Memory);
        (its, most.all)
    }

    /// False if the program doesn't have that much.
    pub fn give_back(&self, program: ProgramId, goods: Goods, amount: u64) -> bool {
        let mut table = self.table();
        let its = table.each.get_mut(&program).map(|its| &mut its[goods as usize]);
        let Some(its) = its.filter(|its| **its >= amount) else { return false };
        *its -= amount;
        table.all[goods as usize] -= amount;
        true
    }

    /// The program's process has ended, and Windows has taken back what it had.
    pub fn gone(&self, program: ProgramId) {
        let mut table = self.table();
        let its = table.each.remove(&program).unwrap_or_default();
        table.all.iter_mut().zip(its).for_each(|(all, its)| *all -= its);
    }

    /// What the program has, what all have, and the most they may have.
    fn standing(&self, table: &Table, program: ProgramId, goods: Goods) -> (u64, u64, Most) {
        let its = table.each.get(&program).map_or(0, |its| its[goods as usize]);
        let all = table.all[goods as usize];
        if let Some(most) = most_of(goods) {
            return (its, all, most);
        }
        let most = table.most_memory.unwrap_or(0);
        (its, all.saturating_add(self.kept.load(Ordering::Relaxed)), Most { each: most, all: most })
    }

    /// What all programs have, with what has no maker any more.
    #[cfg(test)]
    pub fn all(&self, goods: Goods) -> u64 {
        self.standing(&self.table(), ProgramId::KERNEL, goods).1
    }
}

fn left(its: u64, all: u64, most: Most) -> u64 {
    most.each.saturating_sub(its).min(most.all.saturating_sub(all))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    const ONE: ProgramId = ProgramId(0x100);
    const TWO: ProgramId = ProgramId(0x140);

    #[test]
    fn the_guest_gets_what_a_card_can_spare() {
        // A card of its own in a PC with 32 GiB, and one with 24 in a PC with 64.
        assert_eq!(most_memory(16 * GIB, 16 * GIB), 16 * GIB);
        assert_eq!(most_memory(24 * GIB, 32 * GIB), 26 * GIB);
        // One in a processor: in a PC with much memory, with 16 GiB, and with 8.
        assert_eq!(most_memory(2 * GIB, 74 * GIB), 20 * GIB);
        assert_eq!(most_memory(GIB / 2, 8 * GIB), 4 * GIB);
        assert_eq!(most_memory(GIB / 2, 4 * GIB), 9 * GIB / 4);
        assert_eq!(most_memory(0, 0), 4 * GIB);
    }

    #[test]
    fn all_programs_share_one_limit() {
        let kept = Arc::new(AtomicU64::new(0));
        let accounts = Accounts::new(None, Arc::clone(&kept));
        assert!(accounts.take(ONE, Goods::Memory, 1).is_err(), "nobody knows how much there is");
        assert_eq!(accounts.card_has(16 * GIB, 16 * GIB), Some(16 * GIB));
        assert_eq!(accounts.card_has(1, 1), None);

        assert_eq!(accounts.take(ONE, Goods::Memory, 9 * GIB), Ok(9 * GIB));
        let refused = accounts.take(TWO, Goods::Memory, 8 * GIB).unwrap_err().to_string();
        let whose = "8589934592 more bytes of memory for the card were refused: it has 0 of 17179869184, and \
                     the guest 9663676416 of 17179869184";
        assert_eq!(refused, whose);
        assert_eq!(accounts.take(TWO, Goods::Memory, 1), Ok(Goods::Memory.at_once()));
        assert!(accounts.take(TWO, Goods::Memory, u64::MAX).is_err());
        // The last of it comes without more.
        let left = accounts.left(TWO, Goods::Memory);
        assert_eq!(accounts.take(TWO, Goods::Memory, left - 1), Ok(left));
        assert_eq!(accounts.left(ONE, Goods::Memory), 0);

        assert!(!accounts.give_back(ONE, Goods::Memory, 9 * GIB + 1));
        assert!(accounts.give_back(ONE, Goods::Memory, GIB));
        // Memory without a maker counts too.
        kept.store(GIB / 2, Ordering::Relaxed);
        assert_eq!(accounts.left(TWO, Goods::Memory), GIB / 2);
        accounts.gone(TWO);
        accounts.gone(TWO);
        assert_eq!(accounts.left(ONE, Goods::Memory), 15 * GIB / 2);
        accounts.gone(ONE);
        assert_eq!(accounts.all(Goods::Memory), GIB / 2);
    }

    #[test]
    fn a_program_and_the_guest_have_limits_of_their_own() {
        let accounts = Accounts::new(None, Arc::default());
        for goods in Goods::ALL.into_iter().filter(|&goods| goods != Goods::Memory) {
            let Most { each, all } = most_of(goods).unwrap();
            assert_eq!((each % goods.at_once(), all % each), (0, 0));
            // Each of these gets all that one may have, and then there is nothing left for the next.
            let greedy = (all / each) as u32;
            for program in 0..greedy {
                assert_eq!(accounts.take(ProgramId(program), goods, each), Ok(each));
                assert!(accounts.take(ProgramId(program), goods, 1).is_err());
            }
            let refused = accounts.take(ProgramId(greedy), goods, 1).unwrap_err().to_string();
            let name = goods.name();
            let whose = format!("it has 0 of {each}, and the guest {all} of {all}");
            assert_eq!(refused, format!("1 more {name} were refused: {whose}"));
        }
        (0..4096).for_each(|program| accounts.gone(ProgramId(program)));
        assert_eq!(Goods::ALL.map(|goods| accounts.all(goods)), [0; Goods::COUNT]);
    }

    #[test]
    fn what_somebody_has_said_stays() {
        let accounts = Accounts::new(Some(GIB), Arc::default());
        assert_eq!(accounts.card_has(16 * GIB, 16 * GIB), None);
        assert_eq!(accounts.left(ONE, Goods::Memory), GIB);
    }
}
