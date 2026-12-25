//! The card itself, and devices on it.

use guesthouse_messages::adapter::{
    AdapterQuery, CapsQuery, IdentityAnswer, adapter_identity, driver_caps, node_of,
};
use guesthouse_messages::address::{ReservationRequest, memory_answer};
use guesthouse_messages::queue::{DriverEscape, QueuedLimit, clock_answer};
use guesthouse_messages::registry::{RegistryName, RegistryQuery, TYPE_NUMBER, TYPE_STRING_LIST};
use guesthouse_messages::sync::first_handle;
use guesthouse_messages::wire::{align_up, pad_to, put_u32, put_u64, set_u32, u32_at, u64_at};
use guesthouse_messages::{HEADER_SIZE, Status};
use windows_sys::Wdk::Graphics::Direct3D as d3d;

use super::{
    Answered, Asked, ESCAPE_ALIGN, Failure, Handled, INVALID, NOT_SUPPORTED, Session, questions, screenless,
};
use crate::driver::{Adapter, Driver};
use crate::goods::Goods;
use crate::objects::{Device, Objects, lock};
use crate::vendor::{Escape, Told, Vendor, amd};
use crate::{Luid, Place};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Bits of an adapter's type.
const RENDERS: u32 = 0x1;
const SOFTWARE: u32 = 0x4;
const VIRTUAL_DISPLAY: u32 = 0x40;
/// No card has more.
const MOST_ENGINES: u32 = 64;

/// The card behind a guest, open in this process.
#[derive(Debug, Clone)]
pub struct Card {
    pub adapter: u32,
    pub luid: Luid,
    pub vendor: Vendor,
    /// Its number on the PCI bus.
    pub device: u16,
    /// Where it is there, if Windows says it.
    pub place: Option<Place>,
    pub engines: u32,
    /// Which generation an AMD card is of, by AMD's own number. Zero for any other card, and if its driver
    /// didn't say it in a form that is known here.
    pub family: u32,
    /// How much memory it has of its own, and how much of the PC's it may use. Zeroes if Windows doesn't say.
    pub memory: (u64, u64),
    /// Its driver for Linux guests, as Windows' path to it in UTF-16 with a closing zero.
    linux_driver: Option<Vec<u8>>,
}

impl Card {
    /// Opens this vendor's card, the one at this place if one is given. Any other is closed again, unused. It has to be
    /// clear which one is meant: if more than one fits, it's none.
    pub fn find(driver: &Driver, vendor: Vendor, at: Option<Place>) -> Result<Self, String> {
        let all = driver.adapters().map_err(|status| format!("Windows lists no cards, {:#x}", status.0))?;
        let mut found = Vec::new();
        for card in all {
            // Which card of several that act as one, then vendor, device, two of the maker's, revision and bus.
            let mut ids = [0; 7 * 4];
            let known = driver.query(card.handle, d3d::KMTQAITYPE_PHYSICALADAPTERDEVICEIDS, &mut ids);
            let mut kind = [0; 4];
            let kind = driver
                .query(card.handle, d3d::KMTQAITYPE_ADAPTERTYPE, &mut kind)
                .map_or(0, |_| u32::from_le_bytes(kind));
            // A virtual display has the numbers of the card that draws for it, but can't draw itself.
            let draws = kind & RENDERS != 0 && kind & (SOFTWARE | VIRTUAL_DISPLAY) == 0;
            let id = |at| u32_at(&ids, at).unwrap_or(0);
            if draws && known.is_ok() && id(4) == u32::from(vendor.pci()) {
                found.push((card, id(8) as u16, place(driver, card.handle)));
            } else {
                driver.close_adapter(card.handle);
            }
        }
        let (card, device, place) = only_one(driver, vendor, at, found)?;
        let engines = (0..MOST_ENGINES).take_while(|&node| engine(driver, card.handle, node).is_some());
        Ok(Self {
            adapter: card.handle,
            luid: card.luid,
            vendor,
            device,
            place,
            engines: engines.count() as u32,
            family: family(driver, card.handle, vendor),
            memory: memory(driver, card.handle),
            linux_driver: linux_driver(driver, card.handle),
        })
    }
}

