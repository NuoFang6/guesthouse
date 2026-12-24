// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `--frame-sock` on Windows, where it is a named pipe: the guest's picture for a viewer of the same user, in
//! the packets of `guesthouse_frames_core::wire` that a Linux guest's screen sends to the same viewer.
//!
//! A viewer gets a ring of textures of its own, put in its process as handles. It gets nothing of the guest's
//! RAM. The graphics card fills one of them for each picture that differs from the last, see [`super::gpu`].
//! Where there is no Direct3D the ring is in memory instead, see [`super::memory`].
//!
//! Nothing here waits for a viewer or for the card. A viewer that is slow gets the newest picture once it gives
//! a texture back, and one that hangs has at most two rings and one packet waiting for it. A new viewer takes
//! the place of the old one, as on Linux.
//!
//! The protocol has no word for which card the textures are on, and a viewer needs none: one that can't open
//! them looks for the card that can.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use guesthouse_frames_core::wire::Packet;
use guesthouse_frames_core::{Colour, Descriptor, Format, Frame, Message};

use self::painter::{Begun, End, Studio, Wanted};
use self::pointer::Newest;
use self::viewer::Viewer;
use super::cards::Cards;
use super::gpu::Direct3D;
use super::memory::{FrameMemory, Processor};
use super::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, Pointer, RamFbConfig,
    RamFbFrameSink,
};
use crate::mem::GuestMemory;
use crate::os::{PipeEnd, RawObject, serve_unbuffered_pipe};

mod painter;
mod pointer;
mod viewer;

/// The one with a viewer, and one for the next to come to.
const PLACES: usize = 2;
/// One on the viewer's screen, one on its way there, and one to fill.
const RING_SLOTS: usize = 3;
/// The rows of a picture lie one after the other.
const LINEAR: u64 = 0;
/// A guest may change its mode as often as it likes. At 8K a ring takes 380 MiB of the card's memory, so there
/// is a new one only this often, and what is shown is the mode that the guest has by then.
const RINGS_APART: Duration = Duration::from_millis(250);
/// The same for a picture at another address, which is mapped anew.
const MAPPINGS_APART: Duration = Duration::from_millis(30);

/// Width, height and format.
type Shape = (u32, u32, u32);

/// The format to call the guest's by, of those a viewer takes. A viewer reads the textures by what they are,
/// so this only tells whether the fourth byte means anything.
fn format_for(viewer: &[Format], guest: u32) -> Option<u32> {
    let twin = match guest {
        DRM_FORMAT_ARGB8888 => DRM_FORMAT_XRGB8888,
        DRM_FORMAT_XRGB8888 => DRM_FORMAT_ARGB8888,
        DRM_FORMAT_ABGR8888 => DRM_FORMAT_XBGR8888,
        _ => DRM_FORMAT_ABGR8888,
    };
    [guest, twin].into_iter().find(|&fourcc| viewer.contains(&Format { fourcc, modifier: LINEAR }))
}

/// What goes wrong here, for the log. A guest can bring most of it about in a loop.
struct Complaints {
    /// To this viewer.
    said: BTreeSet<String>,
    /// How many more there may be. It grows by one a minute.
    left: u32,
    grown: Instant,
}

impl Complaints {
    const MOST: u32 = 16;
    const EVERY: Duration = Duration::from_secs(60);

    fn new() -> Self {
        Self { said: BTreeSet::new(), left: Self::MOST, grown: Instant::now() }
    }

    /// Once for each viewer, and not at all if there was too much already.
    fn say(&mut self, what: String) {
        while self.grown.elapsed() >= Self::EVERY {
            self.grown = if self.left < Self::MOST { self.grown + Self::EVERY } else { Instant::now() };
            self.left = (self.left + 1).min(Self::MOST);
        }
        if self.left > 0 && !self.said.contains(&what) {
            self.left -= 1;
            eprintln!("guesthouse-vmm: --frame-sock: {what}");
            self.said.insert(what);
        }
    }
}

struct Sink<C: Cards> {
    /// None in a place that is lost. The others keep theirs.
    ends: Vec<Option<PipeEnd>>,
    viewer: Option<Viewer>,
    /// It has a card from a viewer's first picture until it goes, so a machine that nobody looks at needs none.
    studio: Studio<C>,
    complaints: Complaints,
    rings: u32,
    frames: u64,
    last_ring: Option<Instant>,
    last_mapping: Option<Instant>,
    pointer: Newest,
}

