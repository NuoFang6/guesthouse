//! One guest program on the card: takes each of its messages, checks it, and makes the call it stands for.
//!
//! A handle that the guest sends is looked up here first, by its kind. What isn't this program's never gets to
//! Windows. Each block for Windows is made anew from the fields that were read, so a field that nobody looked
//! at can't get there either. Two things go on as data: what is for the card's driver, which `crate::vendor`
//! checks and holds to a size, and what Direct3D keeps with a resource for whoever opens it, which is as long
//! as its message allows.

mod adapter;
mod addresses;
mod allocations;
mod backlog;
mod failure;
mod health;
mod held;
mod models;
mod notes;
mod own;
mod paging;
mod points;
mod questions;
mod runs;
mod screenless;
mod shared;
pub(crate) mod sizes;
mod staging;
mod stands;
mod start;
pub(crate) mod sync;
mod trail;
mod updates;
mod work;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use guesthouse_messages::queue::{CopyToStaging, DriverEscape};
use guesthouse_messages::standard::DescribeStandard;
use guesthouse_messages::wire::{align_up, pad_to, put_u32};
use guesthouse_messages::{Command, Malformed, MessageHeader, Status, indirect};

use crate::ProgramId;
use crate::driver::{Driver, Share};
use crate::goods::{Goods, Purse, Taken};
use crate::guest::GuestMemory;
use crate::link::{Behind, Link};
use crate::objects::{Objects, Refused, lock};
use crate::picture::{Gpu, Picture, Reply};
use crate::vendor::Rules;
use crate::waits::Waits;

pub use adapter::Card;
pub use failure::answer as refusal;
pub use health::Health;
pub use held::Mapped;
pub use notes::Noted;
pub use paging::{Order, Told};
pub use runs::{Change, Cost, Runs};
pub use trail::Trail;

/// A message of the guest's, and what the VMM adds to it.
pub struct Asked<'a> {
    pub message: &'a [u8],
    /// The guest said that it is Linux.
    pub linux: bool,
    /// The number to share an object by, if this message makes one that is shared.
    pub number: u32,
    /// What another program shares by the number in this message.
    pub given: Option<&'a Share>,
}

/// What goes back.
pub struct Answered {
    pub bytes: Vec<u8>,
    pub sharing: Sharing,
}

/// What a message did about shared objects. The VMM counts how often each number is used.
#[derive(Default)]
pub enum Sharing {
    #[default]
    None,
    /// This can be opened by the number that came with the message, which is in use from now on.
    Offered(Share, Behind),
    /// What was given is in use from now on.
    Opened,
}

/// Why a message isn't done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    Malformed,
    /// Refused here, or by Windows. The guest is told this.
    Status(Status),
}

impl From<Malformed> for Failure {
    fn from(_: Malformed) -> Self {
        Self::Malformed
    }
}

impl From<Refused> for Failure {
    fn from(refused: Refused) -> Self {
        Self::Status(refused.0)
    }
}

impl From<Status> for Failure {
    fn from(status: Status) -> Self {
        Self::Status(status)
    }
}

impl Failure {
    fn status(self) -> Status {
        match self {
            Self::Malformed => Status::INVALID_PARAMETER,
            Self::Status(status) => status,
        }
    }
}

type Handled = Result<(), Failure>;

const NOT_SUPPORTED: Failure = Failure::Status(Status::NOT_SUPPORTED);
const INVALID: Failure = Failure::Status(Status::INVALID_PARAMETER);

/// `Command` has no name for this one, as the Linux host doesn't answer it.
const GET_DEVICE_STATE: Command = Command::Unknown(28);

/// Escapes are padded to this in the answer.
const ESCAPE_ALIGN: u64 = 8;

/// So many lines for the log are enough to see what is wrong.
const MOST_LINES: u32 = 500;

/// And this many of what is said once, so that they leave room for the others.
const MOST_ODD: usize = 200;

/// What all of a program's threads use. The picture's part sees it as [`Gpu`].
pub struct Session {
    driver: Driver,
    card: Card,
    rules: Box<dyn Rules>,
    link: Arc<dyn Link>,
    program: ProgramId,
    /// It needs the driver's files for 32 bits.
    is_32_bit: bool,
    /// Only the guest's kernel has it.
    guest: Option<GuestMemory>,
    limits: Limits,
    purse: Arc<Purse>,
    waits: Waits,
    /// It has waited for the card to get on, and nothing came of it.
    is_stuck: AtomicBool,
    models: models::Models,
    objects: Mutex<Objects>,
    lines: AtomicU32,
    /// How often it was looked whether a device that is to be flushed was through.
    flushes: AtomicU32,
    tally: Mutex<paging::Tally>,
    /// What [`Session::say_once`] has said.
    odd: Mutex<BTreeSet<String>>,
    /// Sizes that the log has, with how much the processor sees there.
    sizes: Mutex<BTreeSet<(Option<u64>, u64)>>,
    start: start::Start,
    own: own::Own,
    pen: Arc<notes::Pen>,
}

