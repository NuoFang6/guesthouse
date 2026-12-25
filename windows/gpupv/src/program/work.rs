//! Contexts, hardware queues, and the work they get.

use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use guesthouse_messages::queue::{CreateContext, CreateHardwareQueue, SubmitToContext, SubmitToQueue};
use guesthouse_messages::sync::first_handle;
use guesthouse_messages::wire::{Malformed, U32List, i32_at, set_u32, u8_at, u32_at, u64_at};
use guesthouse_messages::{HEADER_SIZE, Status};
use windows_sys::Wdk::Graphics::Direct3D as d3d;

use super::{Answered, Failure, Handled, INVALID, NOT_SUPPORTED, Session, own};
use crate::driver::{NewContext, Submission};
use crate::fences::at_page_start;
use crate::goods::Goods;
use crate::objects::{Allocation, Changer, Context, Device, Engine, HardwareQueue, Objects, lock};
use crate::vendor::Ring;

/// A device that was given up gets no more work.
fn refuse_given_up(device: &Device) -> Handled {
    if device.given_up.load(Ordering::Relaxed) { Err(INVALID) } else { Ok(()) }
}

/// The host's number of the allocation on this device that all of a ring is in, by where that is mapped.
fn allocation_of(objects: &Objects, ring: &Ring, device: u32) -> Option<u32> {
    let (handle, memory) = objects.runs.allocation_at(ring.address, ring.bytes)?;
    let its = objects.allocations.get(&handle).filter(|one| one.device == device);
    // Another allocation may have the number by now.
    its.and_then(Allocation::host_memory).is_some_and(|its| Arc::ptr_eq(its, &memory)).then_some(handle)
}

/// Notes on its device that a context or a queue is gone.
fn note_end(device: &Device, has_worked: &AtomicBool) {
    if has_worked.load(Ordering::Relaxed) {
        *lock(&device.worked_until) = Some(Instant::now());
    }
}

/// A context's flags: it draws nothing, has first contents, only syncs, has hardware queues, and gets no help
/// from the kernel driver.
const CONTEXT_FLAGS: u32 = 0b11_1011;
/// And the one that turns the card's time limit off. The limit stays on for a guest.
const NO_TIME_LIMIT: u32 = 0x4;
/// The same for a hardware queue.
const QUEUE_NO_TIME_LIMIT: u32 = 0x1;
/// Signals and waits for many queues at once leave out one with these. Direct3D 12 makes some of its queues so.
const QUEUE_NO_BROADCASTS: u32 = 0x2 | 0x4;

/// How many places among the fences Windows takes for itself for each hardware queue.
const QUEUE_GAP: usize = 2;

/// Draws nothing, and works without the kernel driver's help.
const SUBMIT_FLAGS: u32 = 0b101;
/// The work is a frame for the compositor, which waits for a token. The token is the guest kernel's and the
/// guest's compositor gets it by a message of its own, so the host hears of neither.
const SUBMIT_FOR_COMPOSITOR: u32 = 0b010;

/// Where addresses end that a card can reach.
const ADDRESSES_END: u64 = 1 << 48;

/// As many as Windows gives the same work to at once.
pub(super) const MOST_CONTEXTS: usize = 64;

/// The contexts that a message submits work to.
pub(super) fn contexts_of(m: &[u8]) -> Result<U32List<'_>, Malformed> {
    const COUNT: usize = HEADER_SIZE + offset_of!(d3d::D3DKMT_SUBMITCOMMAND, BroadcastContextCount);
    const CONTEXTS: usize = HEADER_SIZE + offset_of!(d3d::D3DKMT_SUBMITCOMMAND, BroadcastContext);
    let count = u32_at(m, COUNT)? as usize;
    if count > MOST_CONTEXTS { Err(Malformed) } else { U32List::at(m, CONTEXTS, count) }
}

