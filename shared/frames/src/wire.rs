//! The frame messages on a byte stream between a guest and its host, as a Hyper-V socket carries
//! them. `frame-socket` has a packet per message and passes buffers as file descriptors; here each
//! packet is length-prefixed, and the packets the stream needs of its own go beside the messages:
//!
//! - [`Packet::Handles`]: right after a [`Ring`](crate::Ring), the buffer of each slot as the host
//!   knows it. A Linux guest shares its compositor's buffers with the host and sends the host's
//!   handle values; for a Windows guest the host makes the buffers and the handles go the other way.
//! - [`Packet::NoPicture`]: the guest's screen is off or blanked, so there is no frame to show.
//! - [`Packet::Mode`]: the size and refresh the viewer's window wants the guest's screen to be.
//! - [`Packet::CursorImage`]: right after a [`CursorShape`](crate::CursorShape), its pixels, which
//!   `frame-socket` passes as a sealed file.
//! - [`Packet::Input`]: the viewer's keyboard and pointer, one [`Input`] line as its body.
//! - [`Packet::SlotsWanted`]: from a Windows guest's display driver, which can't share its own
//!   buffers with the host: the ring it wants the host to make, and the process to put it in. The
//!   host answers with [`Packet::Handles`], each slot's handle in that process.
//!
//! A packet is a little-endian u32 length, then that many bytes: the magic number, the wire's
//! version, the kind, and the body. A [`Packet::Message`]'s body is the message's own bytes, as
//! [`Message::encode`](crate::Message::encode) makes them. Everything here can come from a guest,
//! so [`Reassembly`] caps a packet's length and every count, and refuses a packet it can't read
//! rather than guessing.

use std::fmt;

use crate::input::Input;
use crate::{DecodeError, MOST_SLOTS, Message};

pub mod coalesce;

/// The Hyper-V socket port (as a Linux guest's vsock port) a guest's screen listens on, and a
/// host connects to: "GH".
pub const GUEST_PORT: u32 = 0x4748;
/// A Windows guest's session helper, beside its display driver on [`GUEST_PORT`]: the viewer's
/// keyboard and pointer ([`Packet::Input`]) and its window's size ([`Packet::Mode`]) go here, as only
/// a process in the user's session can put input in or change the display's mode: "GI".
pub const SESSION_PORT: u32 = 0x4749;
/// Goes up with any change to the wire's own bytes. The messages inside have their own version.
pub const WIRE_VERSION: u16 = 1;
/// The longest packet a peer may send: a cursor's picture is the largest thing that travels.
pub const MOST_PACKET: u32 = 1 << 20;
/// The longest UTF-8 clipboard text carried on the stream.
pub const MOST_CLIPBOARD_BYTES: usize = 256 * 1024;
const MAGIC: [u8; 4] = *b"GHGW";
const MESSAGE: u16 = 1;
const HANDLES: u16 = 2;
const NO_PICTURE: u16 = 3;
const MODE: u16 = 4;
const CURSOR_IMAGE: u16 = 5;
const INPUT: u16 = 6;
const SLOTS_WANTED: u16 = 7;
const CLIPBOARD: u16 = 8;
const HEADER: usize = 8;

/// The buffers of a ring's slots, in slot order, as handle values in the process that opens them, or as places in
/// the memory that a producer shares with its viewer ([`crate::memory`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handles {
    pub generation: u32,
    pub handles: Vec<u64>,
}

/// The guest's screen as the viewer's window would have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Thousandths of a hertz. 0 lets the guest choose.
    pub refresh_millihertz: u32,
}

/// A cursor's pixels: BGRA, straight alpha, `pitch * height` bytes of the [`CursorShape`] with
/// the same `shape`, which came just before. The viewer checks the shape (`fits`) and that the
/// pixels are as long as it says before it draws them.
///
/// [`CursorShape`]: crate::CursorShape
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorImage {
    pub shape: u32,
    pub pixels: Vec<u8>,
}

