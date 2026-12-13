//! A viewer's side of a guest's frame stream ([`crate::wire`]), with no socket, window or GPU in it:
//! what it says first, what it makes of each packet, which frame to show and when a slot goes back.
//! The host's code feeds it the packets it reads, sends what [`GuestView::outgoing`] gives, opens the
//! handles it's told of and draws the frame [`GuestView::next_frame`] names.
//!
//! The guest is not trusted: a ring's handles must be its own, a frame must be in a slot of the ring
//! it names, a cursor's pixels must be as long as its shape says, and anything out of order ends the
//! stream ([`Refused`]). A frame that can't be shown is released straight away, so the guest never
//! runs out of slots because of this side.
//!
//! A Linux guest shares its own buffers and names them in a ring and its handles. A Windows guest
//! can't, so it asks the host to make its ring ([`Change::MakeSlots`]); the host makes the slots,
//! puts them in the guest's process and says so with [`GuestView::slots_made`]. From there the two
//! are the same: frames, releases and the cursor follow one set of rules.

use crate::input::Input;
use crate::viewing::{Newest, RingCheck, release};
use crate::wire::{CursorImage, Handles, Mode, Packet, SlotsWanted};
use crate::{CursorMove, CursorShape, Format, Frame, Hello, Message};

/// The guest broke the stream's rules. The host ends the stream and says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Handles for a ring that isn't the one that came last, or not one for each slot.
    StrayHandles,
    /// Cursor pixels with no shape before them, or not as many as the shape says.
    StrayCursorImage,
    /// A ring of host-made slots too big to make (wider or taller than [`MOST_SIDE`]).
    TooBig,
    /// A packet a guest never sends (a viewer's own, such as Hello or Mode).
    ViewerPacket,
}

/// A cursor's picture, checked: BGRA with straight alpha, `pitch` bytes a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorPicture {
    pub shape: CursorShape,
    pub pixels: Vec<u8>,
}

/// What the host should do after a packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A new ring's buffers, a handle each: open them, and let go of the old ring's.
    Buffers {
        generation: u32,
        handles: Vec<u64>,
    },
    /// There's a frame to show: ask [`GuestView::next_frame`].
    Frame,
    Cursor(CursorPicture),
    CursorMoved(CursorMove),
    /// The guest's screen is off: show nothing, or the last picture dimmed.
    NoPicture,
    /// A Windows guest wants a ring the host makes: make it, put it in its process, and answer
    /// with [`GuestView::slots_made`]. The old ring's slots go once their frames are given back.
    MakeSlots(SlotsWanted),
    Nothing,
}

/// The largest cursor this side takes, as the Linux host's viewer has it.
pub const MOST_CURSOR: u32 = 256;
/// The widest or tallest ring of host-made slots this side makes, as Direct3D's largest texture.
pub const MOST_SIDE: u32 = 16384;
/// The most bytes a pixel of a host-made slot takes (16-bit floating point, four channels).
const MOST_PIXEL: u64 = 8;

#[derive(Debug, Default)]
pub struct GuestView {
    ring: Option<RingCheck>,
    /// The ring's handles have come, so its frames can be shown.
    ready: bool,
    newest: Newest,
    shape: Option<CursorShape>,
    outgoing: Vec<Packet>,
}

impl GuestView {
    /// A new stream. What to say first goes out with the first [`GuestView::outgoing`].
    pub fn new(formats: Vec<Format>, refresh_millihertz: u32, mode: Option<Mode>) -> Self {
        let hello = Hello { formats, refresh_millihertz, peak_nits: 0, wants_memory: false };
        let mut outgoing =
            vec![Packet::Message(Message::Hello(hello)), Packet::Message(Message::CursorWanted)];
        outgoing.extend(mode.map(Packet::Mode));
        Self { outgoing, ..Self::default() }
    }

