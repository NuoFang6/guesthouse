//! Where the guest's finished picture leaves the rest of the crate.
//!
//! [`Gpu`] is what the rest gives the picture's part, and [`Picture`] is what it calls there. Both are in the
//! process of one guest program. The one of the guest's kernel ([`ProgramId::KERNEL`]) makes the screen's
//! surface and copies pictures to it, and the one of the guest's display driver hands in its ring.
//!
//! What the picture's part says to the VMM ([`wire`]) is only bytes here, see [`Gpu::tell`].
//!
//! [`ProgramId::KERNEL`]: crate::ProgramId::KERNEL

use std::any::Any;
use std::fmt;
use std::ops::Deref;
use std::os::windows::io::{BorrowedHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use guesthouse_messages::Status;
use guesthouse_messages::indirect;
use guesthouse_messages::queue::{CopyToStaging, Rectangle};
use guesthouse_messages::standard::StandardSurface;

use crate::copier::wire::{Made, Model, NotMade, Order};
use crate::{Luid, ProgramId, Vendor};

pub(crate) mod bounds;
mod copies;
pub(crate) mod describe;
pub(crate) mod direct3d;
pub(crate) mod events;
mod log;
pub(crate) mod pages;
mod request;
mod screen;
#[cfg(test)]
mod standin;
pub mod wire;

pub(crate) use describe::{InRows, described, in_blocks, in_rows, layout_in_words, rows_of_record};
#[cfg(any(test, feature = "testing"))]
pub use direct3d::alone;

/// The most bytes one [`Gpu::tell`] may have.
pub const MOST_TOLD: usize = 64 * 1024;

/// What the rest of the crate gives the picture's part. Every method may be called from any thread, and from
/// inside the methods of [`Picture`]: none of the crate's locks is held while those run.
pub trait Gpu: Send + Sync {
    fn vendor(&self) -> Vendor;
    fn luid(&self) -> Luid;
    fn program(&self) -> ProgramId;

    /// The allocation with this number, if it is one of this program's. It lives until the last [`Held`] of it
    /// is dropped, also when the guest destroys it before that.
    fn hold(&self, allocation: u32) -> Option<Held>;

    /// The numbers of all of this program's allocations, the newest last.
    fn allocations(&self) -> Vec<u32>;

    /// The first bytes of an allocation, if the host's processor can read it. Says how many it wrote.
    fn read_start(&self, held: &Held, into: &mut [u8]) -> usize;

    /// Writes rows to a part of an allocation that the processor can reach, with the part's corner at `to`. Says why if it
    /// can't, and then nothing was written.
    ///
    /// # Safety
    ///
    /// `rows` has as many rows and pixels as `part`.
    unsafe fn write_rows(
        &self,
        _held: &Held,
        _into: &InRows,
        _rows: &pages::Rows,
        _part: &Rectangle,
        _to: (i32, i32),
    ) -> Result<(), String> {
        Err("the processor doesn't reach it".into())
    }

    /// A handle to the resource that the allocation is of, for Direct3D or another process to open it by.
    /// `NOT_SUPPORTED` for one in the guest's pages.
    fn share(&self, held: &Held) -> Result<OwnedHandle, Status>;

    /// The point that a queue reaches once it is through with all that the guest gave it before this call.
    /// `queue` is a context or a hardware queue, as in a message.
    fn point_after(&self, queue: u32) -> Result<Point, Status>;

    /// Sets `event` when the point is reached, at once if it was already.
    fn wake_at(&self, point: &Point, event: BorrowedHandle<'_>) -> Result<(), Status>;

    /// For the log: how a queue stands that a copy waits for in vain. `None` if there is no such queue, or nobody
    /// knows. It may take a moment, but waits for neither the card nor the guest.
    fn stand_of(&self, _queue: u32) -> Option<Stand> {
        None
    }

    /// For the log: whether the processor of this process reaches the allocation.
    fn is_locked(&self, _held: &Held) -> bool {
        false
    }

    /// Has the graphics driver itself copy on the card, by Windows' kernel, and gives the point at which that is
    /// over. `NOT_SUPPORTED` where nobody asks the driver, which is so on every card for now. It's the one way to a
    /// surface that only its driver can read, as an OpenGL or Vulkan program's is.
    ///
    /// Called on a thread that may wait, once the queue was through with all that came before. Whoever does this
    /// by a present makes sure that nothing else is queued before it, and names a window of our own that isn't
    /// shown.
    fn copy(&self, _part: &Part) -> Result<Point, Status> {
        Err(Status::NOT_SUPPORTED)
    }

    /// Whether anything may be given to the card at all. Not where the guest's work is only written down.
    fn may_work(&self) -> bool {
        true
    }

    /// Who has the card copy the screen, in a process of its own. `None` where there is nobody.
    fn copier(&self) -> Option<Arc<dyn Copier>> {
        None
    }

    #[cfg(any(test, feature = "testing"))]
    fn screens_copies(&self) -> ScreensCopies {
        ScreensCopies::Made
    }

    /// The guest's memory, as the section that all of it is a view of. Only the process of the guest's kernel has
    /// it, as only the kernel has surfaces there.
    fn guest_memory(&self) -> Option<BorrowedHandle<'_>>;

    /// Where in that section `bytes` from this address of the guest's are, if they are memory and in one piece.
    fn guest_offset(&self, address: u64, bytes: usize) -> Option<u64>;

    /// Bytes for the VMM. They arrive in the order they were given. More than [`MOST_TOLD`]
    /// is a mistake of ours, and dropped with a line in the log.
    fn tell(&self, bytes: &[u8]);
}

/// See [`Gpu::stand_of`].
pub struct Stand {
    pub text: String,
    /// The number of the shared fence that is in it. The VMM knows whose that is.
    pub fence: Option<u32>,
}

/// The way to the process that copies the screen ([`crate::copier`]). None of its methods waits.
pub trait Copier: Send + Sync {
    /// There will be copies soon.
    fn prepare(&self);

    /// Gives it a surface, by a number that was never used before.
    fn open(&self, surface: u64, handle: OwnedHandle);

    /// It has no more use for that one.
    fn forget(&self, surface: u64);

    /// Has a part of a surface copied. One at a time, and each with a number by [`next_number`]. `say` may never be
    /// called if this process is about to end.
    fn copy(&self, order: Order, say: CopierSays);

    /// Asks what Direct3D writes about such a picture's memory. The same goes for this.
    fn model(&self, model: Model, say: CopierSays);
}

/// For an order or a model. No two in a process have the same.
pub(crate) fn next_number() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// Called on some thread, and shouldn't keep that waiting. After anything but [`Said::Begun`] it isn't called again.
pub type CopierSays = Box<dyn FnMut(Said) + Send>;

/// How a copy went.
pub enum Said {
    /// It's under way. Before that it may have waited for the copier to start.
    Begun,
    /// What Direct3D wrote.
    Model(Vec<u8>),
    /// The picture is at the start of this memory, in rows without gaps. Only until the next copy.
    Copied(Made, Arc<pages::View>),
    Not(NotMade, String),
}

/// What becomes of the screen's copies in a test.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreensCopies {
    Made,
    /// There is no card to make them on, so each is taken for made.
    TakenForMade,
    /// The card gets to their end when the guest has just been told that it didn't.
    Late,
    /// It never does.
    Endless,
}

/// A part of one allocation to put in another. Both are this program's, and they aren't the same. The part is inside
/// both, by what their private data says of them. Both are on the card, but for the screen's picture, whose target
/// is in the guest's pages.
pub struct Part {
    /// The context or hardware queue that the guest named.
    pub queue: u32,
    pub source: Held,
    pub target: Held,
    pub from: Rectangle,
    /// Where its left upper corner goes.
    pub to: (i32, i32),
}

/// The picture's part in one program's process. Its methods are called one at a time, in the order in which
/// the guest sent the messages, by the thread that answers the program's other messages too. So they should
/// not wait: whatever takes time goes to a thread of its own, which takes the [`Reply`] along.
pub trait Picture: Send {
    /// The guest's kernel asks how to make one of its own surfaces (`DescribeStandardAllocation`). The answer is
    /// the vendor's private data for it, which the kernel hands back in the `CreateAllocation` that follows, and
    /// which is then in [`Surface::private_data`]. With `None` the guest hears that it isn't supported.
    fn describe(&mut self, surface: &StandardSurface) -> Option<Vec<u8>>;

    /// A picture is finished once its queue is through, and is to be copied to a surface that the guest's
    /// display, its processor or another program reads (`CopyToStaging`). Nothing in `copy` was checked but
    /// that both allocations are this program's and that the context is. The guest's thread waits for the reply.
    fn finished(&mut self, copy: CopyToStaging, reply: Reply<Status>);

    /// Guesthouse's own display driver in the guest says something (`guesthouse_messages::indirect`). It waits
    /// for the reply. Without one its message goes back as it came, which it takes as no host.
    fn driver_says(&mut self, request: indirect::Request<'_>, reply: Reply<indirect::Reply>);
}

/// An allocation, as it was made.
#[derive(Clone)]
pub struct Surface {
    /// Its private data, as the graphics driver left it.
    pub private_data: Arc<[u8]>,
    /// The private data of the resource it is of. Empty if it has none.
    pub resource_data: Arc<[u8]>,
    /// What the guest's Direct3D keeps with the resource. Empty if there is none.
    pub runtime_data: Arc<[u8]>,
    pub bytes: u64,
    /// The guest called it a screen's primary surface.
    pub primary: bool,
    /// How far its rows are apart, if we made it with what Direct3D writes about a picture in such rows. The guest isn't
    /// told of that.
    pub rows: Option<u32>,
    /// It was made so that others can open it. For the log.
    pub is_shareable: bool,
    pub backing: Backing,
}

/// Where an allocation is.
#[derive(Clone, PartialEq, Eq)]
pub enum Backing {
    /// The graphics driver chose. These are Windows' handles, good in this process alone.
    Host { resource: u32, allocation: u32 },
    /// In memory that the guest brought: the addresses of its pages of 4 KiB, in order, each found to be the
    /// guest's memory. Empty until the guest has named them all.
    Guest { pages: Arc<[u64]> },
    /// In memory of this process, for the guest's processor alone. The number is ours, and Windows doesn't know it.
    Plain { allocation: u32 },
}

impl fmt::Debug for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = match &self.backing {
            Backing::Host { allocation, .. } => format!("the card's {allocation:#x}"),
            Backing::Guest { pages } => format!("{} of the guest's pages", pages.len()),
            Backing::Plain { allocation } => format!("{allocation:#x} for the guest's processor"),
        };
        write!(f, "{:#x} bytes in {place}, primary: {}", self.bytes, self.primary)
    }
}

