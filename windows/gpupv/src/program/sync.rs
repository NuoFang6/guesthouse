//! Sync objects of one program, and who waits for them.

use std::os::windows::io::AsHandle;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use guesthouse_messages::notice::Notice;
use guesthouse_messages::queue::PresentToken;
use guesthouse_messages::sync::{
    CreateSyncObject, KIND_CPU_NOTIFICATION, KIND_MONITORED_FENCE, KIND_MUTEX, KIND_SEMAPHORE,
    SignalSyncObject, WaitOnCpu, WaitOnGpu, first_handle,
};
use guesthouse_messages::wire::{Malformed, U32List, U64List, set_u32, u32_at, u64_at};
use guesthouse_messages::{HEADER_SIZE, Status};

use super::{Answered, Asked, Failure, Handled, INVALID, NOT_SUPPORTED, Session, Sharing};
use crate::driver::{Done, Share, SharedKind, Until};
use crate::fences::PAGE;
use crate::goods::Goods;
use crate::link::{Behind, Shown, Use};
use crate::objects::{Device, Engine, Objects, SyncObject};
use crate::waits::{Bell, Event};

/// The kind before monitored fences.
const KIND_FENCE: u32 = 3;

const SHARED: u32 = 0x1;
/// Shared by a handle and not by a number. A fence made like this gets a page of its own.
pub const BY_HANDLE: u32 = 0x3;
pub const NO_GPU_ACCESS: u32 = 0x80;
/// The waits for a shared fence end with its last handle, and not with each.
pub const UNTIL_THE_LAST: u32 = 0x400;
/// All that Windows is told of.
const KNOWN_FLAGS: u32 = 0x7FB;

/// For two cards of the guest's, like the fence of a window that is drawn by one and shown by the other. As with a
/// window's pictures, both are the one card here, for which a fence that is shared by handle is enough.
const ACROSS_CARDS: u32 = 0x4;

/// Direct3D 11 sets it for the fence of a window. Microsoft's headers have no name for it but reserved, and say it
/// should be zero, so Windows gets a zero. What it's for is not known.
const RESERVED: u32 = 0x8000_0000;

/// The flags that Windows gets for those of the guest, or `None` if it can't have such an object. Making and opening
/// both go by this, as Windows opens nothing that was made with another `NO_GPU_ACCESS`. Only a fence that is shared by
/// handle can be a window's.
pub fn flags_for_the_host(flags: u32, shared_fence: bool) -> Option<u32> {
    let flags = if shared_fence { flags & !(ACROSS_CARDS | RESERVED) } else { flags };
    (flags & !KNOWN_FLAGS == 0).then_some(flags)
}

/// At once and not in the order of the queue, sets an event, and may take a fence back.
const SIGNAL_FLAGS: u32 = 0b111;

/// What a list of sync objects is to be raised to, or waited for. The older kinds have one value for all.
enum Values {
    Each(Vec<u64>),
    All(u64),
}

impl Values {
    fn until(&self) -> Until<'_> {
        match self {
            Self::Each(values) => Until::Each(values),
            Self::All(value) => Until::All(*value),
        }
    }

    /// A value for each, as a queue or the processor needs.
    fn each(&self) -> Result<&[u64], Failure> {
        match self {
            Self::Each(values) => Ok(values),
            Self::All(_) => Err(INVALID),
        }
    }
}

impl Session {
    /// Shows the guest the page that a fence is on.
    pub(super) fn show_fence(&self, address: usize) -> Result<Shown, Failure> {
        if address == 0 || !address.is_multiple_of(PAGE) {
            self.say(format_args!("a fence came at {:#x} of its page", address % PAGE));
            return Err(Status::UNSUCCESSFUL.into());
        }
        Shown::new(&self.link, address, PAGE as u64, false).ok_or(Status::NO_MEMORY.into())
    }