    /// A packet from the guest.
    pub fn take(&mut self, packet: Packet) -> Result<Change, Refused> {
        match packet {
            Packet::Message(Message::Ring(ring)) => {
                self.ring = Some(RingCheck::new(&ring));
                self.ready = false;
                if let Some(unshown) = self.newest.new_ring() {
                    self.outgoing.push(Packet::Message(Message::Release(unshown)));
                }
                Ok(Change::Nothing)
            }
            Packet::Handles(handles) => self.handles(handles),
            Packet::SlotsWanted(wanted) => {
                if wanted.width == 0
                    || wanted.height == 0
                    || wanted.width > MOST_SIDE
                    || wanted.height > MOST_SIDE
                {
                    return Err(Refused::TooBig);
                }
                self.ring = None;
                self.ready = false;
                if let Some(unshown) = self.newest.new_ring() {
                    self.outgoing.push(Packet::Message(Message::Release(unshown)));
                }
                Ok(Change::MakeSlots(wanted))
            }
            Packet::Message(Message::Frame(frame)) => Ok(self.frame(frame)),
            Packet::Message(Message::CursorShape(shape)) => {
                let small = shape.width <= MOST_CURSOR && shape.height <= MOST_CURSOR;
                self.shape = (small && shape.fits()).then_some(shape);
                Ok(Change::Nothing)
            }
            Packet::CursorImage(image) => self.cursor_image(image),
            Packet::Message(Message::CursorMove(position)) => Ok(Change::CursorMoved(position)),
            Packet::NoPicture => {
                if let Some(frame) = self.newest.take() {
                    self.outgoing.push(Packet::Message(Message::Release(release(frame))));
                }
                Ok(Change::NoPicture)
            }
            Packet::Message(Message::Light(_) | Message::RingSync(_) | Message::FrameSync(_)) => {
                Ok(Change::Nothing)
            }
            Packet::Message(
                Message::Release(_) | Message::Hello(_) | Message::CursorWanted | Message::SyncWanted,
            )
            | Packet::Mode(_)
            | Packet::Input(_)
            | Packet::Clipboard(_) => Err(Refused::ViewerPacket),
        }
    }

    fn handles(&mut self, handles: Handles) -> Result<Change, Refused> {
        let ring =
            self.ring.filter(|ring| !self.ready && ring.takes(&handles)).ok_or(Refused::StrayHandles)?;
        self.ready = true;
        Ok(Change::Buffers { generation: ring.generation, handles: handles.handles })
    }

    fn frame(&mut self, frame: Frame) -> Change {
        let shown = self.ready && self.ring.and_then(|ring| ring.slot(&frame)).is_some();
        if !shown {
            self.outgoing.push(Packet::Message(Message::Release(release(frame))));
            return Change::Nothing;
        }
        if let Some(older) = self.newest.arrived(frame) {
            self.outgoing.push(Packet::Message(Message::Release(older)));
        }
        Change::Frame
    }

    fn cursor_image(&mut self, image: CursorImage) -> Result<Change, Refused> {
        let shape =
            self.shape.take().filter(|shape| shape.shape == image.shape).ok_or(Refused::StrayCursorImage)?;
        let length = shape.pitch as usize * shape.height as usize;
        if image.pixels.len() != length {
            return Err(Refused::StrayCursorImage);
        }
        Ok(Change::Cursor(CursorPicture { shape, pixels: image.pixels }))
    }

    /// The frame to draw now, the newest that came, with its slot. Keep it while it's on screen, and
    /// give it back with [`GuestView::shown`] once something else is drawn in its place and the
    /// GPU has finished with it: after that the guest may free its buffer, so draw it no more.
    pub fn next_frame(&mut self) -> Option<Frame> {
        self.newest.take()
    }

    /// A frame drawn before is no longer on screen: its slot goes back to the guest, whatever ring
    /// it was in, so the guest may reuse or free its buffer.
    pub fn shown(&mut self, frame: Frame) {
        self.outgoing.push(Packet::Message(Message::Release(release(frame))));
    }

    /// The host made the ring a [`Change::MakeSlots`] asked for, and put it in the guest's process:
    /// `handles` are the slots there, in order. The guest is told, and its frames can be shown.
    pub fn slots_made(&mut self, wanted: SlotsWanted, handles: Vec<u64>) {
        let size = u64::from(wanted.width) * u64::from(wanted.height) * MOST_PIXEL;
        self.ring = Some(RingCheck { generation: wanted.generation, slots: wanted.slots, size });
        self.ready = true;
        self.outgoing.push(Packet::Handles(Handles { generation: wanted.generation, handles }));
    }

    /// The window wants the guest's screen this size.
    pub fn resize(&mut self, mode: Mode) {
        self.outgoing.push(Packet::Mode(mode));
    }

    /// The person's keyboard or pointer, for the guest.
    pub fn input(&mut self, input: Input) {
        self.outgoing.push(Packet::Input(input));
    }

    /// Plain text to place on a Windows guest's clipboard.
    pub fn clipboard(&mut self, text: String) {
        self.outgoing.push(Packet::Clipboard(text));
    }

    /// What to send the guest now.
    pub fn outgoing(&mut self) -> Vec<Packet> {
        std::mem::take(&mut self.outgoing)
    }
}

#[cfg(test)]
mod tests;