type Found = (Adapter, u16, Option<Place>);

/// The one of these cards that is meant. The rest are closed.
fn only_one(driver: &Driver, vendor: Vendor, at: Option<Place>, found: Vec<Found>) -> Result<Found, String> {
    let name = vendor.name();
    let places: Vec<String> = found
        .iter()
        .map(|(_, _, place)| {
            place.map_or("a place that Windows doesn't say".into(), |place| place.to_string())
        })
        .collect();
    let places = places.join(" and ");
    let (mut fit, others): (Vec<_>, Vec<_>) =
        found.into_iter().partition(|(_, _, place)| at.is_none() || *place == at);
    others.iter().for_each(|(card, ..)| driver.close_adapter(card.handle));
    if fit.len() == 1 {
        return Ok(fit.remove(0));
    }
    fit.iter().for_each(|(card, ..)| driver.close_adapter(card.handle));
    Err(match at {
        _ if places.is_empty() => format!("this PC has no {name}"),
        Some(at) if fit.is_empty() => format!("this PC has no {name} at {at}, but at {places}"),
        Some(at) => format!("this PC has {name} more than once at {at}"),
        None => format!("this PC has {name} at {places}, and it wasn't said which one it is to be"),
    })
}

/// Where a card is on the PCI bus.
fn place(driver: &Driver, adapter: u32) -> Option<Place> {
    let mut answer = [0; size_of::<d3d::D3DKMT_ADAPTERADDRESS>()];
    driver.query(adapter, d3d::KMTQAITYPE_ADAPTERADDRESS, &mut answer).ok()?;
    let [bus, device, function] = [0, 4, 8].map(|at| u32_at(&answer, at).ok());
    Some(Place { bus: bus?, device: device?, function: function? })
}

/// Asks an AMD card's driver which generation the card is of. The place for the answer has zeroes, which are
/// none.
fn family(driver: &Driver, adapter: u32, vendor: Vendor) -> u32 {
    if vendor != Vendor::Amd {
        return 0;
    }
    let mut description = vec![0; amd::DESCRIPTION_SIZE];
    let asked = driver.query(adapter, d3d::KMTQAITYPE_UMDRIVERPRIVATE, &mut description);
    asked.ok().and_then(|_| amd::family(&description)).unwrap_or(0)
}

fn memory(driver: &Driver, adapter: u32) -> (u64, u64) {
    // On the card, set aside for it when the PC starts, and shared with everybody else.
    let mut sizes = [0; size_of::<d3d::D3DKMT_SEGMENTSIZEINFO>()];
    let asked = driver.query(adapter, d3d::KMTQAITYPE_GETSEGMENTSIZE, &mut sizes);
    let [on_card, set_aside, shared] = [0, 8, 16].map(|at| u64_at(&sizes, at).unwrap_or(0));
    asked.map_or((0, 0), |_| (on_card.saturating_add(set_aside), shared))
}

/// Room for a list of four paths of Windows' usual length.
const MOST_IN_REGISTRY: usize = 4 * 520 + 2;

const NODE_METADATA_SIZE: usize = size_of::<d3d::DXGK_NODEMETADATA>();

/// How the host describes an engine, if there is one of this number.
fn engine(driver: &Driver, adapter: u32, node: u32) -> Option<Vec<u8>> {
    let mut ask = vec![0; 4 + NODE_METADATA_SIZE];
    set_u32(&mut ask, 0, node);
    driver.query(adapter, d3d::KMTQAITYPE_NODEMETADATA, &mut ask).ok()?;
    Some(ask.split_off(4))
}

