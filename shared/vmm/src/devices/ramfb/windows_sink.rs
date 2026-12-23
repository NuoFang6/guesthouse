// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `--frame-sock` on Windows, where it is a named pipe: the guest's picture for a viewer of the same user, in
//! the packets of `guesthouse_frames_core::wire` that a Linux guest's screen sends to the same viewer.
//!
//! A viewer gets a ring of textures of its own, put in its process as handles that only read. It gets nothing
//! of the guest's RAM. The graphics card fills one of them for each picture that differs from the last, see
//! [`super::gpu`].
//!
//! Nothing here waits for a viewer. One that is slow gets the newest picture once it gives a texture back, and
//! one that hangs has at most two rings and a few hundred bytes waiting for it. A new viewer takes the place
//! of the old one, as on Linux.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::sync::{Mutex, MutexGuard};

use guesthouse_frames_core::wire::{Handles, Packet, Reassembly};
use guesthouse_frames_core::{Colour, Descriptor, Format, Frame, Hello, Message, Release, Ring};

use super::gpu::{Gpu, Picture, Texture};
use super::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, RamFbConfig,
    RamFbFrameSink,
};
use crate::mem::GuestMemory;
use crate::os::{ClientProcess, PipeEnd, RawObject, serve_pipe};

/// The one with a viewer, and one for the next to come to.
const PLACES: usize = 2;
/// One on the viewer's screen, one on its way there, and one to fill.
const RING_SLOTS: usize = 3;
/// How much is read of a viewer that says too much, before others get their turn.
const MOST_READS: usize = 16;
/// The rows of a picture lie one after the other.
const LINEAR: u64 = 0;
/// `DXGI_SHARED_RESOURCE_READ`
const ONLY_READ: u32 = 0x8000_0000;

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

struct Slots {
    generation: u32,
    textures: Vec<Texture>,
    /// Which of them the viewer has.
    out: [bool; RING_SLOTS],
    /// Width, height and format.
    shape: (u32, u32, u32),
}

struct Viewer {
    place: usize,
    process: ClientProcess,
    incoming: Reassembly,
    unsent: VecDeque<u8>,
    /// What it takes, once it has said so.
    formats: Option<Vec<Format>>,
    ring: Option<Slots>,
    /// The ring before this one, and how many of its textures the viewer still has.
    last_ring: Option<(u32, usize)>,
    /// The picture it has, by where that is and what it hashes to.
    has: Option<(RamFbConfig, u64)>,
    /// The guest's format that it doesn't take, once that was said.
    refused: Option<u32>,
}

impl Viewer {
    fn say(&mut self, packet: &Packet) {
        self.unsent.extend(packet.encode());
    }

