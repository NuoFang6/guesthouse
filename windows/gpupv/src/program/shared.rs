//! Sync objects that programs share. The VMM knows them by numbers of its own and gives a handle along with a
//! message that names one.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use guesthouse_messages::sync::{
    SignalFence, SignalSharedFence, first_handle, open_answer, opened_sync_object,
};
use guesthouse_messages::wire::{put_u32, u32_at};
use guesthouse_messages::{HEADER_SIZE, Status};

use super::sync::{BY_HANDLE, NO_GPU_ACCESS, UNTIL_THE_LAST, flags_for_the_host};
use super::{Answered, Asked, Failure, Handled, INVALID, NOT_SUPPORTED, Session, Sharing};
use crate::driver::{OpenedFence, Share, SharedKind, Until};
use crate::goods::{Goods, Taken};
use crate::link::{Behind, Use};
use crate::objects::{Device, Engine, Objects, SyncObject};

impl Session {
    /// Gives a sync object or a resource a number that the guest's other programs can open it by.
    pub(super) fn create_shared_object(
        &self,
        objects: &mut Objects,
        asked: &Asked<'_>,
        out: &mut Answered,
    ) -> Handled {
        let named = first_handle(asked.message)?;
        let (object, memory) = match objects.sync_object(named) {
            Ok(object) => (object, None),
            // A resource that nothing is left of is gone, and Windows may have given its number to something else.
            Err(_) => (named, Some(Arc::clone(objects.memory_of(named).ok_or(INVALID)?))),
        };
        self.are_the_guests(objects, &[object])?;
        if asked.number == 0 {
            return Err(Status::NO_MEMORY.into());
        }
        let handle = self.driver.share(object)?;
        let kind = match memory {
            Some(_) => SharedKind::Resource,
            None if objects.is_monitored(object) => SharedKind::MonitoredFence,
            None => SharedKind::OlderSync,
        };
        let behind = match memory {
            Some(memory) => self.offer_memory(&memory, objects.serial())?,
            None => {
                objects.by_number.insert(asked.number, object);
                if let Some(object) = objects.sync_objects.get(&object) {
                    object.shared_as.store(asked.number, Ordering::Relaxed);
                }
                Behind::default()
            }
        };
        put_u32(&mut out.bytes, asked.number);
        put_u32(&mut out.bytes, 0);
        out.sharing = Sharing::Offered(Share { handle, kind }, behind);
        Ok(())
    }

    /// Another handle to a shared sync object, with a page of its own if it is a fence.
    pub(super) fn open_sync_object(
        &self,
        objects: &mut Objects,
        asked: &Asked<'_>,
        out: &mut Answered,
    ) -> Handled {
        let m = asked.message;
        let number = opened_sync_object(m)?;
        let flags = u32_at(m, HEADER_SIZE + 12)?;
        let share = asked.given.ok_or(INVALID)?;
        let Some(host_flags) = flags_for_the_host(flags, share.kind == SharedKind::MonitoredFence) else {
            self.say(format_args!(
                "something shared as {:?} wasn't opened with flags {flags:#x}",
                share.kind
            ));
            return Err(NOT_SUPPORTED);
        };
        let device = self.device_or_own(objects, first_handle(m)?)?;
        // One of the older kinds that the guest shares by a number is good for all of its devices.
        let everywhere = share.kind == SharedKind::OlderSync && flags & BY_HANDLE != BY_HANDLE;
        let taken = self.take(Goods::Fences, 1)?;
        let opened = if everywhere {
            self.driver.open_older_sync_object(share)?
        } else {
            // Windows compares them with those it was made with, and all that is shared was made with these.
            self.driver.open_sync_object(device.handle, share, host_flags | BY_HANDLE)?
        };
        let mut object = self.opened(&device, &opened, share.kind, taken)?;
        let mut at = 0;
        if let Some(fence) = opened.fence {
            let shown = self.show_fence(fence.address)?;
            at = shown.at();
            object.shown = Some(shown);
        }
        object.on_all_devices = everywhere;
        object.uses = Mutex::new(vec![Use::new(&self.link, number)]);
        object.shared_as.store(number, Ordering::Relaxed);
        let gpu_address = opened.fence.map_or(0, |fence| fence.gpu_address);
        open_answer(opened.handle, Status::SUCCESS, gpu_address, at, &mut out.bytes);
        objects.sync_objects.insert(opened.handle, Arc::new(object));
        out.sharing = Sharing::Opened;
        Ok(())
    }

