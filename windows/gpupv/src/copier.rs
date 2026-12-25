//! The process that has the card copy the guest's screen, and does nothing else. There is one for each guest.
//!
//! A graphics driver's own Direct3D may need more of the PC than a process that reads a guest's messages may have.
//! So it's here, away from those. What this process gets is a handle to each surface that is the guest's screen, a
//! buffer, and numbers that the VMM has checked ([`host`]). It has no way to the guest's memory.
//!
//! # What a guest reaches
//!
//! The data that belongs to such a surface: the guest's kernel and driver wrote it, and Direct3D and the card's
//! driver read it here. So this process is jailed, and the VMM believes nothing that comes from here.
//!
//! # When a picture is finished
//!
//! It's asked for a copy only when the card is through with all that the guest had given the context that it names.
//! Which context that is, the guest's kernel says. The guest waits for the answer before it draws on the surface
//! again.
//!
//! # Two copies
//!
//! The processor copies each picture twice: here to the buffer, and from there to where the guest's kernel reads
//! it, in that one's process.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::copy_nonoverlapping;
use std::time::{Duration, Instant};

use guesthouse_jail::windows::registry::with_registry;

use crate::jailed::Jail;
use crate::picture::bounds::Size;
use crate::picture::direct3d::rows::InRows;
use crate::picture::direct3d::{self, Direct3D, NotRead, Opened};
use crate::picture::events::{Event, wait_for_any};
use crate::picture::pages::{PIXEL, View};
use crate::pipe::Kernel;
use crate::{Which, process};

pub mod host;
#[cfg(any(test, feature = "testing"))]
pub mod local;
mod measure;
pub mod wire;

pub(crate) use measure::Measure;
use measure::{Measured, Not};
use wire::{Made, Model, NotMade, Order, Screen, Word, bytes_in_rows, is_direct3ds};

/// The first argument of the VMM where it is to be this process and nothing else.
pub const GPU_COPY: &str = "gpu-copy";
/// The first thing that it says, see [`process::wait_for_hello`].
pub const HELLO: &[u8] = b"guesthouse-gpu-copy: here\n";
/// How long the calls before a copy may take. Less than the guest waits, so that it hears why.
pub(crate) const PATIENCE: Duration = Duration::from_millis(1800);
/// How long it may be until the card is through with the copy, the calls before it included. Windows gives other work
/// on the card 2 seconds before it stops that, and the copy may have to wait for it. The guest doesn't wait for so
/// long, and gets nothing of a copy that comes later.
pub(crate) const UNTIL_THE_END: Duration = Duration::from_secs(5);

/// How much of the guest's time there has to be left when the card gets a copy. With less it's refused, which costs one
/// picture.
const FOR_THE_CARD: Duration = Duration::from_millis(500);

/// The guest decides how many surfaces there are, so the log doesn't have a line on each.
const MOST_TOLD: u32 = 8;

/// Is the copier until the VMM closes the pipe.
pub fn run() -> io::Result<()> {
    let own = |handle: io::Result<OwnedHandle>| handle.map(File::from);
    let input = own(io::stdin().as_handle().try_clone_to_owned());
    let output = own(io::stdout().as_handle().try_clone_to_owned());
    let served = input.and_then(|input| serve(input, output?, start_with_registry, |_| {}));
    served.inspect_err(|error| eprintln!("guesthouse-gpu-copy: {error}"))
}

/// Starts Direct3D before anything of the guest's is here. The registry can be read only during the start. If that, or
/// the rest of the jail, can't be made sure of, there is no copier.
fn start_with_registry(screen: Screen) -> Result<Started, String> {
    let missing = Jail::of_this_process().missing();
    if !missing.is_empty() {
        return Err(format!("its jail lacks {}", missing.join(", ")));
    }
    with_registry(|| start(screen)).map_err(|e| format!("the start of the card's driver: {e}"))?
}

/// A card that is ready for copies.
pub(crate) struct Started {
    pub direct3d: Direct3D,
    pub measure: Measure,
    pub name: String,
}