/// Private data of the length that the message gives. All of it has to be there.
fn private_data(m: &[u8], at: usize, size: usize) -> Result<&[u8], Failure> {
    let end = at.checked_add(size).ok_or(Malformed)?;
    Ok(m.get(at..end).ok_or(Malformed)?)
}

/// How many of a screen's surfaces one piece of work can name.
const MOST_PRIMARIES: usize = 16;

/// Whether commands are somewhere that a card can reach.
fn check_commands(address: u64, length: u32) -> Handled {
    let end = address.checked_add(u64::from(length));
    if end.is_some_and(|end| end <= ADDRESSES_END) { Ok(()) } else { Err(INVALID) }
}

impl Session {
    pub(super) fn create_context(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        const DEVICE: usize = HEADER_SIZE + 4;
        const ENGINES: usize = HEADER_SIZE + 12;
        const FLAGS: usize = HEADER_SIZE + 16;
        let ask = CreateContext::parse(m)?;
        let private = private_data(m, CreateContext::PRIVATE, ask.private_size)?;
        let device = Arc::clone(objects.device(u32_at(m, DEVICE)?)?);
        let (engines, flags) = (u32_at(m, ENGINES)?, u32_at(m, FLAGS)?);
        if ask.node >= self.card.engines || engines > 1 {
            return Err(INVALID);
        }
        if flags & !(CONTEXT_FLAGS | NO_TIME_LIMIT) != 0 {
            self.say(format_args!("a context with flags {flags:#x} was refused"));
            return Err(NOT_SUPPORTED);
        }
        let form = format!(
            "a context on engine {} of set {engines:#x} with flags {flags:#x}, hint {:#x} and {} bytes for the driver",
            ask.node,
            ask.client_hint,
            private.len()
        );
        let named = self.rules.context(private, &|what| self.passed_on(what)).map_err(|why| {
            self.say(format_args!("{form} was refused: {why}"));
            INVALID
        })?;
        let more = if private.is_empty() { self.rules.flags_without_data() & !flags } else { 0 };
        if more != 0 {
            self.say_once(format!(
                "{form} gets the flags {more:#x} besides, as the driver makes none without"
            ));
        }
        let mut ours = private.to_vec();
        self.own.put(&mut ours, named).map_err(|why| {
            self.say(format_args!("{form} was refused, as there are no events for it: {why}"));
            Status::NO_MEMORY
        })?;
        let client =
            if more == 0 { self.known_client(ask.client_hint) } else { d3d::D3DKMT_CLIENTHINT_UNKNOWN };
        let taken = self.take(Goods::Queues, 1)?;
        // Said before the driver is asked: if it ends this process, the log's last line has what it was given.
        self.say_once(format!("{form}: asked for"));
        let made = self.driver.create_context(NewContext {
            device: device.handle,
            node: ask.node,
            engines,
            flags: flags & !NO_TIME_LIMIT | more,
            client,
            private_data: ours.clone(),
        });
        self.say_once(match &made {
            Ok(_) => format!("{form}: made"),
            Err(why) => format!("{form}: failed with {:#x}", why.0),
        });
        let (handle, mut answer) = made?;
        if own::put_back(&mut answer, &ours, private, named) {
            self.say_once("the card's driver has changed what a context names of its program's".into());
        }
        ask.answer(m, handle, &mut out.bytes);
        out.bytes[CreateContext::PRIVATE..][..answer.len()].copy_from_slice(&answer);
        let context = Context {
            device,
            handle,
            serial: objects.serial(),
            has_worked: false.into(),
            order: Mutex::default(),
            points: Mutex::default(),
            backlog: Mutex::default(),
            taken,
        };
        objects.contexts.insert(handle, Arc::new(context));
        Ok(())
    }

    /// A guest's driver may wait for one of these.
    pub(super) fn look_at_events(&self) {
        for which in self.own.signaled() {
            self.say_once(format!(
                "the card's driver has signaled event {which} of a context, and the guest isn't told"
            ));
        }
    }

