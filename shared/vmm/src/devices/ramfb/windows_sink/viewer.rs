// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A viewer as the sink knows it: what it said, what it was told, and what it has.

use std::collections::VecDeque;
use std::io::{self, ErrorKind};

use guesthouse_frames_core::wire::{Handles, Packet, Reassembly};
use guesthouse_frames_core::{Format, Hello, Message, Release, Ring};

use super::super::RamFbConfig;
use super::pointer::Told;
use super::{RING_SLOTS, Shape};
use crate::os::{ClientProcess, PipeEnd, RawObject};

/// How much is read of a viewer that says too much, before others get their turn.
const MOST_READS: usize = 16;
/// `DXGI_SHARED_RESOURCE_READ`. A viewer can't draw on its textures by mistake then. One that means to can still
/// get itself more from Windows, and spoils only what it sees itself.
const ONLY_READ: u32 = 0x8000_0000;

/// What is written in one go.
struct Parcel {
    bytes: Vec<u8>,
    written: usize,
    /// Those in the viewer's process that it hears of by this. Once it has read all of the parcel they are its
    /// own to close, and until then nobody's but ours.
    handles: Vec<u64>,
}

pub(super) struct Viewer {
    pub(super) place: usize,
    /// Where its handles are put. Nothing for one that needs none.
    process: Option<ClientProcess>,
    incoming: Reassembly,
    /// What it has not read yet.
    unread: VecDeque<Parcel>,
    /// What it takes, once it has said so.
    pub(super) formats: Option<Vec<Format>>,
    /// The number of its ring, and which of the textures it has.
    ring: Option<(u32, [bool; RING_SLOTS])>,
    /// The ring before this one, and how many of its textures the viewer still has.
    last_ring: Option<(u32, usize)>,
    /// The name of the card that its textures are on.
    pub(super) card: Option<String>,
    /// The picture it has, by where that is and what it hashes to.
    pub(super) has: Option<(RamFbConfig, u64)>,
    /// Whether it got that once more after it had stopped changing. A picture may be copied while the guest
    /// draws, and then look half finished.
    pub(super) settled: bool,
    pub(super) pointer: Told,
    /// The size of its window, if it said so.
    pub(super) wanted: Option<(u32, u32)>,
}

impl Viewer {
    pub(super) fn new(place: usize, process: Option<ClientProcess>) -> Self {
        Self {
            place,
            process,
            incoming: Reassembly::default(),
            unread: VecDeque::new(),
            formats: None,
            ring: None,
            last_ring: None,
            card: None,
            has: None,
            settled: false,
            pointer: Told::default(),
            wanted: None,
        }
    }

    pub(super) fn say(&mut self, packet: &Packet) {
        self.unread.push_back(Parcel { bytes: packet.encode(), written: 0, handles: Vec::new() });
    }

    /// Whether it has read all that it was told.
    pub(super) fn is_up_to_date(&self) -> bool {
        self.unread.is_empty()
    }

    /// One parcel after the other, each once the last one was read.
    pub(super) fn flush(&mut self, end: &mut PipeEnd) -> io::Result<()> {
        while let Some(first) = self.unread.front_mut()
            && end.all_read()?
        {
            if first.written < first.bytes.len() {
                first.written += end.write(&first.bytes[first.written..])?;
            } else {
                self.unread.pop_front();
            }
        }
        Ok(())
    }

    /// An error is a viewer to let go of.
    pub(super) fn hear(&mut self, end: &mut PipeEnd) -> io::Result<()> {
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
            (Packet::Message(Message::CursorWanted), true) => self.pointer.is_wanted = true,
            (Packet::Mode(mode), true) => self.wanted = Some((mode.width, mode.height)),
            // There is nothing to wait for, and keys go to `--input-sock`. A viewer that serves Linux guests too
            // says all of it anyway.
            (Packet::Message(Message::SyncWanted), true)
            | (Packet::Input(_) | Packet::Clipboard(_), true) => {}
            _ => return Err(io::Error::other("a packet that no viewer sends, or not then")),
        }
        Ok(())
    }

    fn gets_back(&mut self, Release { generation, slot }: Release) {
        if let Some((_, out)) = self.ring.as_mut().filter(|(ring, _)| *ring == generation) {
            if let Some(out) = out.get_mut(slot as usize) {
                *out = false;
            }
        } else if let Some((_, out)) = self.last_ring.as_mut().filter(|(old, _)| *old == generation) {
            *out = out.saturating_sub(1);
        }
    }

    /// Whether it has not kept all that it was given.
    pub(super) fn has_room(&self) -> bool {
        self.ring.is_none_or(|(_, out)| out.contains(&false))
    }

    /// A texture to fill of the ring with this number.
    pub(super) fn free_slot(&self, generation: u32) -> Option<usize> {
        let (_, out) = self.ring.as_ref().filter(|(ring, _)| *ring == generation)?;
        out.iter().position(|&out| !out)
    }

    pub(super) fn knows_ring(&self, generation: u32) -> bool {
        self.ring.is_some_and(|(ring, _)| ring == generation)
    }

    /// A guest that changes its mode all the time would fill a viewer that hangs with textures.
    pub(super) fn may_get_a_ring(&self) -> bool {
        self.last_ring.is_none_or(|(_, out)| out == 0)
    }

    pub(super) fn has_taken(&mut self, slot: usize) {
        if let Some((_, out)) = &mut self.ring {
            out[slot] = true;
        }
    }

    /// Put a new ring's textures in its process, if they are handles, and tell it.
    pub(super) fn give_ring(
        &mut self,
        generation: u32,
        (width, height, _): Shape,
        textures: &[RawObject],
    ) -> io::Result<()> {
        let mut handles = Vec::new();
        for &texture in textures {
            let given = match &self.process {
                Some(process) => process.give(texture, ONLY_READ),
                None => Ok(texture as u64),
            };
            match given {
                Ok(handle) => handles.push(handle),
                Err(e) => {
                    self.take_back(&handles);
                    return Err(e);
                }
            }
        }
        let size = u64::from(width) * 4 * u64::from(height);
        let ring = Ring { generation, slots: textures.len() as u32, size };
        let mut bytes = Packet::Message(Message::Ring(ring)).encode();
        bytes.extend(Packet::Handles(Handles { generation, handles: handles.clone() }).encode());
        self.unread.push_back(Parcel { bytes, written: 0, handles });
        let new = (generation, [false; RING_SLOTS]);
        let old = self.ring.replace(new);
        self.last_ring = old.map(|(ring, out)| (ring, out.iter().filter(|&&out| out).count()));
        Ok(())
    }

    fn take_back(&self, handles: &[u64]) {
        if let Some(process) = &self.process {
            handles.iter().for_each(|&handle| process.take_back(handle));
        }
    }

    /// It was sent away, and `all_read` says whether it had read all that was written.
    pub(super) fn has_gone(mut self, all_read: bool) {
        if all_read && self.unread.front().is_some_and(|first| first.written == first.bytes.len()) {
            self.unread.pop_front();
        }
        for parcel in &self.unread {
            self.take_back(&parcel.handles);
        }
    }
}

#[cfg(test)]
impl Viewer {
    /// Handles in its process that it has not read of yet, as far as is known.
    pub(super) fn untold(&self) -> Vec<u64> {
        self.unread.iter().flat_map(|parcel| parcel.handles.clone()).collect()
    }
}

#[cfg(test)]
mod tests;