/// What a program may not do, by the wish of whoever started the guest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// Its work is written down and not done.
    pub hold_work: bool,
}

/// What a program starts with.
pub struct Setup {
    pub driver: Driver,
    pub card: Card,
    pub program: ProgramId,
    pub is_32_bit: bool,
    pub link: Arc<dyn Link>,
    /// Only for the guest's kernel.
    pub guest: Option<GuestMemory>,
    pub limits: Limits,
}

/// A program, from its first message to its last.
pub struct Program {
    session: Arc<Session>,
    picture: Box<dyn Picture>,
}

impl Program {
    pub fn new(setup: Setup, start_picture: impl FnOnce(Arc<dyn Gpu>) -> Box<dyn Picture>) -> Self {
        let Setup { driver, card, program, is_32_bit, link, guest, limits } = setup;
        let session = Arc::new(Session {
            driver,
            rules: card.vendor.rules(card.family),
            card,
            purse: Purse::new(Arc::clone(&link)),
            link,
            program,
            is_32_bit,
            guest,
            limits,
            waits: Waits::default(),
            is_stuck: false.into(),
            models: Default::default(),
            objects: Mutex::default(),
            lines: AtomicU32::new(0),
            flushes: AtomicU32::new(0),
            tally: Mutex::default(),
            odd: Mutex::default(),
            sizes: Mutex::default(),
            start: start::Start::of(program),
            own: own::Own::default(),
            pen: Arc::new(notes::Pen::new(program)),
        });
        let picture = start_picture(Arc::clone(&session) as Arc<dyn Gpu>);
        Self { session, picture }
    }

    /// Answers a message. `give` is called once, mostly before this returns. For a message about the picture it
    /// may be later, on another thread.
    pub fn answer(&mut self, asked: &Asked<'_>, give: impl FnOnce(Answered) + Send + 'static) {
        let Some(header) = MessageHeader::parse(asked.message) else {
            return give(Answered::status(Status::NOT_SUPPORTED));
        };
        let asks = self.session.start.asks(header.command, asked.message);
        let session = Arc::clone(&self.session);
        let give = move |answered: Answered| {
            if let Some(asks) = asks {
                session.start.note(format!("{asks}, {} back", answered.bytes.len()));
            }
            give(answered);
        };
        let refuse = |failure: Failure| self.session.refused(header.command, asked.message, failure);
        match header.command {
            // These three may go to the picture's part, which must not find the tables locked.
            Command::DescribeStandardAllocation => match DescribeStandard::parse(asked.message) {
                Err(malformed) => give(refuse(malformed.into())),
                Ok(ask) => give(match self.picture.describe(&ask.surface()) {
                    Some(data) => {
                        let mut answered = Answered::default();
                        ask.answer(Some(&data), &mut answered.bytes);
                        answered
                    }
                    None => refuse(NOT_SUPPORTED),
                }),
            },
            Command::CopyToStaging => match self.session.copy_to_staging(asked.message) {
                Err(failure) => give(refuse(failure)),
                Ok(copy) => self.picture.finished(
                    copy,
                    Reply::new(move |status: Option<Status>| {
                        give(Answered::status(status.unwrap_or(Status::UNSUCCESSFUL)));
                    }),
                ),
            },
            Command::DriverEscape => match DriverEscape::parse(asked.message) {
                Err(malformed) => give(refuse(malformed.into())),
                Ok(escape) if indirect::is_ours(escape.data) => {
                    let mut data = escape.data.to_vec();
                    pad_to(&mut data, align_up(escape.size as u64, ESCAPE_ALIGN) as usize);
                    // One that makes no sense goes back as it came, which the driver takes as no host.
                    let Ok(request) = indirect::Request::parse(escape.data) else {
                        return give(Answered { bytes: data, sharing: Sharing::None });
                    };
                    let reply = Reply::new(move |reply: Option<indirect::Reply>| {
                        if let Some(reply) = reply {
                            reply.write_over(&mut data);
                        }
                        give(Answered { bytes: data, sharing: Sharing::None });
                    });
                    self.picture.driver_says(request, reply);
                }
                Ok(escape) => give(self.session.driver_escape(asked.message, &escape).unwrap_or_else(refuse)),
            },
            command if addresses::names_no_queue(command, asked.message) => {
                self.session.page_by_own_queue(command, asked.message, give);
            }
            command => {
                let mut answered = Answered::default();
                give(match self.session.carry_out(command, asked, &mut answered) {
                    Ok(()) => answered,
                    Err(failure) => refuse(failure),
                });
            }
        }
    }

