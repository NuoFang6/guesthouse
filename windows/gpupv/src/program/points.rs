//! What the picture's part gets of a program.

use std::os::windows::io::{BorrowedHandle, OwnedHandle};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};

use guesthouse_messages::Status;
use guesthouse_messages::queue::Rectangle;
use guesthouse_messages::sync::KIND_MONITORED_FENCE;

use super::Session;
use super::backlog::EACH;
use super::sync::{BY_HANDLE, NO_GPU_ACCESS};
use crate::driver::{Until, read_shared};
use crate::goods::Goods;
use crate::objects::{Backed, Engine, Memory, Objects, Plain, Points, Refused, SyncObject, lock};
use crate::picture::pages::{Rows, write_in_one_piece};
use crate::picture::{Backing, Copier, Gpu, Held, InRows, MOST_TOLD, Point, Stand};
use crate::{Luid, ProgramId, Vendor};

impl Gpu for Session {
    fn vendor(&self) -> Vendor {
        self.card.vendor
    }

    fn luid(&self) -> Luid {
        self.card.luid
    }

    fn program(&self) -> ProgramId {
        self.program
    }

    fn hold(&self, allocation: u32) -> Option<Held> {
        let objects = lock(&self.objects);
        let allocation = objects.allocations.get(&allocation)?;
        let surface = allocation.surface.clone();
        Some(match &allocation.memory {
            Backed::Host { memory, .. } => Held::new(surface, Arc::clone(memory) as _),
            Backed::Guest { .. } => Held::new(surface, Arc::new(())),
            Backed::Plain { memory } => Held::new(surface, Arc::clone(memory) as _),
        })
    }

    fn allocations(&self) -> Vec<u32> {
        let objects = lock(&self.objects);
        let mut all: Vec<_> = objects.allocations.iter().map(|(&handle, one)| (one.serial, handle)).collect();
        all.sort_unstable();
        all.into_iter().map(|(_, handle)| handle).collect()
    }

    fn read_start(&self, held: &Held, into: &mut [u8]) -> usize {
        if let Some(plain) = held.keeps::<Plain>() {
            let count = into.len().min(usize::try_from(plain.bytes).unwrap_or(usize::MAX));
            let Some(first) = plain.view.at(0, count) else { return 0 };
            // SAFETY: the view has that many bytes, and stays for as long as `held` keeps it.
            unsafe { read_shared(first.expose_provenance(), &mut into[..count]) };
            return count;
        }
        let (Backing::Host { allocation, .. }, Some(memory)) = (&held.backing, held.keeps::<Memory>()) else {
            return 0;
        };
        let piece = memory.each.iter().find(|piece| piece.handle == *allocation);
        let Some(locked) = piece.and_then(|piece| piece.locked) else { return 0 };
        let count = into.len().min(usize::try_from(locked.bytes).unwrap_or(usize::MAX));
        // SAFETY: the allocation stays locked at this address, with that many bytes, for as long as `memory`
        // lives, which `held` keeps.
        unsafe { read_shared(locked.address, &mut into[..count]) };
        count
    }

    fn is_locked(&self, held: &Held) -> bool {
        let (Backing::Host { allocation, .. }, Some(memory)) = (&held.backing, held.keeps::<Memory>()) else {
            return false;
        };
        memory.each.iter().any(|piece| piece.handle == *allocation && piece.locked.is_some())
    }

    unsafe fn write_rows(
        &self,
        held: &Held,
        into: &InRows,
        rows: &Rows,
        part: &Rectangle,
        to: (i32, i32),
    ) -> Result<(), String> {
        if let Some(plain) = held.keeps::<Plain>() {
            // Nothing is written past the surface, whatever else is on its last page.
            let there = plain.bytes.min(held.bytes);
            let first = usize::try_from(there).ok().and_then(|bytes| plain.view.at(0, bytes));
            let first = first.ok_or("its memory is smaller than it says")?;
            // SAFETY: the view has that many bytes, and stays for as long as `held` keeps it. The rows are the caller's,
            // and in no allocation.
            return unsafe { write_in_one_piece((first, there), into, rows, part, to) };
        }
        let (Backing::Host { allocation, .. }, Some(memory)) = (&held.backing, held.keeps::<Memory>()) else {
            return Err("it isn't on the card".into());
        };
        let piece = memory.each.iter().find(|piece| piece.handle == *allocation);
        let locked = piece.and_then(|piece| piece.locked).ok_or("Windows gives no address for it")?;
        // The size is what the driver's data says, and nothing is written past that.
        let there = if held.bytes == 0 { locked.bytes } else { locked.bytes.min(held.bytes) };
        let first = std::ptr::with_exposed_provenance_mut(locked.address);
        // SAFETY: the allocation stays locked at this address, with that many bytes, for as long as `memory` lives, which
        // `held` keeps until this is through. The rows are the caller's, and in no allocation.
        unsafe { write_in_one_piece((first, there), into, rows, part, to) }
    }