    pub(super) fn create_sync_object(
        &self,
        objects: &mut Objects,
        asked: &Asked<'_>,
        out: &mut Answered,
    ) -> Handled {
        const FLAGS: usize = HEADER_SIZE + 12;
        let m = asked.message;
        let ask = CreateSyncObject::parse(m)?;
        let flags = u32_at(m, FLAGS)?;
        let fence = ask.kind == KIND_MONITORED_FENCE;
        if ask.kind == KIND_CPU_NOTIFICATION {
            // The guest's event. It's the VMM that needs it.
            ask.initial.ok_or(Malformed)?;
            return self.create_notification(objects, m, out);
        }
        // The others belong to a screen.
        let known = fence || [KIND_MUTEX, KIND_SEMAPHORE, KIND_FENCE].contains(&ask.kind);
        let shared_fence = fence && flags & BY_HANDLE == BY_HANDLE;
        let Some(host_flags) = flags_for_the_host(flags, shared_fence).filter(|_| known) else {
            self.say(format_args!("a sync object of kind {} with flags {flags:#x} was refused", ask.kind));
            return Err(NOT_SUPPORTED);
        };
        if flags != host_flags {
            // For two cards it's a shared fence here, and what is reserved is left out.
            self.say_once(format!(
                "a fence with flags {flags:#x} is asked for, and Windows is told {host_flags:#x}"
            ));
        }
        let shared = flags & SHARED != 0;
        if shared && asked.number == 0 {
            return Err(Status::NO_MEMORY.into());
        }
        let device = self.device_or_own(objects, first_handle(m)?)?;
        let host_flags = if fence { host_flags | BY_HANDLE } else { host_flags };
        let initial = ask.initial.unwrap_or(0);
        let taken = self.take(Goods::Fences, 1)?;
        let made = self.driver.create_sync_object(device.handle, ask.kind, host_flags, initial)?;
        // It gives itself back if anything below fails.
        let mut object = SyncObject {
            device,
            on_all_devices: false,
            handle: made.handle,
            monitored_fence: fence,
            shown: None,
            bell: None,
            address: made.fence.map_or(0, |fence| fence.address),
            shared_as: AtomicU32::new(0),
            uses: Mutex::default(),
            taken,
        };
        let mut at = 0;
        if let Some(fence) = made.fence {
            let shown = self.show_fence(fence.address)?;
            at = shown.at();
            object.shown = Some(shown);
        }
        // The guest opens a shared one again by the second handle of the answer.
        let mut known_as = made.handle;
        if shared {
            let kind = if fence { SharedKind::MonitoredFence } else { SharedKind::OlderSync };
            let share = Share { handle: self.driver.share(made.handle)?, kind };
            known_as = asked.number;
            object.uses = Mutex::new(vec![Use::new(&self.link, known_as)]);
            object.shared_as.store(known_as, Ordering::Relaxed);
            objects.by_number.insert(known_as, made.handle);
            out.sharing = Sharing::Offered(share, Behind::default());
        }
        let gpu_address = made.fence.map_or(0, |fence| fence.gpu_address);
        CreateSyncObject::answer(made.handle, gpu_address, at, &mut out.bytes);
        set_u32(&mut out.bytes, 4, known_as);
        objects.sync_objects.insert(made.handle, Arc::new(object));
        Ok(())
    }

    /// An object that wakes one of the guest's events each time a context signals it. Windows is given an event of
    /// ours, and the VMM has the number of the guest's.
    fn create_notification(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        const FLAGS: usize = HEADER_SIZE + 12;
        let flags = u32_at(m, FLAGS)?;
        // Windows makes none with any, so none that is shared either.
        if flags != 0 {
            self.say(format_args!("a sync object that wakes an event was refused, with flags {flags:#x}"));
            return Err(INVALID);
        }
        if !self.waits.has_room() {
            return Err(Status::NO_MEMORY.into());
        }
        let device = self.device_or_own(objects, first_handle(m)?)?;
        let taken = self.take(Goods::Fences, 1)?;
        // Nobody can signal it before it's known by its handle.
        let known_as = Arc::new(OnceLock::new());
        let (link, object) = (Arc::clone(&self.link), Arc::clone(&known_as));
        let bell = Bell::new(&self.waits, move || {
            if let Some(&object) = object.get() {
                link.rang(object);
            }
        });
        let bell = bell.map_err(|error| {
            self.say(format_args!("no wait could be started: {error}"));
            Failure::from(Status::NO_MEMORY)
        })?;
        let handle = self.driver.create_notification(device.handle, bell.as_handle())?;
        let _ = known_as.set(handle);
        let object = SyncObject {
            device,
            handle,
            monitored_fence: false,
            on_all_devices: false,
            shown: None,
            bell: Some(bell),
            address: 0,
            shared_as: AtomicU32::new(0),
            uses: Mutex::default(),
            taken,
        };
        CreateSyncObject::answer(handle, 0, 0, &mut out.bytes);
        objects.sync_objects.insert(handle, Arc::new(object));
        Ok(())
    }