/// Looks up a value in the card's registry key, of one of the kinds in `guesthouse_messages::registry`. There are zeroes
/// after it.
fn registry_value(driver: &Driver, adapter: u32, name: &str, kind: u32) -> Option<Vec<u8>> {
    // Which key, flags, the value's name (260 characters), its type, which card, then how long the answer is and
    // how it went, and the answer.
    const ADAPTER_KEY: u32 = 1;
    const NAME: usize = 8;
    const TYPE: usize = 528;
    const WENT: usize = 540;
    const ANSWER: usize = 544;
    let mut ask = vec![0; ANSWER + MOST_IN_REGISTRY];
    set_u32(&mut ask, 0, ADAPTER_KEY);
    for (place, unit) in name.encode_utf16().enumerate() {
        ask[NAME + 2 * place..NAME + 2 * place + 2].copy_from_slice(&unit.to_le_bytes());
    }
    set_u32(&mut ask, TYPE, kind);
    driver.query(adapter, d3d::KMTQAITYPE_QUERYREGISTRY, &mut ask).ok()?;
    if u32_at(&ask, WENT) != Ok(0) {
        return None;
    }
    Some(ask.split_off(ANSWER))
}

/// One text of a list in that key, in UTF-16 with its closing zero.
fn one_of_list(driver: &Driver, adapter: u32, name: &str, place: usize) -> Option<Vec<u8>> {
    let list = registry_value(driver, adapter, name, TYPE_STRING_LIST)?;
    // An empty one ends the list.
    let texts = list.as_chunks::<2>().0.split_inclusive(|unit| *unit == [0, 0]);
    let text = texts.take_while(|text| text.len() > 1).nth(place)?;
    text.ends_with(&[[0, 0]]).then(|| text.as_flattened().to_vec())
}

/// Looks up the card's driver for Linux.
fn linux_driver(driver: &Driver, adapter: u32) -> Option<Vec<u8>> {
    one_of_list(driver, adapter, "UserModeDriverNameWsl", 0)
}

/// Text with its closing zero, and zeroes after it.
fn put_text(room: &mut [u8], text: &[u8]) -> Status {
    let Some((place, rest)) = room.split_at_mut_checked(text.len()) else { return Status::BUFFER_TOO_SMALL };
    place.copy_from_slice(text);
    rest.fill(0);
    Status::SUCCESS
}

impl Session {
    pub(super) fn adapter_identity(&self, out: &mut Answered) {
        let (vendor, device) = (self.card.vendor, self.card.device);
        let answer = IdentityAnswer { description: vendor.name(), vendor: vendor.pci(), device, flags: 0 };
        adapter_identity(&answer, &mut out.bytes);
    }

    pub(super) fn query_adapter(&self, asked: &Asked<'_>, out: &mut Answered) -> Handled {
        let ask = AdapterQuery::parse(asked.message)?;
        let kind = match questions::allowed(ask.kind, ask.size) {
            Ok(kind) => kind,
            Err(no) => return self.refuse_question(&ask, no, out),
        };
        let mut data = ask.data.to_vec();
        data.resize(ask.size, 0);
        let status = if kind == d3d::KMTQAITYPE_UMDRIVERNAME && asked.linux {
            self.name_linux_driver(&mut data)
        } else if self.is_32_bit && kind == d3d::KMTQAITYPE_UMDRIVERNAME {
            self.name_32_bit_driver(&mut data)
        } else if self.is_32_bit && kind == d3d::KMTQAITYPE_UMOPENGLINFO {
            self.name_32_bit_opengl(&mut data)
        } else if let Some(answer) = self.setting(kind, &data) {
            data = answer;
            Status::SUCCESS
        } else {
            self.driver.query(self.card.adapter, kind, &mut data).unwrap_or_else(|failure| failure)
        };
        self.start.note(format!("question {kind}, {} bytes: Windows says {:#x}", ask.size, status.0));
        let status = if status.0 as i32 >= 0 && kind == d3d::KMTQAITYPE_UMDRIVERPRIVATE {
            self.tell_of_virtual_machine(&mut data, status)
        } else {
            status
        };
        let guests = screenless::answer(kind, self.card.vendor);
        if let Some(line) = screenless::in_words(kind, status, &data, guests.as_deref()) {
            self.pen.once(line);
        }
        let (status, data) = guests.map_or((status, data), |guests| (Status::SUCCESS, guests));
        put_u32(&mut out.bytes, status.0);
        out.bytes.extend_from_slice(&data);
        Ok(())
    }

