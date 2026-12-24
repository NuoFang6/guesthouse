//! What a program's process asks of the VMM, which has the guest's memory and its channels.

use std::sync::Arc;

use guesthouse_messages::notice::Notice;

use crate::goods::Goods;
use crate::picture::Copier;

/// Every method may be called from any thread.
pub trait Link: Send + Sync {
    /// Shows the guest `bytes` of this process's memory, and says where the guest finds them. They have to stay
    /// where they are until [`Self::hide`] has returned.
    fn show(&self, address: usize, bytes: u64, writable: bool) -> Option<u64>;

    /// Takes what is shown there out of the guest. It returns only once the guest can't reach it any more: when
    /// that can't be had, the process ends here instead, as the memory must not be used for anything else.
    fn hide(&self, at: u64);

    /// Tells the guest's kernel something it didn't ask.
    fn notice(&self, notice: Notice);

    /// Has the guest's kernel wake the event that it gave for this sync object. The VMM knows which one that is.
    fn rang(&self, object: u32);

    /// This process has no more use for the object that is shared by this number. It's said once for each time
    /// the object was made or opened under it.
    fn let_go(&self, number: u32);

    /// This process has destroyed memory that it shared, see [`Behind::resource`]. Others may still have it.
    fn unmade(&self, resource: u64);

    /// Asks for at least so much for this program, and says how much it got. `None` is that it may not have it.
    fn take(&self, goods: Goods, amount: u64) -> Option<u64>;

    /// How much more it could have now.
    fn left(&self, goods: Goods) -> u64;

    /// Of what it took.
    fn give_back(&self, goods: Goods, amount: u64);

    /// The record of work that was held back.
    fn held(&self, record: &[u8]);

    /// The card stopped work of this program's that hung or used memory that isn't there.
    fn work_failed(&self);

    /// The guest's own driver gave a device up, and the card had nothing to do with it.
    fn gave_up(&self);

    /// The program can't go on, and why. The VMM ends it.
    fn stuck(&self, why: &str);

    /// From the picture's part, for the VMM.
    fn tell(&self, bytes: &[u8]);

    /// Who has the card copy the screen, if there is anybody.
    fn copier(&self) -> Option<Arc<dyn Copier>> {
        None
    }

    /// Whether a copy of the screen's is said to be there without one, for tests that are about something else.
    #[cfg(test)]
    fn takes_copies_for_made(&self) -> bool {
        self.copier().is_none()
    }
}

/// Memory that the guest sees until this is dropped.
pub struct Shown {
    link: Arc<dyn Link>,
    at: u64,
}

impl Shown {
    pub fn new(link: &Arc<dyn Link>, address: usize, bytes: u64, writable: bool) -> Option<Self> {
        let at = link.show(address, bytes, writable)?;
        Some(Self { link: Arc::clone(link), at })
    }

    /// Where the guest finds it.
    pub fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.link.hide(self.at);
    }
}

/// The memory behind something shared. Nothing is behind a sync object.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Behind {
    /// A number of this process' own for the memory, from one up. It's the same under however many numbers others can
    /// open it, so that it counts once.
    pub resource: u64,
    /// All of it. So much is on this program's account until it's said to be unmade.
    pub bytes: u64,
}

/// Memory that others can open, as long as this process has it.
pub struct Offer {
    link: Arc<dyn Link>,
    resource: u64,
}

impl Offer {
    pub fn new(link: &Arc<dyn Link>, resource: u64) -> Self {
        Self { link: Arc::clone(link), resource }
    }

    pub fn resource(&self) -> u64 {
        self.resource
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.link.unmade(self.resource);
    }
}

/// One use of a number that something is shared by.
pub struct Use {
    link: Arc<dyn Link>,
    number: u32,
}

impl Use {
    pub fn new(link: &Arc<dyn Link>, number: u32) -> Self {
        Self { link: Arc::clone(link), number }
    }

    pub fn number(&self) -> u32 {
        self.number
    }
}

impl Drop for Use {
    fn drop(&mut self) {
        self.link.let_go(self.number);
    }
}