impl<C: Cards> Sink<C> {
    fn let_in(&mut self) {
        for place in 0..self.ends.len() {
            let taken = self.viewer.as_ref().is_some_and(|viewer| viewer.place == place);
            let Some(end) = self.ends[place].as_mut().filter(|_| !taken) else { continue };
            match end.accept() {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    self.lose(place, &e);
                    continue;
                }
            }
            // Nobody is asked who they are when they are only told places in memory that they were given or not.
            match C::GIVES_HANDLES.then(|| end.client_process()).transpose() {
                Ok(process) => {
                    self.send_away();
                    self.complaints.said.clear();
                    (self.last_ring, self.last_mapping) = (None, None);
                    self.viewer = Some(Viewer::new(place, process));
                }
                Err(e) => {
                    self.complaints.say(format!("a viewer can't be given pictures: {e}"));
                    self.free(place);
                }
            }
        }
    }

    /// Have a place wait for the next viewer. Says whether the last one had read all that was written.
    fn free(&mut self, place: usize) -> bool {
        let Some(end) = &mut self.ends[place] else { return false };
        let all_read = end.hang_up();
        if let Err(e) = end.listen() {
            self.lose(place, &e);
        }
        all_read
    }

    fn lose(&mut self, place: usize, why: &io::Error) {
        self.complaints.say(format!("there is room for fewer viewers from here on: {why}"));
        self.ends[place] = None;
    }

    fn send_away(&mut self) {
        self.studio.clear();
        if let Some(gone) = self.viewer.take() {
            let all_read = self.free(gone.place);
            gone.has_gone(all_read);
        }
    }

    /// Whether a picture could be sent to the viewer now, or is on its way. If not, it says something first.
    fn is_waited_for(&self) -> bool {
        self.studio.is_copying()
            || self
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.formats.is_some() && viewer.is_up_to_date() && viewer.has_room())
    }

    /// Have the guest's picture copied for the viewer, if it doesn't have that yet. Says whether that was begun.
    fn begin(&mut self, mem: &GuestMemory, cfg: &RamFbConfig) -> bool {
        let Self { viewer: Some(viewer), studio, complaints, .. } = self else { return false };
        let Some(formats) = viewer.formats.as_ref().filter(|_| viewer.is_up_to_date()) else { return false };
        if studio.is_copying() {
            return false;
        }
        let Some(fourcc) = format_for(formats, cfg.fourcc) else {
            let name = String::from_utf8_lossy(&cfg.fourcc.to_le_bytes()).into_owned();
            complaints.say(format!("the viewer can't show the guest's format, {name}"));
            return false;
        };
        if !cfg.addr.is_multiple_of(4) {
            complaints.say("the guest's picture starts in the middle of a pixel".to_string());
            return false;
        }

        let shape = (cfg.width, cfg.height, fourcc);
        let ring = studio.ring_for(shape).filter(|&ring| viewer.knows_ring(ring));
        let slot = match ring {
            Some(ring) => viewer.free_slot(ring),
            None => viewer.may_get_a_ring().then_some(0),
        };
        let Some(slot) = slot else { return false };
        let now = Instant::now();
        let too_soon = |last: Option<Instant>, apart| last.is_some_and(|last| now - last < apart);
        if ring.is_none() && too_soon(self.last_ring, RINGS_APART)
            || !studio.sees(cfg) && too_soon(self.last_mapping, MAPPINGS_APART)
        {
            return false;
        }
        if !studio.sees(cfg) {
            self.last_mapping = Some(now);
        }
        let new_ring = ring.is_none().then(|| {
            self.last_ring = Some(now);
            self.rings = self.rings.wrapping_add(1);
            self.rings
        });

        let wanted = Wanted { mem, cfg: *cfg, shape, new_ring };
        let Some(hash) = studio.prepare(&wanted, viewer.card.as_deref(), complaints) else { return false };
        // One that is the same is copied once more. The guest may have been drawing during the last copy, and be
        // back at what it had before that by now.
        let again = viewer.has == Some((*cfg, hash));
        if again && viewer.settled && new_ring.is_none() {
            return false;
        }
        studio.begin(Begun { slot, new_ring, cfg: *cfg, shape, hash, again }, complaints)
    }

    /// Tell the viewer of the copy that is over. An error is a viewer to let go of.
    fn send(&mut self, Begun { slot, new_ring, cfg, shape, hash, again }: Begun) -> io::Result<()> {
        let (Some(viewer), Some((card, textures))) = (&mut self.viewer, self.studio.ring()) else {
            return Ok(());
        };
        if let Some(generation) = new_ring {
            viewer.give_ring(generation, shape, &textures)?;
            viewer.card = Some(card.to_string());
        }
        self.frames += 1;
        let (width, height, fourcc) = shape;
        let descriptor = Descriptor {
            width,
            height,
            stride: width * 4,
            offset: 0,
            format: Format { fourcc, modifier: LINEAR },
            colour: Colour::SRGB,
        };
        let generation = self.studio.ring_for(shape).unwrap_or_default();
        let frame = Frame { generation, slot: slot as u32, sequence: self.frames, descriptor };
        viewer.say(&Packet::Message(Message::Frame(frame)));
        viewer.has_taken(slot);
        viewer.has = Some((cfg, hash));
        viewer.settled = again;
        Ok(())
    }

    /// Have the viewer read what it was told, and tell it of the pointer after that.
    fn talk(&mut self) {
        let Self { ends, viewer: Some(viewer), pointer, .. } = self else { return };
        let Some(end) = &mut ends[viewer.place] else { return };
        let told = viewer.flush(end).and_then(|()| {
            pointer.tell(viewer);
            viewer.flush(end)
        });
        if told.is_err() {
            self.send_away();
        }
    }

    fn go_on(&mut self) {
        match self.studio.progress(&mut self.complaints) {
            Some(End::Over(copy)) => {
                if let Err(e) = self.send(copy) {
                    self.complaints.say(format!("the viewer is sent away: {e}"));
                    self.send_away();
                }
            }
            Some(End::Lost) => {
                if let Some(viewer) = &mut self.viewer {
                    (viewer.has, viewer.settled) = (None, false);
                }
            }
            None => {}
        }
    }
}