    fn flush(&mut self, end: &mut PipeEnd) -> io::Result<()> {
        while !self.unsent.is_empty() {
            match end.write(self.unsent.as_slices().0) {
                Ok(sent) => drop(self.unsent.drain(..sent)),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// An error is a viewer to let go of.
    fn hear(&mut self, end: &mut PipeEnd) -> io::Result<()> {
        let mut buf = [0; 4096];
        for _ in 0..MOST_READS {
            match end.read(&mut buf) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(len) => self.incoming.feed(&buf[..len]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            }
            while let Some(packet) = self.incoming.take().map_err(io::Error::other)? {
                self.take(packet)?;
            }
        }
        Ok(())
    }

    fn take(&mut self, packet: Packet) -> io::Result<()> {
        match (packet, self.formats.is_some()) {
            (Packet::Message(Message::Hello(Hello { formats, .. })), false) => self.formats = Some(formats),
            (Packet::Message(Message::Release(release)), true) => self.gets_back(release),
            // There is no cursor and nothing to wait for. The size is the guest's own choice here, and keys
            // go to `--input-sock`. A viewer that serves Linux guests too says all of it anyway.
            (Packet::Message(Message::CursorWanted | Message::SyncWanted), true)
            | (Packet::Mode(_) | Packet::Input(_) | Packet::Clipboard(_), true) => {}
            _ => return Err(io::Error::other("a packet that no viewer sends, or not then")),
        }
        Ok(())
    }

    fn gets_back(&mut self, Release { generation, slot }: Release) {
        if let Some(ring) = self.ring.as_mut().filter(|ring| ring.generation == generation) {
            if let Some(out) = ring.out.get_mut(slot as usize) {
                *out = false;
            }
        } else if let Some((_, out)) = self.last_ring.as_mut().filter(|(old, _)| *old == generation) {
            *out = out.saturating_sub(1);
        }
    }

    /// Whether a picture could be sent to it now. If not, it says something before one can.
    fn takes_a_picture(&self) -> bool {
        self.formats.is_some()
            && self.unsent.is_empty()
            && self.ring.as_ref().is_none_or(|ring| ring.out.contains(&false))
    }

    /// Make the ring for pictures of this shape, and put it in the viewer's process.
    fn new_ring(&mut self, gpu: &Gpu, generation: u32, shape: (u32, u32, u32)) -> io::Result<()> {
        let (width, height, fourcc) = shape;
        let textures = (0..RING_SLOTS).map(|_| gpu.texture(width, height, fourcc));
        let textures = textures.collect::<io::Result<Vec<_>>>()?;
        let handles = textures.iter().map(|texture| self.process.give(texture.handle(), ONLY_READ));
        let handles = handles.collect::<io::Result<_>>()?;
        self.last_ring =
            self.ring.take().map(|ring| (ring.generation, ring.out.iter().filter(|&&out| out).count()));
        let size = u64::from(width) * 4 * u64::from(height);
        self.say(&Packet::Message(Message::Ring(Ring { generation, slots: RING_SLOTS as u32, size })));
        self.say(&Packet::Handles(Handles { generation, handles }));
        self.ring = Some(Slots { generation, textures, out: [false; RING_SLOTS], shape });
        Ok(())
    }
}

struct Sink {
    ends: Vec<PipeEnd>,
    viewer: Option<Viewer>,
    /// There from a viewer's first picture until it goes, so a machine that nobody looks at needs no card.
    gpu: Option<Gpu>,
    picture: Option<Picture>,
    rings: u32,
    frames: u64,
}

impl Sink {
    fn let_in(&mut self) {
        for place in 0..self.ends.len() {
            if self.viewer.as_ref().is_some_and(|viewer| viewer.place == place)
                || !matches!(self.ends[place].accept(), Ok(true))
            {
                continue;
            }
            match self.ends[place].client_process() {
                Ok(process) => {
                    self.send_away();
                    self.viewer = Some(Viewer {
                        place,
                        process,
                        incoming: Reassembly::default(),
                        unsent: VecDeque::new(),
                        formats: None,
                        ring: None,
                        last_ring: None,
                        has: None,
                        refused: None,
                    });
                }
                Err(e) => {
                    eprintln!("guesthouse-vmm: --frame-sock: a viewer can't be given pictures: {e}");
                    self.free(place);
                }
            }
        }
    }

    /// Have a place wait for the next viewer.
    fn free(&mut self, place: usize) {
        if let Err(e) = self.ends[place].disconnect() {
            eprintln!("guesthouse-vmm: --frame-sock takes fewer viewers from here on: {e}");
            self.ends.remove(place);
            if let Some(viewer) = self.viewer.as_mut().filter(|viewer| viewer.place > place) {
                viewer.place -= 1;
            }
        }
    }

    fn send_away(&mut self) {
        (self.picture, self.gpu) = (None, None);
        if let Some(gone) = self.viewer.take() {
            self.free(gone.place);
        }
    }

    /// Whether the viewer was sent a picture that it didn't have. An error is a viewer to let go of.
    fn publish(&mut self, mem: &GuestMemory, cfg: &RamFbConfig) -> io::Result<bool> {
        let Some(viewer) = self.viewer.as_mut().filter(|viewer| viewer.takes_a_picture()) else {
            return Ok(false);
        };
        let Some(fourcc) = format_for(viewer.formats.as_deref().unwrap_or_default(), cfg.fourcc) else {
            if viewer.refused.replace(cfg.fourcc) != Some(cfg.fourcc) {
                let name = String::from_utf8_lossy(&cfg.fourcc.to_le_bytes()).into_owned();
                eprintln!("guesthouse-vmm: --frame-sock: the viewer can't show the guest's format, {name}");
            }
            return Ok(false);
        };
        if self.gpu.is_none() {
            self.gpu = Some(Gpu::new()?);
        }
        let gpu = self.gpu.as_mut().expect("made above");
        if self.picture.as_ref().is_none_or(|picture| picture.cfg != *cfg) {
            let length = cfg.stride as usize * cfg.height as usize;
            let offset = mem.checked_offset(cfg.addr, length);
            let offset = offset.ok_or_else(|| io::Error::other("the picture isn't in guest RAM"))?;
            // SAFETY: guest RAM's own section, a whole number of MiB long, and the picture was just found to
            // be in it.
            self.picture = Some(unsafe { gpu.picture(mem.as_raw_object(), offset, cfg) }?);
        }
        let picture = self.picture.as_ref().expect("made above");

        let shape = (cfg.width, cfg.height, fourcc);
        let new_ring = viewer.ring.as_ref().is_none_or(|ring| ring.shape != shape);
        // A guest that changes its mode all the time would fill a viewer that hangs with textures.
        if new_ring && viewer.last_ring.is_some_and(|(_, out)| out > 0) {
            return Ok(false);
        }
        let hash = picture.hash();
        if viewer.has == Some((*cfg, hash)) {
            return Ok(false);
        }
        if new_ring {
            self.rings = self.rings.wrapping_add(1);
            viewer.new_ring(gpu, self.rings, shape)?;
        }
        let ring = viewer.ring.as_mut().expect("made above");
        let slot = ring.out.iter().position(|&out| !out).expect("looked for above, or a new ring");
        if let Err(e) = gpu.copy(picture, &ring.textures[slot]) {
            let ring = viewer.ring.take();
            std::mem::forget(ring);
            if let Some(gpu) = self.gpu.take() {
                gpu.abandon(self.picture.take());
            }
            return Err(e);
        }
        ring.out[slot] = true;
        self.frames += 1;
        let descriptor = Descriptor {
            width: cfg.width,
            height: cfg.height,
            stride: cfg.width * 4,
            offset: 0,
            format: Format { fourcc, modifier: LINEAR },
            colour: Colour::SRGB,
        };
        let (generation, slot) = (ring.generation, slot as u32);
        let frame = Frame { generation, slot, sequence: self.frames, descriptor };
        viewer.say(&Packet::Message(Message::Frame(frame)));
        viewer.has = Some((*cfg, hash));
        viewer.flush(&mut self.ends[viewer.place])?;
        Ok(true)
    }
}

/// The pipe, with its name taken.
pub struct FramePipeRamFbSink(Mutex<Sink>);

impl FramePipeRamFbSink {
    /// Take `name`, the full name of a pipe, `\\.\pipe\...`.
    pub fn bind(name: &OsStr) -> io::Result<Self> {
        let ends = serve_pipe(name, PLACES)?;
        Ok(Self(Mutex::new(Sink { ends, viewer: None, gpu: None, picture: None, rings: 0, frames: 0 })))
    }

    fn sink(&self) -> MutexGuard<'_, Sink> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl RamFbFrameSink for FramePipeRamFbSink {
    /// Never asked for, as [`Self::publish_in_place`] always answers.
    fn publish_frame(&self, _width: u32, _height: u32, _stride: u32, _fourcc: u32, _pixels: &[u8]) {}

    fn publish_in_place(&self, mem: &GuestMemory, cfg: &RamFbConfig) -> Option<bool> {
        let mut sink = self.sink();
        Some(sink.publish(mem, cfg).unwrap_or_else(|e| {
            eprintln!("guesthouse-vmm: --frame-sock: the viewer is sent away: {e}");
            sink.send_away();
            false
        }))
    }

    fn poll_interests(&self) -> Vec<(RawObject, bool)> {
        let sink = self.sink();
        let mut events: Vec<_> = sink.ends.iter().map(|end| (end.input_event(), false)).collect();
        if let Some(viewer) = sink.viewer.as_ref().filter(|viewer| !viewer.unsent.is_empty()) {
            events.push((sink.ends[viewer.place].output_event(), true));
        }
        events
    }

    fn has_viewers(&self) -> bool {
        self.sink().viewer.as_ref().is_some_and(Viewer::takes_a_picture)
    }

    fn lacks_a_picture(&self) -> bool {
        self.sink().viewer.as_ref().is_some_and(|viewer| viewer.has.is_none())
    }

    fn service(&self) {
        let mut sink = self.sink();
        sink.let_in();
        let Sink { ends, viewer: Some(viewer), .. } = &mut *sink else { return };
        let end = &mut ends[viewer.place];
        // One that goes says so by its end of the pipe, which is no error to speak of.
        if viewer.hear(end).and_then(|()| viewer.flush(end)).is_err() {
            sink.send_away();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