    /// Gives back all that the program had, but for what the picture's part still holds.
    pub fn end(&self) {
        self.session.end();
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.end();
    }
}

impl Default for Answered {
    fn default() -> Self {
        Self { bytes: Vec::new(), sharing: Sharing::None }
    }
}

impl Answered {
    /// An answer that is a status alone. Where the guest expects more, one this short fails the call.
    pub fn status(status: Status) -> Self {
        let mut answered = Self::default();
        put_u32(&mut answered.bytes, status.0);
        answered
    }

    fn set_status(&mut self, status: Status) -> Handled {
        self.bytes.clear();
        put_u32(&mut self.bytes, status.0);
        Ok(())
    }
}

impl Session {
    /// A line for the log, up to a number of them.
    fn say(&self, what: fmt::Arguments<'_>) {
        let before = self.lines.fetch_add(1, Ordering::Relaxed);
        if before < MOST_LINES {
            eprintln!("guesthouse-gpu-program: {:#x}: {what}", self.program.0);
        } else if before == MOST_LINES {
            eprintln!("guesthouse-gpu-program: {:#x}: says no more", self.program.0);
        }
    }

    /// Notes data for the card's driver that has more than the usual fields.
    fn passed_on(&self, what: String) {
        self.say_once(format!("seen in data for the card's driver: {what}"));
    }

    /// For what a program does over and over.
    fn say_once(&self, what: String) {
        let mut odd = lock(&self.odd);
        if odd.len() < MOST_ODD && !odd.contains(&what) {
            self.say(format_args!("{what}"));
            odd.insert(what);
        }
    }

    /// Some of what this program may have only so much of, for what is about to be made. If there is no more, the
    /// VMM's log says how much there was.
    fn take(&self, goods: Goods, amount: usize) -> Result<Taken, Status> {
        self.purse.take(goods, amount as u64).ok_or(Status::NO_MEMORY)
    }

    fn refused(&self, command: Command, message: &[u8], failure: Failure) -> Answered {
        let status = failure.status();
        let why = if failure == Failure::Malformed { ", its sizes don't fit" } else { "" };
        let what = format!("{command:?} failed with {:#x}{why}", status.0);
        // The first tells it all, and the others would leave no room in the VMM's log for what comes next.
        match command {
            Command::DestroySyncObject | Command::DestroyPagingQueue => self.say_once(what),
            _ => self.say(format_args!("{what}")),
        }
        Answered { bytes: failure::answer(command, message, status), sharing: Sharing::None }
    }