    /// Which kind of program a context is for, by Windows' own numbers. A guest may be newer than this PC and have one
    /// more. It works without, so the driver is told that nobody knows, and not a number that it may not expect.
    fn known_client(&self, hint: u32) -> d3d::D3DKMT_CLIENTHINT {
        let known = (d3d::D3DKMT_CLIENTHINT_UNKNOWN..d3d::D3DKMT_CLIENTHINT_MAX).contains(&(hint as i32));
        if !known {
            self.say_once(format!("a context is for a kind of program that isn't known, {hint:#x}"));
        }
        if known { hint as i32 } else { d3d::D3DKMT_CLIENTHINT_UNKNOWN }
    }

    pub(super) fn destroy_context(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let context = Arc::clone(objects.context(first_handle(m)?)?);
        self.let_change(objects, vec![Changer::Context(context)]);
        let gone = objects.contexts.remove(&first_handle(m)?).ok_or(INVALID)?;
        // Its queues go first, or Windows would take them along while the guest still sees their fences.
        let queues = objects.queues.extract_if(|_, queue| queue.context.handle == gone.handle);
        for (_, queue) in queues {
            objects.queue_fences.remove(&queue.sync_object);
            note_end(&gone.device, &queue.has_worked);
        }
        note_end(&gone.device, &gone.has_worked);
        self.look_at_events();
        out.set_status(Status::SUCCESS)
    }

    pub(super) fn set_context_priority(
        &self,
        objects: &mut Objects,
        m: &[u8],
        out: &mut Answered,
    ) -> Handled {
        /// As far as a program may go among its own.
        const MOST: i32 = 7;
        let context = objects.context(first_handle(m)?)?.handle;
        let priority = i32_at(m, HEADER_SIZE + 4)?;
        let is_among_its_own = u8_at(m, HEADER_SIZE + 8)? != 0;
        if is_among_its_own && !(-MOST..=MOST).contains(&priority) {
            return Err(INVALID);
        }
        // The other kind counts against every program of the PC's, and the guest's compositor may ask for it. The
        // host's programs aren't the guest's to overtake, so that one counts among the program's own as well.
        out.set_status(self.driver.set_context_priority(context, priority.clamp(-MOST, MOST))?)
    }

    pub(super) fn submit_to_context(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        type Block = d3d::D3DKMT_SUBMITCOMMAND;
        const FLAGS: usize = HEADER_SIZE + offset_of!(Block, Flags);
        const TOKEN: usize = HEADER_SIZE + offset_of!(Block, PresentHistoryToken);
        const PRIVATE_SIZE: usize = HEADER_SIZE + offset_of!(Block, PrivateDriverDataSize);
        const PRIMARY_COUNT: usize = HEADER_SIZE + offset_of!(Block, NumPrimaries);
        const PRIMARIES: usize = HEADER_SIZE + offset_of!(Block, WrittenPrimaries);
        const HISTORY_COUNT: usize = HEADER_SIZE + offset_of!(Block, NumHistoryBuffers);
        const LISTS: usize = HEADER_SIZE + size_of::<Block>();

        let ask = SubmitToContext::parse(m)?;
        let list = |count_at: usize, at: usize, most: usize| {
            let count = u32_at(m, count_at)? as usize;
            if count > most { Err(Malformed) } else { U32List::at(m, at, count) }
        };
        let contexts: Vec<u32> = contexts_of(m)?.iter().collect();
        let device = objects.context(ask.context)?.device.handle;
        for &context in &contexts {
            if objects.context(context)?.device.handle != device {
                return Err(INVALID);
            }
        }
        if contexts.is_empty() {
            return Err(INVALID);
        }
        refuse_given_up(&objects.context(ask.context)?.device)?;
        // On the host none of these is a screen's surface, so Windows isn't told which this work writes.
        objects.host_allocations(list(PRIMARY_COUNT, PRIMARIES, MOST_PRIMARIES)?.iter(), device)?;
        let history = list(HISTORY_COUNT, LISTS, m.len())?;
        let history = objects.host_allocations(history.iter(), device)?;
        let private = private_data(m, LISTS + 4 * history.len(), u32_at(m, PRIVATE_SIZE)? as usize)?;
        let flags = u32_at(m, FLAGS)?;
        u64_at(m, TOKEN)?;
        if flags & !(SUBMIT_FLAGS | SUBMIT_FOR_COMPOSITOR) != 0 {
            self.say(format_args!("work with flags {flags:#x} was refused"));
            return Err(NOT_SUPPORTED);
        }
        check_commands(ask.commands, ask.commands_length)?;
        let odd = |what| self.passed_on(what);
        self.rules
            .submission(private, ask.commands, &odd)
            .map_err(|why| self.refuse_work(ask.context, why))?;
        if self.hold_back(objects, ask.context, (ask.commands, ask.commands_length), private) {
            return out.set_status(Status::SUCCESS);
        }
        for &context in &contexts {
            let context = Arc::clone(objects.context(context)?);
            context.has_worked.store(true, Ordering::Relaxed);
            self.wait_for_changes(objects, &Engine::Context(context));
        }
        let status = self.driver.submit(Submission {
            commands: ask.commands,
            commands_length: ask.commands_length,
            flags: flags & SUBMIT_FLAGS,
            present_token: 0,
            contexts: &contexts,
            primaries: &[],
            history: &history,
            private_data: private.to_vec(),
        })?;
        out.set_status(status)
    }