pub(crate) fn start(screen: Screen) -> Result<Started, String> {
    let (luid, measure, name) = match screen {
        Screen::Card(vendor, at) => {
            let (driver, card) = process::open(Which { kernel: Kernel::Windows, vendor, at })?;
            let name = process::about(&card);
            (card.luid, Measure::new(driver, card.adapter, Some(vendor))?, name)
        }
        Screen::Warp => {
            let luid = direct3d::warp().map_err(|e| e.to_string())?;
            (luid, Measure::of_warp(luid)?, "no card but Windows' renderer".into())
        }
    };
    let direct3d =
        Direct3D::on(luid).map_err(|e| format!("Direct3D doesn't start, with {}: {e}", drivers_parts()))?;
    Ok(Started { direct3d, measure, name })
}

/// Which parts of a driver this process has, as an error of Direct3D's doesn't say how far it came.
fn drivers_parts() -> String {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let parts = ["nvldumdx.dll", "nvwgf2umx.dll", "nvgpucomp64.dll", "amdxc64.dll", "d3d10warp.dll"];
    let is_here = |name: &&str| {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the name ends in a zero, and nothing is done with the handle.
        !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null()
    };
    let here: Vec<_> = parts.into_iter().filter(is_here).collect();
    if here.is_empty() { "no part of a driver".into() } else { here.join(", ") }
}

fn own(handle: u64) -> OwnedHandle {
    // SAFETY: the VMM made it for this process to own, and says its number once.
    unsafe { OwnedHandle::from_raw_handle(std::ptr::with_exposed_provenance_mut(handle as usize)) }
}

struct Surface {
    handle: OwnedHandle,
    known: Known,
}

/// What a surface says and has doesn't change, so it's measured once. But that was for the size in the order, and an
/// order can be wrong about it.
enum Known {
    Nothing,
    /// It's of the size that it was measured for, by Direct3D too. That compares each order's size with this one's.
    Opened(Opened),
    /// The same for one with its rows in order.
    InRows(InRows),
    /// It's none of this size, with rows like these.
    Refused(Size, Option<u32>, String),
}

impl Surface {
    fn new(handle: OwnedHandle) -> Self {
        Self { handle, known: Known::Nothing }
    }
}

struct Copier {
    direct3d: Direct3D,
    measure: Measure,
    /// How many surfaces the log has a line on.
    told: u32,
    surfaces: BTreeMap<u64, Surface>,
    buffer: Option<View>,
}

/// Does what it's told, one thing at a time, until the other side closes the pipe. `start` starts Direct3D and says
/// on which card, and `before` is called right before that gets a copy.
pub(crate) fn serve(
    mut input: impl Read,
    mut output: impl Write,
    start: impl FnOnce(Screen) -> Result<Started, String>,
    before: impl Fn(&Direct3D),
) -> io::Result<()> {
    output.write_all(HELLO)?;
    let Some(Word::Start(screen)) = Word::read(&mut input)? else {
        return Err(io::Error::other("it wasn't told what to be"));
    };
    let Started { direct3d, measure, name } = match start(screen) {
        Ok(started) => started,
        Err(why) => return Word::NoCard(why).send(&mut output),
    };
    Word::Ready(name).send(&mut output)?;
    let mut copier = Copier { direct3d, measure, told: 0, surfaces: BTreeMap::new(), buffer: None };
    while let Some(word) = Word::read(&mut input)? {
        match word {
            Word::Open { surface, handle } => {
                copier.surfaces.insert(surface, Surface::new(own(handle)));
            }
            // No copy is under way, so the card is through with it.
            Word::Forget { surface } => drop(copier.surfaces.remove(&surface)),
            Word::Buffer { handle, .. } => copier.buffer = Some(View::of(own(handle).as_handle())?),
            Word::Copy(_) | Word::Model(_) => {
                let (number, done) = match word {
                    Word::Copy(order) => {
                        let number = order.number;
                        (number, copier.copy(&order, &before).map(|made| Word::Copied { number, made }))
                    }
                    Word::Model(model) => {
                        let number = model.number;
                        (number, copier.model(&model).map(|data| Word::Modelled { number, data }))
                    }
                    _ => unreachable!(),
                };
                let is_over = matches!(done, Err((NotMade::Failed, _)));
                done.unwrap_or_else(|(kind, why)| Word::NotCopied { number, kind, why }).send(&mut output)?;
                if is_over {
                    // The card may still be at it, so nothing is given back, and it gets nothing more from here.
                    std::mem::forget(copier);
                    return io::copy(&mut input, &mut io::sink()).map(drop);
                }
            }
            _ => return Err(io::Error::other("it was told what isn't for it")),
        }
    }
    Ok(())
}