    /// The guest gets its question back with a failure, as it does from Windows.
    fn refuse_question(&self, ask: &AdapterQuery<'_>, no: questions::No, out: &mut Answered) -> Handled {
        let (kind, size) = (ask.kind, ask.size);
        let status = match no {
            questions::No::Kind => {
                self.say(format_args!("question {kind} about the card isn't one for a guest, {size} bytes"));
                Status::NOT_SUPPORTED
            }
            questions::No::Size => {
                self.say(format_args!("question {kind} about the card has a wrong size, {size} bytes"));
                Status::INVALID_PARAMETER
            }
        };
        put_u32(&mut out.bytes, status.0);
        out.bytes.extend_from_slice(ask.data);
        out.bytes.resize(4 + size, 0);
        Ok(())
    }

    /// The answer to a question about a setting, if this PC's own isn't the right one for the guest.
    fn setting(&self, kind: i32, question: &[u8]) -> Option<Vec<u8>> {
        if kind != d3d::KMTQAITYPE_QUERYREGISTRY {
            return None;
        }
        let ask = RegistryQuery::parse(question).ok()?;
        let RegistryName::Value(name) = &ask.name else { return None };
        let value = self.rules.setting(name, ask.value_type)?;
        let mut answer = Vec::new();
        ask.answer(&value, &mut answer).ok()?;
        Some(answer)
    }

    fn tell_of_virtual_machine(&self, data: &mut [u8], status: Status) -> Status {
        match self.rules.tell_of_virtual_machine(data) {
            Told::Yes => status,
            Told::NoPlace => {
                if self.card.vendor == Vendor::Nvidia {
                    self.say(format_args!(
                        "NVIDIA's driver isn't told that it is in a virtual machine, as where to say it isn't \
                         known"
                    ));
                }
                status
            }
            // The guest's driver has to know that it's in a virtual machine, so it gets no answer that can't say
            // so.
            Told::UnknownForm => {
                self.say(format_args!(
                    "the card's driver describes itself in a form that isn't known here, of {} bytes, so the \
                     guest doesn't get it",
                    data.len()
                ));
                data.fill(0);
                Status::NOT_SUPPORTED
            }
        }
    }

    /// Which driver a Linux program is to load.
    fn name_linux_driver(&self, data: &mut [u8]) -> Status {
        const DIRECT3D_12: u32 = 3;
        const PATH: usize = 4;
        let asks_for_it = u32_at(data, 0) == Ok(DIRECT3D_12);
        let Some(path) = self.linux_driver_for(asks_for_it) else { return Status::NOT_SUPPORTED };
        let Some(room) = data.get_mut(PATH..PATH + path.len()) else { return Status::BUFFER_TOO_SMALL };
        room.copy_from_slice(path);
        Status::SUCCESS
    }

    /// Which driver a 32-bit program is to load for its version of Direct3D. Windows would name the one for this process,
    /// which has 64.
    fn name_32_bit_driver(&self, data: &mut [u8]) -> Status {
        const PATH: usize = 4;
        let Ok(version) = u32_at(data, 0) else { return Status::INVALID_PARAMETER };
        let name = one_of_list(&self.driver, self.card.adapter, "UserModeDriverNameWow", version as usize);
        let Some(name) = name else { return self.lacks_32_bit("Direct3D") };
        put_text(&mut data[PATH..], &name)
    }

    /// The same for OpenGL, with what Windows keeps beside the name.
    fn name_32_bit_opengl(&self, data: &mut [u8]) -> Status {
        const PATH_SIZE: usize = 520;
        let number = |name| {
            let value = registry_value(&self.driver, self.card.adapter, name, TYPE_NUMBER)?;
            u32_at(&value, 0).ok()
        };
        let name = one_of_list(&self.driver, self.card.adapter, "OpenGLDriverNameWow", 0);
        let all = (name, number("OpenGLVersionWow"), number("OpenGLFlagsWow"));
        let (Some(name), Some(version), Some(flags)) = all else { return self.lacks_32_bit("OpenGL") };
        set_u32(data, PATH_SIZE, version);
        set_u32(data, PATH_SIZE + 4, flags);
        put_text(&mut data[..PATH_SIZE], &name)
    }

