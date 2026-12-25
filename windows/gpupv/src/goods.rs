//! What a guest's programs have a limit to, each of them and all together. Only the VMM sees them all, so it keeps
//! count, and this process asks it before it takes any.

use std::sync::{Arc, Mutex};

use crate::link::Link;
use crate::objects::lock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goods {
    /// Bytes of memory for the card, be it the card's own or the PC's.
    Memory,
    Devices,
    /// Contexts, hardware queues and paging queues.
    Queues,
    /// Fences and the older kinds of sync objects, those that others share with it too.
    Fences,
    /// Allocations, those that others share with it too.
    Allocations,
    /// Runs of addresses that are set aside, or that memory is mapped at.
    Addresses,
    /// Bytes that Windows may need for what its contexts and queues still have to do.
    Queued,
    /// Bytes of addresses that are set aside, whatever is there.
    SetAside,
    /// Bytes that describe allocations. Windows keeps them for each, and so does the program's process.
    Descriptions,
}

impl Goods {
    pub const ALL: [Self; 9] = [
        Self::Memory,
        Self::Devices,
        Self::Queues,
        Self::Fences,
        Self::Allocations,
        Self::Addresses,
        Self::Queued,
        Self::SetAside,
        Self::Descriptions,
    ];
    pub const COUNT: usize = Self::ALL.len();

    /// How much is taken at a time, so that not each small allocation has to wait for the VMM. A process may keep
    /// up to twice that much unused.
    pub const fn at_once(self) -> u64 {
        match self {
            Self::Memory => 4 << 20,
            Self::Devices | Self::Queues => 1,
            Self::Fences | Self::Allocations | Self::Addresses => 64,
            Self::Queued => 128 << 10,
            Self::SetAside => 1 << 30,
            Self::Descriptions => 64 << 10,
        }
    }

    /// For the log.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Memory => "bytes of memory for the card",
            Self::Devices => "devices",
            Self::Queues => "contexts and queues",
            Self::Fences => "sync objects",
            Self::Allocations => "allocations",
            Self::Addresses => "runs of addresses",
            Self::Queued => "bytes of work in queues",
            Self::SetAside => "bytes of addresses that are set aside",
            Self::Descriptions => "bytes that describe allocations",
        }
    }
}

#[derive(Default)]
struct Have {
    /// From the VMM.
    taken: u64,
    used: u64,
}

/// What this process has.
pub struct Purse {
    link: Arc<dyn Link>,
    each: [Mutex<Have>; Goods::COUNT],
}

impl Purse {
    pub fn new(link: Arc<dyn Link>) -> Arc<Self> {
        Arc::new(Self { link, each: Default::default() })
    }

    /// So much for something that is about to be made, or nothing if that is more than the program may have.
    pub fn take(self: &Arc<Self>, goods: Goods, amount: u64) -> Option<Taken> {
        let mut have = lock(&self.each[goods as usize]);
        let missing = amount.saturating_sub(have.taken - have.used);
        if missing > 0 {
            have.taken += self.link.take(goods, missing)?;
        }
        have.used += amount;
        Some(Taken { purse: Arc::clone(self), goods, amount })
    }

    /// How much this program could have in all, with what it has.
    pub fn reach(&self, goods: Goods) -> u64 {
        let have = lock(&self.each[goods as usize]);
        have.taken.saturating_add(self.link.left(goods))
    }

    /// Whether there is so much more now. If there isn't, nobody has been refused yet.
    pub fn has_room(&self, goods: Goods, amount: u64) -> bool {
        let have = lock(&self.each[goods as usize]);
        let unused = have.taken - have.used;
        unused >= amount || unused.saturating_add(self.link.left(goods)) >= amount
    }

    /// Whether there is any left, for what doesn't say how much it takes.
    pub fn has_left(&self, goods: Goods) -> bool {
        let have = lock(&self.each[goods as usize]);
        have.used < have.taken || self.link.left(goods) > 0
    }

    pub fn used(&self, goods: Goods) -> u64 {
        lock(&self.each[goods as usize]).used
    }
}

/// It goes back when this is dropped, so that has to be after what it was for is gone.
pub struct Taken {
    purse: Arc<Purse>,
    goods: Goods,
    amount: u64,
}

impl Taken {
    /// All of it, for somebody else to give back.
    pub fn move_out(&mut self) -> Self {
        Self { purse: Arc::clone(&self.purse), goods: self.goods, amount: std::mem::take(&mut self.amount) }
    }

    pub fn amount(&self) -> u64 {
        self.amount
    }

    /// So much of it, or all if it isn't that much, as one of its own.
    pub fn split_off(&mut self, amount: u64) -> Self {
        let amount = amount.min(self.amount);
        self.amount -= amount;
        Self { purse: Arc::clone(&self.purse), goods: self.goods, amount }
    }

    /// How much of it is memory.
    pub fn bytes(&self) -> u64 {
        if self.goods == Goods::Memory { self.amount } else { 0 }
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        let mut have = lock(&self.purse.each[self.goods as usize]);
        have.used -= self.amount;
        let (unused, at_once) = (have.taken - have.used, self.goods.at_once());
        if unused >= 2 * at_once {
            have.taken -= unused - at_once;
            self.purse.link.give_back(self.goods, unused - at_once);
        }
    }
}

#[cfg(test)]
mod tests;