impl Copier {
    /// What Direct3D writes about such a picture, or about a buffer that has just enough room for one in rows. It makes
    /// one for that.
    fn model(&self, model: &Model) -> Result<Vec<u8>, (NotMade, String)> {
        let refused = |why: String| (NotMade::Refused, why);
        if !model.is_right() {
            return Err(refused("no card copies such a picture".into()));
        }
        let made = match model.pitch.and_then(|pitch| bytes_in_rows(model.size, pitch)) {
            Some(bytes) => self.direct3d.shared_buffer(bytes),
            None => self.direct3d.shared_picture(model.size),
        };
        let (_made, handle) = made.map_err(not_read)?;
        let data = self.measure.direct3ds_data(handle.as_handle()).map_err(|not| match not {
            Not::Failed(why) if self.direct3d.is_lost() => (NotMade::Failed, why),
            Not::Ever(why) | Not::Now(why) | Not::Failed(why) => refused(why),
        })?;
        if !is_direct3ds(&data) {
            return Err(refused(format!("Direct3D wrote {} bytes that make no sense", data.len())));
        }
        Ok(data)
    }

    fn copy(&mut self, order: &Order, before: impl Fn(&Direct3D)) -> Result<Made, (NotMade, String)> {
        let failed = |why: String| (NotMade::Failed, why);
        let begun = Instant::now();
        let until = begun + PATIENCE.min(Duration::from_millis(order.within.into()));
        let surface = self.surfaces.get_mut(&order.surface);
        let surface = surface.ok_or_else(|| failed("there is no such surface".into()))?;
        let is_new = match &surface.known {
            Known::Nothing => true,
            Known::Opened(_) | Known::InRows(_) => false,
            Known::Refused(size, pitch, _) => (*size, *pitch) != (order.size, order.pitch),
        };
        if is_new {
            let handle = surface.handle.as_handle();
            let is_card = self.measure.is_of_a_card();
            let measured = self.measure.check(handle, order.size, order.pitch, until);
            let is_told = self.told < MOST_TOLD;
            self.told += u32::from(is_told);
            let (width, height) = order.size;
            if is_told {
                let (tries, said) = (self.measure.tries(), self.measure.said());
                eprintln!("a surface of {width}x{height}, its memory as each try saw it come/go: {tries}");
                eprintln!("a surface of {width}x{height}, its driver's data says {said}");
            }
            // Direct3D only gets a surface that is as it's said to be.
            let opened = match measured {
                Ok(measured) => open(&self.direct3d, handle, order).and_then(|(known, taken)| {
                    let Measured { there, needed, by_pixels } = measured;
                    if is_told {
                        eprintln!(
                            "a surface of {width}x{height} has {there:#x} bytes of memory. By its data it needs \
                             {needed:#x}, or {by_pixels:#x} if that counts pixels, and Direct3D would take {taken:#x}"
                        );
                    }
                    // Direct3D's number may be more than the surface needs, and never less. Windows' renderer takes less.
                    if is_card {
                        has_room(there, taken)?;
                    }
                    Ok(known)
                }),
                Err(Not::Ever(why)) => Err(NotRead::Refused(why)),
                Err(Not::Now(why)) => return Err((NotMade::Refused, why)),
                Err(Not::Failed(why)) => return Err(failed(why)),
            };
            surface.known = match opened {
                Ok(known) => known,
                Err(NotRead::Refused(why)) => Known::Refused(order.size, order.pitch, why),
                Err(NotRead::Failed(why)) => return Err(failed(why)),
            };
        }
        let end = Event::new().map_err(|e| failed(e.to_string()))?;
        let may_go_on = |direct3d: &Direct3D| {
            before(direct3d);
            Instant::now() + FOR_THE_CARD <= until
        };
        let direct3d = &mut self.direct3d;
        let started = match &surface.known {
            Known::Opened(surface) if order.pitch.is_none() => {
                direct3d.start_read(surface, (order.size, &order.part), &end, may_go_on)
            }
            Known::InRows(rows) if (rows.size, Some(rows.pitch)) == (order.size, order.pitch) => {
                direct3d.start_read_rows(rows, &order.part, &end, may_go_on)
            }
            Known::Refused(_, _, why) => Err(NotRead::Refused(why.clone())),
            _ => Err(NotRead::Refused("the surface isn't one with such rows".into())),
        };
        started.map_err(not_read)?;
        let until = begun + UNTIL_THE_END;
        while !end.is_signaled() && Instant::now() < until {
            wait_for_any([&end].into_iter(), Some(until)).map_err(|e| failed(e.to_string()))?;
        }
        if !end.is_signaled() {
            return Err(failed("the card doesn't get to its end".into()));
        }
        if self.direct3d.is_lost() {
            return Err(failed("the card was lost".into()));
        }
        let micros = |since: Instant| since.elapsed().as_micros().try_into().unwrap_or(u32::MAX);
        let by_card = micros(begun);
        let at_the_processor = Instant::now();
        let (width, height) = order.picture();
        let row = width as usize * PIXEL;
        let buffer = self.buffer.as_ref().and_then(|view| view.at(0, row * height as usize));
        let buffer = buffer.ok_or_else(|| failed("there is no buffer for it".into()))?;
        let read = self.direct3d.read(|rows| {
            for y in 0..height as usize {
                let (from, to) = (rows.first.wrapping_add(y * rows.pitch), buffer.wrapping_add(y * row));
                // SAFETY: the card has just written that many rows, each at least that long, and is through with
                // them. The buffer has room for all of them, as was just found, and is other memory.
                unsafe { copy_nonoverlapping(from, to, row) };
            }
            (rows.format, rows.has_red_first)
        });
        let (format, has_red_first) =
            read.map_err(|e| failed(format!("the processor can't read it: {e}")))?;
        Ok(Made { format, has_red_first, by_card, by_processor: micros(at_the_processor) })
    }
}