    fn lacks_32_bit(&self, what: &str) -> Status {
        self.say_once(format!("this PC's driver names no {what} driver for 32-bit programs"));
        Status::NOT_SUPPORTED
    }

    fn linux_driver_for(&self, asks_for_it: bool) -> Option<&[u8]> {
        self.card.linux_driver.as_deref().filter(|_| asks_for_it)
    }

    pub(super) fn driver_caps(&self, m: &[u8], out: &mut Answered) -> Handled {
        Ok(driver_caps(CapsQuery::parse(m)?, self.card.engines, &mut out.bytes)?)
    }

    /// An engine as the host has it, with the status in the last word of the room the guest has for it.
    pub(super) fn describe_node(&self, asked: &Asked<'_>, out: &mut Answered) -> Handled {
        const ANSWER: usize = 0x50;
        let node = node_of(asked.message)?;
        let mut engine = engine(&self.driver, self.card.adapter, node);
        self.start.note_engine(node, engine.as_deref());
        if let Some(engine) = &mut engine {
            self.rules.engine(engine);
        }
        let status = if engine.is_some() { Status::SUCCESS } else { Status::INVALID_PARAMETER };
        out.bytes.extend_from_slice(&engine.unwrap_or_default());
        out.bytes.resize(ANSWER, 0);
        set_u32(&mut out.bytes, ANSWER - 4, status.0);
        Ok(())
    }

    /// The memory group a message is about: the card's own, or the PC's.
    fn memory_use(&self, group: u32) -> Result<crate::driver::MemoryUse, Failure> {
        if group > 1 {
            return Err(INVALID);
        }
        let mut memory = self.driver.memory_use(self.card.adapter, group as i32)?;
        // The guest's other programs may have most of what the guest may have.
        memory.budget = memory.budget.min(self.purse.reach(Goods::Memory));
        Ok(memory)
    }

    pub(super) fn video_memory(&self, m: &[u8], out: &mut Answered) -> Handled {
        let memory = self.memory_use(guesthouse_messages::address::memory_group(m)?)?;
        memory_answer(memory.budget, memory.used, memory.reserved, &mut out.bytes);
        Ok(())
    }

    /// Nothing is kept for the guest: the host's own programs come first.
    pub(super) fn change_reservation(&self, m: &[u8], out: &mut Answered) -> Handled {
        let ask = ReservationRequest::parse(m)?;
        let memory = self.memory_use(ask.group)?;
        if ask.bytes > guesthouse_messages::address::available_for_reservation(memory.budget) {
            return Err(INVALID);
        }
        out.set_status(Status::SUCCESS)
    }

    /// The card's clock beside the processor's. The guest reads the processor's own counter too, so the two
    /// agree.
    pub(super) fn clocks(&self, m: &[u8], out: &mut Answered) -> Handled {
        let node = u32_at(m, HEADER_SIZE + 4)?;
        if node >= self.card.engines {
            return Err(INVALID);
        }
        let clocks = self.driver.clocks(self.card.adapter, node)?;
        clock_answer(clocks.gpu_hertz, clocks.gpu, clocks.cpu, &mut out.bytes);
        Ok(())
    }

    pub(super) fn create_device(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        /// The other flag turns the card's time limit off, which isn't for a guest.
        const FLAGS: u32 = 0b11;
        let flags = u32_at(m, HEADER_SIZE)? & FLAGS;
        let device = self.new_device(flags)?;
        put_u32(&mut out.bytes, device.handle);
        objects.devices.insert(device.handle, device);
        Ok(())
    }

    fn new_device(&self, flags: u32) -> Result<Arc<Device>, Failure> {
        self.start.is_over();
        let taken = self.take(Goods::Devices, 1)?;
        let handle = self.driver.create_device(self.card.adapter, flags)?;
        Ok(Arc::new(Device {
            driver: self.driver.clone(),
            handle,
            own_queue: Mutex::default(),
            own_backlog: Mutex::default(),
            failed: false.into(),
            left_over: Mutex::default(),
            taken,
            given_up: false.into(),
            worked_until: Mutex::default(),
        }))
    }