/// An allocation that stays until this is dropped.
#[derive(Clone)]
pub struct Held {
    surface: Surface,
    keeps: Arc<dyn Any + Send + Sync>,
}

impl Held {
    /// `keeps` is whatever destroys the allocation when it is dropped.
    pub fn new(surface: Surface, keeps: Arc<dyn Any + Send + Sync>) -> Self {
        Self { surface, keeps }
    }

    /// The guest has destroyed it, and nobody else holds it any more.
    pub(crate) fn is_the_last(&self) -> bool {
        Arc::strong_count(&self.keeps) == 1
    }

    /// What it keeps, if that is a `T`.
    pub(crate) fn keeps<T: Any>(&self) -> Option<&T> {
        self.keeps.downcast_ref()
    }
}

impl Deref for Held {
    type Target = Surface;

    fn deref(&self) -> &Surface {
        &self.surface
    }
}

/// A value that a fence gets to.
#[derive(Clone)]
pub struct Point {
    /// Windows' handle of the fence, good in this process alone.
    pub fence: u32,
    /// The same fence for Direct3D or another process.
    pub shared: Arc<OwnedHandle>,
    pub value: u64,
}

/// The answer to a message that the guest waits for. It may be given on another thread and after the answers
/// to later messages. Dropped without one, the guest still hears something, so it never waits for good.
pub struct Reply<T> {
    give: Option<Box<dyn FnOnce(Option<T>) + Send>>,
}

impl<T> Reply<T> {
    /// `give` gets the answer, or `None` if there is none. It's called once, in any case.
    pub fn new(give: impl FnOnce(Option<T>) + Send + 'static) -> Self {
        Self { give: Some(Box::new(give)) }
    }

    pub fn send(mut self, answer: T) {
        if let Some(give) = self.give.take() {
            give(Some(answer));
        }
    }
}

impl<T> Drop for Reply<T> {
    fn drop(&mut self) {
        if let Some(give) = self.give.take() {
            give(None);
        }
    }
}

/// The picture's part in a program's process, before the program's first message.
pub fn start(gpu: Arc<dyn Gpu>) -> Box<dyn Picture> {
    Box::new(screen::Screen::new(gpu))
}

#[cfg(test)]
mod tests;