    fn refuse_work(&self, queue: u32, why: crate::vendor::Why) -> Failure {
        self.say(format_args!("work for {queue:#x} was refused: {why}"));
        INVALID
    }

    pub(super) fn create_hardware_queue(
        &self,
        objects: &mut Objects,
        m: &[u8],
        out: &mut Answered,
    ) -> Handled {
        const FLAGS: usize = HEADER_SIZE + 0x24;
        const STATUS: usize = HEADER_SIZE;
        let ask = CreateHardwareQueue::parse(m)?;
        let flags = u32_at(m, FLAGS)?;
        let private = private_data(m, CreateHardwareQueue::PRIVATE, ask.private_size)?;
        let context = Arc::clone(objects.context(ask.context)?);
        if flags & !(QUEUE_NO_TIME_LIMIT | QUEUE_NO_BROADCASTS) != 0 {
            self.say(format_args!("a hardware queue with flags {flags:#x} was refused"));
            return Err(NOT_SUPPORTED);
        }
        let refuse = |why| {
            self.say(format_args!("a hardware queue was refused: {why}"));
            NOT_SUPPORTED
        };
        let ring = self.rules.hardware_queue(private, &|what| self.passed_on(what)).map_err(refuse)?;
        let mut ours = private.to_vec();
        let handle = allocation_of(objects, &ring, context.device.handle)
            .ok_or_else(|| refuse("no allocation of its device's is where its ring is".into()))?;
        let guests = u32_at(private, ring.named_at)?;
        let same = if guests == handle { "the same number" } else { "another number" };
        self.say_once(format!("the allocation of a hardware queue's ring has {same} in the guest"));
        set_u32(&mut ours, ring.named_at, handle);
        // The card's driver would read the queue's data as it makes one, and nothing would ever raise its fence.
        if self.limits.hold_work {
            self.say_once("a hardware queue was refused, as work is held back".into());
            return Err(NOT_SUPPORTED);
        }
        let taken = self.take(Goods::Queues, 1)?;
        let driver = &self.driver;
        let (queue, address, fillers) = at_page_start(
            &context.device,
            &self.purse,
            QUEUE_GAP,
            || {
                // A fresh copy for each try, as the driver writes its answer over it.
                let queue = driver.create_hardware_queue(
                    context.handle,
                    flags & QUEUE_NO_BROADCASTS,
                    ours.clone(),
                )?;
                let address = queue.fence.address;
                Ok((queue, address))
            },
            |queue| {
                if let Err(why) = driver.destroy_hardware_queue(queue.handle) {
                    context.device.keep("a hardware queue", why, self.purse.take(Goods::Queues, 1));
                }
            },
        )?;
        let mut made = HardwareQueue {
            handle: queue.handle,
            sync_object: queue.sync_object,
            shown: None,
            has_worked: false.into(),
            order: Mutex::default(),
            points: Mutex::default(),
            backlog: Mutex::default(),
            fillers,
            context,
            taken,
        };
        let shown = self.show_fence(address)?;
        let at = shown.at();
        made.shown = Some(shown);
        ask.begin_answer(m, &mut out.bytes);
        out.bytes[CreateHardwareQueue::PRIVATE..][..queue.private_data.len()]
            .copy_from_slice(&queue.private_data);
        set_u32(&mut out.bytes, CreateHardwareQueue::PRIVATE + ring.named_at, guests);
        let gpu_address = queue.fence.gpu_address;
        CreateHardwareQueue::finish_answer(queue.handle, queue.sync_object, at, gpu_address, &mut out.bytes);
        set_u32(&mut out.bytes, STATUS, Status::SUCCESS.0);
        objects.queue_fences.insert(queue.sync_object, made.context.device.handle);
        objects.queues.insert(queue.handle, Arc::new(made));
        Ok(())
    }