    pub(super) fn destroy_sync_object(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let named = first_handle(m)?;
        let handle = objects.by_number.get(&named).copied().unwrap_or(named);
        // A queue's own fence goes with its queue. Direct3D gives it back by itself just before.
        if objects.queue_fences.contains_key(&handle) {
            return out.set_status(Status::SUCCESS);
        }
        if objects.sync_objects.remove(&handle).is_none() {
            // After a lost device there may be hundreds: they went with it, and Direct3D gives each back all the same.
            self.say_once("there is no sync object to take back".into());
            return Err(INVALID);
        }
        objects.by_number.retain(|_, object| *object != handle);
        out.set_status(Status::SUCCESS)
    }

    /// Which way these objects take their values. That's by what they are.
    fn values(
        &self,
        objects: &Objects,
        handles: &[u32],
        each: Option<U64List<'_>>,
        all: u64,
    ) -> Result<Values, Failure> {
        let monitored = |handle: &u32| objects.is_monitored(*handle);
        if handles.is_empty() {
            Err(INVALID)
        } else if handles.iter().all(monitored) {
            let values: Vec<u64> = each.ok_or(Malformed)?.iter().collect();
            if values.len() == handles.len() { Ok(Values::Each(values)) } else { Err(Failure::Malformed) }
        } else if handles.iter().any(monitored) {
            Err(INVALID)
        } else {
            Ok(Values::All(all))
        }
    }

    /// The contexts or the queues in a list, which may not mix them. All of them are on one device.
    fn engines(&self, objects: &Objects, handles: U32List<'_>) -> Result<Vec<Engine>, Failure> {
        let engines: Vec<Engine> =
            handles.iter().map(|handle| objects.engine(handle)).collect::<Result<_, _>>()?;
        let first = engines.first().ok_or(INVALID)?;
        let same = engines.iter().all(|engine| {
            engine.is_queue() == first.is_queue() && engine.device().handle == first.device().handle
        });
        if same { Ok(engines) } else { Err(INVALID) }
    }

    /// The device to signal or wait on. Where the guest names none, it's the one that the first object is on.
    fn device_for(
        &self,
        objects: &mut Objects,
        named: u32,
        sync_objects: U32List<'_>,
    ) -> Result<Arc<Device>, Failure> {
        match sync_objects.iter().next() {
            Some(first) if named == 0 => Ok(Arc::clone(objects.device_of(first)?)),
            _ => self.device_or_own(objects, named),
        }
    }

    pub(super) fn signal(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        const FLAGS: usize = HEADER_SIZE + 4;
        const ONE_VALUE: usize = HEADER_SIZE + 16;
        const DEVICE: usize = HEADER_SIZE + 24;
        let ask = SignalSyncObject::parse(m)?;
        let flags = u32_at(m, FLAGS)?;
        if flags & !SIGNAL_FLAGS != 0 {
            return Err(NOT_SUPPORTED);
        }
        if ask.contexts.is_empty() {
            let device = self.device_for(objects, u32_at(m, DEVICE)?, ask.objects)?;
            let handles = objects.sync_object_list(ask.objects.iter(), device.handle)?;
            self.are_the_guests(objects, &handles)?;
            let values = self.values(objects, &handles, ask.values, 0)?;
            if ask.cpu_event.is_some() {
                return Err(INVALID);
            }
            let status = self.driver.signal_from_cpu(device.handle, &handles, values.each()?, flags)?;
            return out.set_status(status);
        }
        let engines = self.engines(objects, ask.contexts)?;
        let handles = objects.sync_object_list(ask.objects.iter(), engines[0].device().handle)?;
        self.are_the_guests(objects, &handles)?;
        if let Some(event) = ask.cpu_event {
            // Such a signal has nothing but the event.
            if !handles.is_empty() || engines.len() != 1 {
                return Err(INVALID);
            }
            return self.when_through(objects, &engines[0], Notice::WakeEvent { event, release: 0 }, out);
        }
        let values = self.values(objects, &handles, ask.values, u64_at(m, ONE_VALUE)?)?;
        let of = engine_handles(&engines);
        let status = if engines[0].is_queue() {
            self.driver.signal_from_queues(&of, &handles, values.each()?, flags)
        } else {
            self.driver.signal_from_gpu(&of, &handles, values.until(), flags)
        };
        out.set_status(status?)
    }