    fn share(&self, held: &Held) -> Result<OwnedHandle, Status> {
        match held.backing {
            Backing::Host { resource, .. } if resource != 0 => self.driver.share(resource),
            _ => Err(Status::NOT_SUPPORTED),
        }
    }

    fn point_after(&self, queue: u32) -> Result<Point, Status> {
        let mut objects = lock(&self.objects);
        let engine = objects.engine(queue).map_err(|Refused(status)| status)?;
        self.next_point(&mut objects, &engine)
    }

    fn wake_at(&self, point: &Point, event: BorrowedHandle<'_>) -> Result<(), Status> {
        let fence = lock(&self.objects).points.get(&point.fence).and_then(std::sync::Weak::upgrade);
        let fence = fence.ok_or(Status::INVALID_PARAMETER)?;
        self.driver.wait_on_cpu(fence.device.handle, &[fence.handle], &[point.value], false, event).map(drop)
    }

    fn stand_of(&self, queue: u32) -> Option<Stand> {
        self.stand(queue)
    }

    fn may_work(&self) -> bool {
        !self.limits.hold_work
    }

    fn copier(&self) -> Option<Arc<dyn Copier>> {
        self.link.copier()
    }

    /// Direct3D knows none of the surfaces, as the tests' driver made them. A test may have a copier of its own, or see
    /// what comes of having none.
    #[cfg(test)]
    fn screens_copies(&self) -> crate::picture::ScreensCopies {
        use crate::picture::ScreensCopies::{Made, TakenForMade};
        if self.link.takes_copies_for_made() { TakenForMade } else { Made }
    }

    fn guest_memory(&self) -> Option<BorrowedHandle<'_>> {
        self.guest.as_ref().map(|guest| guest.section())
    }

    fn guest_offset(&self, address: u64, bytes: usize) -> Option<u64> {
        self.guest.as_ref()?.offset(address, bytes as u64)
    }

    fn tell(&self, bytes: &[u8]) {
        if bytes.len() > MOST_TOLD {
            self.say(format_args!("the picture's part had {} bytes to say, which is too many", bytes.len()));
        } else {
            self.link.tell(bytes);
        }
    }
}

impl Session {
    /// The point that a context or a queue gets to once it's through with all that it has now. It's one thing more
    /// for it to do.
    pub(super) fn next_point(&self, objects: &mut Objects, engine: &Engine) -> Result<Point, Status> {
        let room = self.take(Goods::Queued, EACH)?;
        lock(engine.backlog()).add(Arc::new(room));
        self.raise_point(objects, engine)
    }

    /// The same without counting it, to find out how far it is.
    pub(super) fn raise_point(&self, objects: &mut Objects, engine: &Engine) -> Result<Point, Status> {
        let mut points = lock(engine.points());
        if points.is_none() {
            *points = Some(self.start_points(objects, engine)?);
        }
        let points = points.as_mut().expect("made above");
        let (fence, value) = (points.fence.handle, points.last + 1);
        match engine {
            Engine::Context(context) => {
                self.driver.signal_from_gpu(&[context.handle], &[fence], Until::Each(&[value]), 0)?
            }
            Engine::Queue(queue) => self.driver.signal_from_queues(&[queue.handle], &[fence], &[value], 0)?,
        };
        points.last = value;
        lock(engine.backlog()).close(value);
        Ok(Point { fence, shared: Arc::clone(&points.shared), value })
    }

    /// A fence of ours, for a context or a queue to say how far it is.
    fn start_points(&self, objects: &mut Objects, engine: &Engine) -> Result<Points, Status> {
        let device = engine.device();
        let taken = self.take(Goods::Fences, 1)?;
        let make = |flags| self.driver.create_sync_object(device.handle, KIND_MONITORED_FENCE, flags, 0);
        let made = match engine {
            // Windows raises it for a context, so the card needs no address for it.
            Engine::Context(_) => make(BY_HANDLE | NO_GPU_ACCESS).or_else(|Status(why)| {
                self.say(format_args!("Windows makes no fence without an address: {why:#x}"));
                make(BY_HANDLE)
            }),
            // Not yet tested on a card.
            Engine::Queue(_) => make(BY_HANDLE),
        }?;
        let address = made.fence.map_or(0, |fence| fence.address);
        let fence = Arc::new(SyncObject {
            device: Arc::clone(device),
            handle: made.handle,
            monitored_fence: true,
            on_all_devices: false,
            shown: None,
            bell: None,
            address,
            shared_as: AtomicU32::new(0),
            uses: Mutex::default(),
            taken,
        });
        if address == 0 {
            return Err(Status::UNSUCCESSFUL);
        }
        let shared = Arc::new(self.driver.share(made.handle)?);
        objects.points.retain(|_, fence| fence.strong_count() > 0);
        objects.points.insert(made.handle, Arc::downgrade(&fence));
        Ok(Points { fence, address, shared, last: 0 })
    }
}