    pub(super) fn destroy_hardware_queue(
        &self,
        objects: &mut Objects,
        m: &[u8],
        out: &mut Answered,
    ) -> Handled {
        let gone = objects.queues.remove(&first_handle(m)?).ok_or(INVALID)?;
        objects.queue_fences.remove(&gone.sync_object);
        note_end(&gone.context.device, &gone.has_worked);
        out.set_status(Status::SUCCESS)
    }

    pub(super) fn submit_to_hardware_queue(
        &self,
        objects: &mut Objects,
        m: &[u8],
        out: &mut Answered,
    ) -> Handled {
        type Block = d3d::D3DKMT_SUBMITCOMMANDTOHWQUEUE;
        const PRIVATE_SIZE: usize = HEADER_SIZE + offset_of!(Block, PrivateDriverDataSize);
        const PRIMARY_COUNT: usize = HEADER_SIZE + offset_of!(Block, NumPrimaries);
        const LISTS: usize = HEADER_SIZE + size_of::<Block>();
        let ask = SubmitToQueue::parse(m)?;
        let queue = objects.queues.get(&ask.queue).ok_or(INVALID)?;
        refuse_given_up(&queue.context.device)?;
        // On the host none of these is a screen's surface, so Windows isn't told which this work writes.
        let count = u32_at(m, PRIMARY_COUNT)? as usize;
        if count > MOST_PRIMARIES {
            return Err(Malformed.into());
        }
        objects.host_allocations(U32List::at(m, LISTS, count)?.iter(), queue.context.device.handle)?;
        let private = private_data(m, LISTS + 4 * count, u32_at(m, PRIVATE_SIZE)? as usize)?;
        check_commands(ask.commands, ask.commands_length)?;
        self.rules
            .queue_submission(private, &|what| self.passed_on(what))
            .map_err(|why| self.refuse_work(ask.queue, why))?;
        let (commands, queue) = ((ask.commands, ask.commands_length), queue.handle);
        // Only the card raises this queue's fence, so nothing raises it for work that is held back.
        if self.hold_back(objects, queue, commands, private) {
            return out.set_status(Status::SUCCESS);
        }
        let its = Arc::clone(&objects.queues[&queue]);
        its.has_worked.store(true, Ordering::Relaxed);
        self.wait_for_changes(objects, &Engine::Queue(its));
        let status =
            self.driver.submit_to_hardware_queue(queue, ask.fence_value, commands, private.to_vec())?;
        out.set_status(status)
    }
}