    /// Only a paging queue raises its own fence. What that says is what counts for whether a mapping is there.
    pub(super) fn are_the_guests(&self, objects: &Objects, handles: &[u32]) -> Handled {
        let of_a_queue =
            |handle: &&u32| objects.paging_queues.values().any(|queue| queue.sync_object == **handle);
        let Some(fence) = handles.iter().find(of_a_queue) else { return Ok(()) };
        self.say(format_args!("the fence {fence:#x} of a paging queue is only for that to raise"));
        Err(INVALID)
    }

    /// Tells the guest something once a context is through with what it got before.
    fn when_through(
        &self,
        objects: &mut Objects,
        engine: &Engine,
        notice: Notice,
        out: &mut Answered,
    ) -> Handled {
        let status = match engine {
            Engine::Context(context) => {
                self.then_tell(notice, |event| self.driver.wake_from_gpu(context.handle, event))
            }
            // Windows has no such call for a queue, so it's a fence of ours. Not yet tested on a card.
            Engine::Queue(queue) => {
                let point = self.next_point(objects, engine)?;
                let (device, fence) = (queue.context.device.handle, [point.fence]);
                self.then_tell(notice, |event| {
                    self.driver.wait_on_cpu(device, &fence, &[point.value], false, event)
                })
            }
        }?;
        out.set_status(status)
    }

    /// Has Windows set an event, and passes that on to the guest.
    fn then_tell(
        &self,
        notice: Notice,
        wait: impl FnOnce(std::os::windows::io::BorrowedHandle<'_>) -> Done,
    ) -> Result<Status, Failure> {
        if !self.waits.has_room() {
            return Err(Status::NO_MEMORY.into());
        }
        let no_event = |error: std::io::Error| {
            self.say(format_args!("no wait could be started: {error}"));
            Failure::from(Status::NO_MEMORY)
        };
        let event = Event::new().map_err(no_event)?;
        let status = wait(event.as_handle())?;
        let link = Arc::clone(&self.link);
        self.waits.when_set(event, move || link.notice(notice)).map_err(no_event)?;
        Ok(status)
    }

    pub(super) fn wait_on_cpu(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = WaitOnCpu::parse(m)?;
        let device = self.device_for(objects, first_handle(m)?, ask.objects)?;
        let handles = objects.sync_object_list(ask.objects.iter(), device.handle)?;
        let values = self.values(objects, &handles, Some(ask.values), 0)?;
        let values = values.each()?;
        let notice = Notice::WakeEvent { event: ask.event, release: u64::from(ask.release_event) };
        let status = self.then_tell(notice, |event| {
            self.driver.wait_on_cpu(device.handle, &handles, values, ask.wake_on_any, event)
        })?;
        out.set_status(status)
    }

    pub(super) fn wait_on_gpu(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = WaitOnGpu::parse(m)?;
        let engine = objects.engine(ask.queue_or_context)?;
        let handles = objects.sync_object_list(ask.objects.iter(), engine.device().handle)?;
        let first = ask.values.iter().next().unwrap_or(0);
        let values = self.values(objects, &handles, Some(ask.values), first)?;
        let status = match &engine {
            Engine::Context(context) => self.driver.wait_on_gpu(context.handle, &handles, values.until()),
            Engine::Queue(queue) => self.driver.wait_in_queue(queue.handle, &handles, values.each()?),
        }?;
        if let Values::Each(values) = &values {
            self.note_waits(objects, &engine, &handles, values);
        }
        out.set_status(status)
    }

    /// The guest's compositor waits for a frame. It gets the frame's token back once the context gets here.
    pub(super) fn present_token(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = PresentToken::parse(m)?;
        let engine = objects.engine(ask.context)?;
        self.when_through(objects, &engine, Notice::PresentDone { token: ask.token }, out)
    }
}

fn engine_handles(engines: &[Engine]) -> Vec<u32> {
    engines.iter().map(Engine::handle).collect()
}