fn not_read(why: NotRead) -> (NotMade, String) {
    match why {
        NotRead::Refused(why) => (NotMade::Refused, why),
        NotRead::Failed(why) => (NotMade::Failed, why),
    }
}

/// The card copies as Direct3D wants such a picture to lie, whatever the surface's data says of that.
fn has_room(there: u64, taken: u64) -> Result<(), NotRead> {
    if there >= taken {
        return Ok(());
    }
    Err(NotRead::Refused(format!(
        "it has {there:#x} bytes of memory, and one of Direct3D's takes {taken:#x}"
    )))
}

/// Has Direct3D open a surface that was measured, and says how much memory it would take for one like that.
fn open(direct3d: &Direct3D, handle: BorrowedHandle<'_>, order: &Order) -> Result<(Known, u64), NotRead> {
    if let Some(pitch) = order.pitch {
        let taken = bytes_in_rows(order.size, pitch).unwrap_or(0);
        return direct3d.open_rows(handle, order.size, pitch).map(|rows| (Known::InRows(rows), taken));
    }
    let opened = direct3d.open_handle(handle)?;
    let (width, height) = opened.size;
    if opened.size != order.size {
        return Err(NotRead::Refused(format!("to Direct3D it is {width}x{height}")));
    }
    let taken = direct3d.room_for(&opened);
    Ok((Known::Opened(opened), taken))
}