    /// The device a message is about. Zero stands for the card, for which there is a device of ours.
    pub(super) fn device_or_own(&self, objects: &mut Objects, handle: u32) -> Result<Arc<Device>, Failure> {
        if handle != 0 {
            return Ok(Arc::clone(objects.device(handle)?));
        }
        if objects.own_device.is_none() {
            objects.own_device = Some(self.new_device(0)?);
        }
        Ok(Arc::clone(objects.own_device.as_ref().expect("made above")))
    }

    pub(super) fn destroy_device(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let device = first_handle(m)?;
        self.look_at(objects, objects.device(device)?);
        let mut on_it = objects.changers();
        on_it.retain(|changer| changer.device() == device);
        self.let_change(objects, on_it);
        // It's looked at once more after its contexts are gone, while the device is still there to ask.
        let gone = objects.forget_device(device).ok_or(INVALID)?;
        self.look_at(objects, &gone);
        out.set_status(Status::SUCCESS)
    }

    pub(super) fn device_state(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let device = objects.device(first_handle(m)?)?.handle;
        let kind = u32_at(m, HEADER_SIZE + 4)?;
        if !(d3d::D3DKMT_DEVICESTATE_EXECUTION as u32..=d3d::D3DKMT_DEVICESTATE_PAGE_FAULT as u32)
            .contains(&kind)
        {
            return Err(INVALID);
        }
        let (status, block) = self.driver.device_state(device, kind as i32);
        out.bytes.extend_from_slice(&block);
        put_u64(&mut out.bytes, u64::from(status.0));
        Ok(())
    }

    /// The guest's driver gave a device up, so the host's half stops too. Why is worth a line.
    ///
    /// Windows says of such a device that it had a fault, as if the card had stopped its work. So before that it's
    /// looked how the work went, all of it.
    pub(super) fn mark_device_failed(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        const ACTIVE: i32 = d3d::D3DKMT_DEVICEEXECUTION_ACTIVE;
        const FAULT: i32 = d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAFAULT;
        const LOST: i32 = d3d::D3DKMT_DEVICEEXECUTION_RESET;
        let device = Arc::clone(objects.device(first_handle(m)?)?);
        let reason = u32_at(m, HEADER_SIZE + 4)?;
        let start = Instant::now();
        let is_through = self.is_through(objects, &device);
        let took = start.elapsed().as_millis();
        self.look_at(objects, &device);
        let before = self.execution_state(device.handle);
        let marked = self.driver.mark_device_failed(device.handle, reason as i32);
        let after = self.execution_state(device.handle);
        let work = if is_through { "was done" } else { "wasn't done" };
        self.say(format_args!(
            "the guest's driver gave up on a device, reason {reason:#x}. Its work {work} after {took} ms. Windows had \
             its state as {before}, and has it as {after} now"
        ));
        // Only what the mark itself did is let off. Nobody else can look in between, as the objects are locked.
        if marked.is_ok() && is_through && before == ACTIVE && [FAULT, LOST].contains(&after) {
            device.given_up.store(true, Ordering::Relaxed);
            self.link.gave_up();
        }
        out.set_status(marked?)
    }

    pub(super) fn queued_limit(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        let ask = QueuedLimit::parse(m)?;
        if !ask.is_read() && !ask.is_set() {
            return Err(NOT_SUPPORTED);
        }
        let device = objects.device(ask.device)?.handle;
        let limit = self.driver.queued_limit(device, ask.kind, ask.limit)?;
        ask.answer(m, limit, &mut out.bytes);
        Ok(())
    }