    fn dispatch(&self, command: Command, asked: &Asked<'_>, out: &mut Answered) -> Handled {
        let m = asked.message;
        let objects = &mut *lock(&self.objects);
        match command {
            Command::OpenAdapter => guesthouse_messages::adapter::open_adapter(m, &mut out.bytes)?,
            Command::GetAdapterIdentity => self.adapter_identity(out),
            Command::QueryAdapter => self.query_adapter(asked, out)?,
            Command::QueryDriverCaps => self.driver_caps(m, out)?,
            Command::DescribeNode => self.describe_node(asked, out)?,
            Command::QueryVideoMemory => self.video_memory(m, out)?,
            Command::ChangeVideoMemoryReservation => self.change_reservation(m, out)?,
            Command::IsFeatureEnabled | Command::IsFeatureEnabledGlobal => {
                use guesthouse_messages::feature;
                feature::answer(feature::asked(m)?, &mut out.bytes);
            }
            // How many, then the status.
            Command::GetRegistryKeys => {
                put_u32(&mut out.bytes, 0);
                put_u32(&mut out.bytes, Status::SUCCESS.0);
            }
            Command::QueryClockCalibration => self.clocks(m, out)?,
            Command::GetContextSchedulingPriority => {
                put_u32(&mut out.bytes, Status::SUCCESS.0);
                put_u32(&mut out.bytes, 0);
            }

            Command::CreateDevice => self.create_device(objects, m, out)?,
            Command::DestroyDevice => self.destroy_device(objects, m, out)?,
            Command::FlushDevice => self.flush_device(objects, m, out)?,
            GET_DEVICE_STATE => self.device_state(objects, m, out)?,
            Command::MarkDeviceFailed => self.mark_device_failed(objects, m, out)?,
            Command::SetQueuedLimit => self.queued_limit(objects, m, out)?,

            Command::CreateAllocation => self.create_allocation(objects, asked, out)?,
            Command::DestroyAllocation => self.destroy_allocation(objects, m, out)?,
            Command::SetGuestPages => self.set_guest_pages(objects, m, false, out)?,
            // The VMM has put the numbers in it.
            Command::SetGuestPageList => self.set_guest_pages(objects, m, true, out)?,
            Command::LockForCpu => self.lock_for_cpu(objects, m, out)?,
            Command::OfferAllocations => self.offer(objects, m, out)?,
            Command::ReclaimAllocations => self.reclaim(objects, m, out)?,
            Command::SetAllocationPriority => self.set_priority(objects, m, out)?,
            Command::GetAllocationPriority => self.priority(objects, m, out)?,
            Command::UpdateAllocationProperty => self.update_property(objects, m, out)?,
            Command::OpenResource => self.open_resource(objects, asked, out)?,

            Command::CreatePagingQueue => self.create_paging_queue(objects, m, out)?,
            Command::DestroyPagingQueue => self.destroy_paging_queue(objects, m, out)?,
            Command::MakeResident => self.make_resident(objects, m, out)?,
            Command::Evict => self.evict(objects, m, out)?,
            Command::ReserveGpuAddresses => self.reserve_addresses(objects, m, out)?,
            Command::MapGpuAddresses => self.map_addresses(objects, m, out)?,
            Command::UpdateGpuAddresses => self.update_addresses(objects, m, out)?,
            Command::FreeGpuAddresses => self.free_addresses(objects, m, out)?,

            Command::CreateContext => self.create_context(objects, m, out)?,
            Command::DestroyContext => self.destroy_context(objects, m, out)?,
            Command::SetContextPriority => self.set_context_priority(objects, m, out)?,
            Command::SubmitToContext => self.submit_to_context(objects, m, out)?,
            Command::CreateHardwareQueue => self.create_hardware_queue(objects, m, out)?,
            Command::DestroyHardwareQueue => self.destroy_hardware_queue(objects, m, out)?,
            Command::SubmitToHardwareQueue => self.submit_to_hardware_queue(objects, m, out)?,

            Command::CreateSyncObject => self.create_sync_object(objects, asked, out)?,
            Command::OpenSyncObject => self.open_sync_object(objects, asked, out)?,
            Command::DestroySyncObject => self.destroy_sync_object(objects, m, out)?,
            Command::CreateSharedObject => self.create_shared_object(objects, asked, out)?,
            Command::SignalSyncObject => self.signal(objects, m, out)?,
            Command::SignalSharedFence => self.signal_shared_fence(objects, asked, out)?,
            Command::SignalFence => self.signal_fence(objects, asked, out)?,
            Command::WaitOnCpu => self.wait_on_cpu(objects, m, out)?,
            Command::WaitOnGpu => self.wait_on_gpu(objects, m, out)?,
            Command::PresentToken => self.present_token(objects, m, out)?,

            Command::DestroyProcess => {
                self.clear(objects);
                out.set_status(Status::SUCCESS)?;
            }
            // A lock is kept for the allocation's life. Nothing else in here has anything to do on the host.
            Command::UnlockForCpu
            | Command::CloseAdapter
            | Command::StopAdapter
            | Command::FlushAdapter
            | Command::FlushHeapTransitions
            | Command::SetFlipFenceValue
            | Command::IsSyncObjectSignaled => out.set_status(Status::SUCCESS)?,
            _ => return Err(NOT_SUPPORTED),
        }
        Ok(())
    }

    /// What the picture's part is to copy. It reads the rectangles, and checks them, itself.
    fn copy_to_staging(&self, message: &[u8]) -> Result<CopyToStaging, Failure> {
        let copy = CopyToStaging::parse(message)?;
        let objects = lock(&self.objects);
        objects.engine(copy.context)?;
        let known = [copy.source, copy.target].iter().all(|one| objects.allocations.contains_key(one));
        if known { Ok(copy) } else { Err(INVALID) }
    }

    fn end(&self) {
        self.clear(&mut lock(&self.objects));
    }

    /// Gives everything back. Each device is looked at before its contexts go and after, as when it goes alone.
    fn clear(&self, objects: &mut Objects) {
        self.look_at_devices(objects);
        self.look_at_events();
        self.say_tally();
        let devices: Vec<u32> = objects.devices.keys().copied().collect();
        for device in devices {
            if let Some(gone) = objects.forget_device(device) {
                self.look_at(objects, &gone);
            }
        }
        if let Some(own) = objects.own_device.take() {
            objects.forget_what_is_on(own.handle);
            self.look_at(objects, &own);
        }
        // Once more, for what the driver has signaled as they went.
        self.look_at_events();
        // Allocations in the guest's memory, which are on no device of Windows'.
        objects.allocations.clear();
        objects.resources.clear();
        objects.runs = Runs::default();
        objects.never_done.clear();
        objects.trail = Trail::default();
        let nowhere = std::mem::take(&mut objects.nowhere);
        for (base, (bytes, _taken)) in std::mem::take(&mut objects.reserved).into_iter().chain(nowhere) {
            let _ = self.driver.free_addresses(self.card.adapter, base, bytes);
        }
    }
}

#[cfg(test)]
mod tests;