/// A ring a guest wants the host to make: `slots` textures of this size and DXGI format, shared
/// with a keyed mutex, in the guest process `process_id`. Key 0 is the guest's to write, key 1 the
/// host's to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotsWanted {
    pub generation: u32,
    pub slots: u32,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
    pub process_id: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    Message(Message),
    Handles(Handles),
    NoPicture,
    Mode(Mode),
    CursorImage(CursorImage),
    Input(Input),
    SlotsWanted(SlotsWanted),
    Clipboard(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    NotOurs,
    OtherVersion(u16),
    UnknownKind(u16),
    /// Longer than [`MOST_PACKET`], or too short for its kind.
    BadLength(u32),
    Malformed,
    Message(DecodeError),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOurs => f.write_str("this is not a guest frame stream"),
            Self::OtherVersion(version) => {
                write!(f, "the peer's stream is version {version}, and this is {WIRE_VERSION}")
            }
            Self::UnknownKind(kind) => write!(f, "packet kind {kind} is unknown"),
            Self::BadLength(length) => write!(f, "a packet of {length} bytes can't be right"),
            Self::Malformed => f.write_str("a packet doesn't read as its kind"),
            Self::Message(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for WireError {}

impl Packet {
    /// The packet's bytes, length first, ready to write to the stream.
    pub fn encode(&self) -> Vec<u8> {
        let (kind, body) = match self {
            Self::Message(message) => (MESSAGE, message.encode()),
            Self::Handles(handles) => {
                let mut body = Vec::with_capacity(8 + handles.handles.len() * 8);
                body.extend(handles.generation.to_le_bytes());
                body.extend((handles.handles.len() as u32).to_le_bytes());
                for handle in &handles.handles {
                    body.extend(handle.to_le_bytes());
                }
                (HANDLES, body)
            }
            Self::NoPicture => (NO_PICTURE, Vec::new()),
            Self::Mode(mode) => {
                let mut body = Vec::with_capacity(12);
                body.extend(mode.width.to_le_bytes());
                body.extend(mode.height.to_le_bytes());
                body.extend(mode.refresh_millihertz.to_le_bytes());
                (MODE, body)
            }
            Self::CursorImage(image) => {
                let mut body = Vec::with_capacity(4 + image.pixels.len());
                body.extend(image.shape.to_le_bytes());
                body.extend(&image.pixels);
                (CURSOR_IMAGE, body)
            }
            Self::Input(input) => (INPUT, input.line().into_bytes()),
            Self::SlotsWanted(wanted) => {
                let mut body = Vec::with_capacity(28);
                for number in
                    [wanted.generation, wanted.slots, wanted.width, wanted.height, wanted.dxgi_format]
                {
                    body.extend(number.to_le_bytes());
                }
                body.extend(wanted.process_id.to_le_bytes());
                (SLOTS_WANTED, body)
            }
            Self::Clipboard(text) => (CLIPBOARD, text.as_bytes().to_vec()),
        };
        let length = (HEADER + body.len()) as u32;
        let mut bytes = Vec::with_capacity(4 + length as usize);
        bytes.extend(length.to_le_bytes());
        bytes.extend(MAGIC);
        bytes.extend(WIRE_VERSION.to_le_bytes());
        bytes.extend(kind.to_le_bytes());
        bytes.extend(body);
        bytes
    }

    /// One packet's bytes, without its length.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        if bytes.len() < HEADER {
            return Err(WireError::BadLength(bytes.len() as u32));
        }
        if bytes[..4] != MAGIC {
            return Err(WireError::NotOurs);
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != WIRE_VERSION {
            return Err(WireError::OtherVersion(version));
        }
        let kind = u16::from_le_bytes([bytes[6], bytes[7]]);
        let body = &bytes[HEADER..];
        match kind {
            MESSAGE => Message::decode(body).map(Self::Message).map_err(WireError::Message),
            HANDLES => {
                let generation = u32_at(body, 0)?;
                let count = u32_at(body, 4)?;
                if count > MOST_SLOTS || body.len() != 8 + count as usize * 8 {
                    return Err(WireError::Malformed);
                }
                let handles =
                    body[8..].as_chunks::<8>().0.iter().map(|chunk| u64::from_le_bytes(*chunk)).collect();
                Ok(Self::Handles(Handles { generation, handles }))
            }
            NO_PICTURE if body.is_empty() => Ok(Self::NoPicture),
            MODE if body.len() == 12 => Ok(Self::Mode(Mode {
                width: u32_at(body, 0)?,
                height: u32_at(body, 4)?,
                refresh_millihertz: u32_at(body, 8)?,
            })),
            CURSOR_IMAGE if body.len() >= 4 => {
                Ok(Self::CursorImage(CursorImage { shape: u32_at(body, 0)?, pixels: body[4..].to_vec() }))
            }
            INPUT => std::str::from_utf8(body)
                .ok()
                .and_then(Input::parse)
                .map(Self::Input)
                .ok_or(WireError::Malformed),
            SLOTS_WANTED if body.len() == 28 => {
                let slots = u32_at(body, 4)?;
                if slots == 0 || slots > MOST_SLOTS {
                    return Err(WireError::Malformed);
                }
                Ok(Self::SlotsWanted(SlotsWanted {
                    generation: u32_at(body, 0)?,
                    slots,
                    width: u32_at(body, 8)?,
                    height: u32_at(body, 12)?,
                    dxgi_format: u32_at(body, 16)?,
                    process_id: u64::from_le_bytes(body[20..28].try_into().expect("eight bytes")),
                }))
            }
            CLIPBOARD if body.len() <= MOST_CLIPBOARD_BYTES => std::str::from_utf8(body)
                .map(|text| Self::Clipboard(text.to_owned()))
                .map_err(|_| WireError::Malformed),
            NO_PICTURE | MODE | CURSOR_IMAGE | SLOTS_WANTED | CLIPBOARD => Err(WireError::Malformed),
            other => Err(WireError::UnknownKind(other)),
        }
    }
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, WireError> {
    let four = bytes.get(at..at + 4).ok_or(WireError::Malformed)?;
    Ok(u32::from_le_bytes(four.try_into().expect("four bytes")))
}

/// Packets out of a byte stream, as the bytes arrive in pieces of any size.
#[derive(Debug, Default)]
pub struct Reassembly {
    bytes: Vec<u8>,
}

impl Reassembly {
    pub fn feed(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// The next whole packet, `Ok(None)` until one has arrived. After an error the stream can't be
    /// trusted to be at a packet's start again, so the caller ends it.
    pub fn take(&mut self) -> Result<Option<Packet>, WireError> {
        let Some(length) = self.bytes.get(..4) else { return Ok(None) };
        let length = u32::from_le_bytes(length.try_into().expect("four bytes"));
        if length > MOST_PACKET || (length as usize) < HEADER {
            return Err(WireError::BadLength(length));
        }
        let end = 4 + length as usize;
        if self.bytes.len() < end {
            return Ok(None);
        }
        let packet = Packet::decode(&self.bytes[4..end]);
        self.bytes.drain(..end);
        packet.map(Some)
    }
}

#[cfg(test)]
mod tests;