/// The pipe, with its name taken.
pub struct FramePipeRamFbSink<C: Cards = Direct3D>(Mutex<Sink<C>>);

impl FramePipeRamFbSink {
    /// Take `name`, the full name of a pipe, `\\.\pipe\...`.
    pub fn bind(name: &OsStr) -> io::Result<Self> {
        Self::with_cards(name, Direct3D)
    }
}

impl FramePipeRamFbSink<Processor> {
    /// The same for a VMM that has no Direct3D, with its pictures in `memory`.
    pub fn bind_in_memory(name: &OsStr, memory: FrameMemory) -> io::Result<Self> {
        Self::with_cards(name, Processor::new(memory)?)
    }
}

impl<C: Cards> FramePipeRamFbSink<C> {
    fn with_cards(name: &OsStr, cards: C) -> io::Result<Self> {
        // Unbuffered, to know which handles a viewer has read of when it goes.
        let ends = serve_unbuffered_pipe(name, PLACES)?.into_iter().map(Some).collect();
        Ok(Self(Mutex::new(Sink {
            ends,
            viewer: None,
            studio: Studio::new(cards),
            complaints: Complaints::new(),
            rings: 0,
            frames: 0,
            last_ring: None,
            last_mapping: None,
            pointer: Newest::default(),
        })))
    }

    fn sink(&self) -> MutexGuard<'_, Sink<C>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl<C: Cards> RamFbFrameSink for FramePipeRamFbSink<C> {
    /// Never asked for, as [`Self::publish_in_place`] always answers.
    fn publish_frame(&self, _width: u32, _height: u32, _stride: u32, _fourcc: u32, _pixels: &[u8]) {}

    fn publish_in_place(&self, mem: &GuestMemory, cfg: &RamFbConfig) -> Option<bool> {
        let mut sink = self.sink();
        if let Some(viewer) = &mut sink.viewer {
            viewer.pointer.had_its_turn = false;
        }
        Some(sink.begin(mem, cfg))
    }

    fn wanted_size(&self) -> Option<(u32, u32)> {
        self.sink().viewer.as_ref()?.wanted
    }

    fn pointer(&self, pointer: Pointer) {
        let mut sink = self.sink();
        sink.pointer.take(pointer);
        sink.talk();
    }

    fn poll_interests(&self) -> Vec<(RawObject, bool)> {
        let sink = self.sink();
        let mut events: Vec<_> = sink.ends.iter().flatten().map(|end| (end.input_event(), false)).collect();
        events.extend(sink.studio.events().map(|event| (event, false)));
        if let Some(viewer) = sink.viewer.as_ref().filter(|viewer| !viewer.is_up_to_date()) {
            events.extend(sink.ends[viewer.place].iter().map(|end| (end.output_event(), true)));
        }
        events
    }

    fn has_viewers(&self) -> bool {
        self.sink().is_waited_for()
    }

    fn lacks_a_picture(&self) -> bool {
        self.sink().viewer.as_ref().is_some_and(|viewer| !viewer.settled)
    }

    fn service(&self) {
        let mut sink = self.sink();
        sink.go_on();
        sink.let_in();
        let Sink { ends, viewer: Some(viewer), .. } = &mut *sink else { return };
        let Some(end) = &mut ends[viewer.place] else { return };
        // One that goes says so by its end of the pipe, which is no error to speak of.
        if viewer.hear(end).is_err() {
            sink.send_away();
        }
        sink.talk();
    }

    /// Here, as this thread is the only one that a graphics driver may hold up.
    fn close(&self) {
        let mut sink = self.sink();
        sink.send_away();
        sink.studio.wait();
    }
}

#[cfg(test)]
pub(crate) mod tests;