    /// A driver's private word to its other half. None of them is passed on: see [`crate::vendor::Rules::escape`].
    pub(super) fn driver_escape(&self, m: &[u8], escape: &DriverEscape<'_>) -> Result<Answered, Failure> {
        const TYPE: usize = HEADER_SIZE + 8;
        const FLAGS: usize = HEADER_SIZE + 12;
        /// The form of this one is Windows' and not the driver's.
        const WINDOWS_OWN: u32 = 0x40;
        /// Windows would let the card come to rest before the call. Nothing gets to the card from here, so such a
        /// one is answered like any other.
        const AT_REST: u32 = 0x1;
        if escape.data.len() != escape.size {
            return Err(Failure::Malformed);
        }
        let (kind, flags) = (u32_at(m, TYPE)?, u32_at(m, FLAGS)?);
        let mut data = escape.data.to_vec();
        if kind != d3d::D3DKMT_ESCAPE_DRIVERPRIVATE as u32 || flags & !(WINDOWS_OWN | AT_REST) != 0 {
            self.say(format_args!("an escape of Windows' was refused, type {kind}, flags {flags:#x}"));
            return Err(NOT_SUPPORTED);
        }
        if flags & WINDOWS_OWN != 0 {
            self.translate_handle(&data)?;
        } else {
            let answer = self.rules.escape(&mut data);
            let bytes = data.len();
            // Programs ask for the same ones over and over.
            match answer {
                Escape::Answered => {}
                Escape::Declined(what) => {
                    self.say_once(format!(
                        "a driver escape of {bytes} bytes got the driver's own no: {what}"
                    ));
                }
                Escape::Refused(why) => {
                    self.say_once(format!("a driver escape of {bytes} bytes was refused: {why}"));
                    return Err(NOT_SUPPORTED);
                }
            }
        }
        pad_to(&mut data, align_up(escape.size as u64, ESCAPE_ALIGN) as usize);
        Ok(Answered { bytes: data, ..Answered::default() })
    }

    /// The driver asks for the host's number of an allocation or a resource. The guest was given that one from
    /// the start, so it stays as it is.
    fn translate_handle(&self, data: &[u8]) -> Handled {
        let (kind, handle) = (u32_at(data, 0)? as i32, u32_at(data, 4)?);
        let objects = lock(&self.objects);
        let known = match kind {
            d3d::D3DDDI_DRIVERESCAPETYPE_TRANSLATEALLOCATIONHANDLE => {
                objects.allocations.contains_key(&handle)
            }
            d3d::D3DDDI_DRIVERESCAPETYPE_TRANSLATERESOURCEHANDLE => objects.resources.contains_key(&handle),
            _ => return Err(NOT_SUPPORTED),
        };
        if known { Ok(()) } else { Err(INVALID) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standin::{PLACE, Standin};

    const OTHER: Place = Place { bus: 11, device: 0, function: 0 };

    /// How it goes on a PC with cards at these places, and how many are left open.
    fn find(places: &[Place], at: Option<Place>) -> (Result<Option<Place>, String>, usize) {
        let standin = Arc::new(Standin::with_cards_at(Vendor::Amd, places));
        let driver = Driver::new(Arc::clone(&standin) as _);
        let found = Card::find(&driver, Vendor::Amd, at).map(|card| card.place);
        assert_eq!(standin.wrong(), Vec::<String>::new());
        (found, standin.open_cards())
    }

    #[test]
    fn a_card_is_found_only_if_it_is_clear_which_one_is_meant() {
        assert_eq!(find(&[PLACE], None), (Ok(Some(PLACE)), 1));
        assert_eq!(find(&[PLACE, OTHER], Some(PLACE)), (Ok(Some(PLACE)), 1));
        assert_eq!(find(&[PLACE, OTHER], Some(OTHER)), (Ok(Some(OTHER)), 1));
        let refused = |places: &[Place], at, why: &str| {
            let (found, open) = find(places, at);
            let said = found.unwrap_err();
            assert!(said.contains(why), "{said}");
            assert_eq!(open, 0, "{said}");
        };
        refused(&[], None, "this PC has no AMD graphics");
        refused(&[PLACE, OTHER], None, "at 03:00.0 and 0b:00.0, and it wasn't said which one");
        refused(&[PLACE], Some(OTHER), "no AMD graphics at 0b:00.0, but at 03:00.0");
        refused(&[OTHER, OTHER], Some(OTHER), "more than once at 0b:00.0");
    }
}