    /// A sync object that was opened, if it is what it was shared as. Windows' own word decides that: only a
    /// monitored fence has an address.
    fn opened(
        &self,
        device: &Arc<Device>,
        opened: &OpenedFence,
        kind: SharedKind,
        taken: Taken,
    ) -> Result<SyncObject, Failure> {
        // It gives itself back if it isn't.
        let object = SyncObject {
            device: Arc::clone(device),
            handle: opened.handle,
            monitored_fence: kind == SharedKind::MonitoredFence,
            on_all_devices: false,
            shown: None,
            bell: None,
            address: opened.fence.map_or(0, |fence| fence.address),
            shared_as: AtomicU32::new(0),
            uses: Mutex::default(),
            taken,
        };
        if object.monitored_fence != opened.fence.is_some() {
            let has = if opened.fence.is_some() { "an address" } else { "no address" };
            self.say(format_args!("something shared as {kind:?} has {has}, so it was closed again"));
            return Err(INVALID);
        }
        Ok(object)
    }

    /// Raises a shared fence now.
    pub(super) fn signal_fence(
        &self,
        objects: &mut Objects,
        asked: &Asked<'_>,
        out: &mut Answered,
    ) -> Handled {
        let ask = SignalFence::parse(asked.message)?;
        let device = self.device_or_own(objects, 0)?;
        let (device, fence) = self.shared_fence(objects, asked, ask.handle, &device, out)?;
        out.set_status(self.driver.signal_from_cpu(device, &[fence], &[ask.value], 0)?)
    }

    /// Raises a shared fence once a context, or a queue, gets here.
    pub(super) fn signal_shared_fence(
        &self,
        objects: &mut Objects,
        asked: &Asked<'_>,
        out: &mut Answered,
    ) -> Handled {
        let ask = SignalSharedFence::parse(asked.message)?;
        let engine = objects.engine(ask.context)?;
        let device = Arc::clone(engine.device());
        let (on, fence) = self.shared_fence(objects, asked, ask.handle, &device, out)?;
        if on != device.handle {
            return Err(INVALID);
        }
        let status = match &engine {
            Engine::Context(context) => {
                self.driver.signal_from_gpu(&[context.handle], &[fence], Until::Each(&[ask.value]), 0)
            }
            Engine::Queue(queue) => {
                self.driver.signal_from_queues(&[queue.handle], &[fence], &[ask.value], 0)
            }
        };
        out.set_status(status?)
    }

    /// The device and the handle to signal this fence by. A device may only signal what it opened itself, so
    /// each opens it the first time, and keeps it open.
    fn shared_fence(
        &self,
        objects: &mut Objects,
        asked: &Asked<'_>,
        number: u32,
        device: &Arc<Device>,
        out: &mut Answered,
    ) -> Result<(u32, u32), Failure> {
        let key = (number, device.handle);
        if let Some(open) = objects.opened.get(&key) {
            return Ok((device.handle, open.handle));
        }
        let Some(share) = asked.given else {
            // Nothing that others share. It can still be one of this program's own.
            let handle = objects.sync_object(number)?;
            let object = objects.sync_objects.get(&handle).filter(|object| object.monitored_fence);
            return Ok((object.ok_or(INVALID)?.device.handle, handle));
        };
        if share.kind != SharedKind::MonitoredFence {
            return Err(INVALID);
        }
        let taken = self.take(Goods::Fences, 1)?;
        // Here the message doesn't say what it was made with, and Windows refuses it if `NO_GPU_ACCESS` is wrong. These are
        // the ones that Direct3D is known to ask for, and not all that there could be.
        let open = |flags| self.driver.open_sync_object(device.handle, share, flags);
        let opened = open(BY_HANDLE)
            .or_else(|_| open(BY_HANDLE | NO_GPU_ACCESS))
            .or_else(|_| open(BY_HANDLE | UNTIL_THE_LAST))
            .or_else(|_| open(BY_HANDLE | NO_GPU_ACCESS | UNTIL_THE_LAST))?;
        let mut object = self.opened(device, &opened, share.kind, taken)?;
        object.uses = Mutex::new(vec![Use::new(&self.link, number)]);
        objects.opened.insert(key, Arc::new(object));
        out.sharing = Sharing::Opened;
        Ok((device.handle, opened.handle))
    }
}
