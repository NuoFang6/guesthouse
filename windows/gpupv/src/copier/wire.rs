//! What the VMM and the copier say to each other, and the VMM and the process of a program of the guest's about it.
//!
//! All of it is short and of a fixed form. Nobody believes the other side: what isn't exactly as it is written here
//! is an error, and the numbers are checked where they are used.

use std::io::{self, ErrorKind, Read, Write};

use guesthouse_messages::queue::Rectangle;
use guesthouse_messages::wire::{put_u32, put_u64, u32_at, u64_at};

use crate::picture::bounds::{Size, is_inside_both};
use crate::picture::describe::LONGEST_SIDE;
use crate::picture::pages::{MOST_BYTES, PIXEL};
use crate::{Place, Vendor};

/// The rows of a picture have to be a multiple of this long for a card to copy them.
const ROW_STEP: u32 = 256;
/// The most that Direct3D may write about a surface. It's some hundred bytes.
pub const MOST_DATA: usize = LONGEST_TEXT;

/// The longest word, with a reason in it, and the longest text in one.
const LONGEST: usize = 1024;
const LONGEST_TEXT: usize = LONGEST - 16;

/// Which card the copies are made on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// The guest's card. Without a place there may be only one of this maker's.
    Card(Vendor, Option<Place>),
    /// Windows' own renderer, which works in software. Only a test's copier takes it.
    Warp,
}

/// How many bytes a picture has whose rows are so far apart. `None` if no card copies one like that, or if it's too
/// large.
pub fn bytes_in_rows((width, height): Size, pitch: u32) -> Option<u64> {
    let line = u64::from(width) * PIXEL as u64;
    let is_right = line > 0 && line <= u64::from(pitch) && pitch.is_multiple_of(ROW_STEP);
    let bytes = u64::from(pitch) * u64::from(height);
    (is_right && has_right_sides((width, height)) && bytes <= MOST_BYTES).then_some(bytes)
}

/// Neither side may be longer than Direct3D allows, however few bytes the picture has.
fn has_right_sides((width, height): Size) -> bool {
    (1..=LONGEST_SIDE).contains(&width) && (1..=LONGEST_SIDE).contains(&height)
}

/// Whether this can be what Direct3D writes about a surface: no longer than that, and not only zeros.
pub fn is_direct3ds(data: &[u8]) -> bool {
    data.len() <= MOST_DATA && data.iter().any(|byte| *byte != 0)
}

/// Asks for what Direct3D writes about memory for such a picture. It makes some for that, and nobody else gets to see
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    pub number: u64,
    pub size: Size,
    /// How far its rows are apart. `None` for a picture that lies as Direct3D and the card's driver want it.
    pub pitch: Option<u32>,
}

impl Model {
    pub fn is_right(&self) -> bool {
        let (width, height) = self.size;
        match self.pitch {
            Some(pitch) => bytes_in_rows(self.size, pitch).is_some(),
            None => {
                has_right_sides(self.size)
                    && u64::from(width) * u64::from(height) * PIXEL as u64 <= MOST_BYTES
            }
        }
    }
}

/// A copy of a part of a surface to the start of the buffer, in rows without gaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub number: u64,
    pub surface: u64,
    /// Of the whole surface, as the guest has it.
    pub size: Size,
    pub part: Rectangle,
    /// How far its rows are apart, if it was made with the [`Model`] for such rows. Direct3D knows how others lie.
    pub pitch: Option<u32>,
    /// How many milliseconds the guest still waits for it. What takes longer is refused before the card gets it.
    pub within: u32,
}

impl Order {
    /// How large the part is. Good only if [`Self::bytes`] is.
    pub fn picture(&self) -> Size {
        let Rectangle { left, top, right, bottom } = self.part;
        (right.saturating_sub(left).max(0) as u32, bottom.saturating_sub(top).max(0) as u32)
    }

    /// How much it needs of the buffer. `None` if the part isn't inside of the surface, or is too large, or if the
    /// surface can't have such rows.
    pub fn bytes(&self) -> Option<u64> {
        let (width, height) = self.picture();
        let bytes = u64::from(width).checked_mul(u64::from(height))?.checked_mul(PIXEL as u64)?;
        let has_right_rows = self.pitch.is_none_or(|pitch| bytes_in_rows(self.size, pitch).is_some());
        let is_inside = is_inside_both(&self.part, (0, 0), self.size, (width, height));
        let is_right = has_right_rows && is_inside && has_right_sides((width, height));
        (is_right && bytes > 0 && bytes <= MOST_BYTES).then_some(bytes)
    }
}

/// A copy that is in the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Made {
    /// Direct3D's number for how the pixels are made up.
    pub format: i32,
    pub has_red_first: bool,
    /// Microseconds from the order to the card's end.
    pub by_card: u32,
    /// The same for the processor, from there to the buffer.
    pub by_processor: u32,
}

/// Why there is no copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotMade {
    /// It can't be copied like this, or not now. Others can.
    Refused,
    /// The copier hasn't started yet.
    NotYet,
    /// The card or its driver failed or took too long, and there are no more copies.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Word {
    /// From a program to the VMM: there will be copies soon.
    Prepare,
    /// From a program to the VMM, and from there to the copier: a handle to a shared surface. It's good in
    /// the process that says it or that it's said to, and is the reader's to close.
    Open { surface: u64, handle: u64 },
    /// The same way.
    Forget { surface: u64 },
    /// The same way.
    Copy(Order),
    /// The same way.
    Model(Model),
    /// From the VMM to the copier, before all others.
    Start(Screen),
    /// From the VMM to both: a section for the pictures, in the place of the last one.
    Buffer { handle: u64, bytes: u64 },
    /// From the copier to the VMM. The text says which card it is, for the log.
    Ready(String),
    /// From the copier to the VMM: there is no card, and why.
    NoCard(String),
    /// From the VMM to the program: the copier has this one from now on. Until then it may have waited for the start.
    Begun { number: u64 },
    /// From the copier to the VMM, and from there to the program.
    Copied { number: u64, made: Made },
    /// The same way.
    Modelled { number: u64, data: Vec<u8> },
    /// The same way.
    NotCopied { number: u64, kind: NotMade, why: String },
}

impl Word {
    const PREPARE: u32 = 1;
    const OPEN: u32 = 2;
    const FORGET: u32 = 3;
    const COPY: u32 = 4;
    const START: u32 = 5;
    const BUFFER: u32 = 6;
    const READY: u32 = 7;
    const NO_CARD: u32 = 8;
    const COPIED: u32 = 9;
    const NOT_COPIED: u32 = 10;
    const MODEL: u32 = 11;
    const MODELLED: u32 = 12;
    const BEGUN: u32 = 13;

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Prepare => words(&[Self::PREPARE], &[], ""),
            Self::Begun { number } => words(&[Self::BEGUN], &[*number], ""),
            Self::Model(Model { number, size, pitch }) => {
                words(&[Self::MODEL, size.0, size.1, pitch.unwrap_or(0)], &[*number], "")
            }
            Self::Modelled { number, data } => {
                let mut bytes = words(&[Self::MODELLED], &[*number], "");
                bytes.extend_from_slice(data);
                bytes
            }
            Self::Open { surface, handle } => words(&[Self::OPEN], &[*surface, *handle], ""),
            Self::Forget { surface } => words(&[Self::FORGET], &[*surface], ""),
            Self::Copy(Order { number, surface, size, part, pitch, within }) => {
                let [left, top, right, bottom] =
                    [part.left, part.top, part.right, part.bottom].map(|side| side as u32);
                let pitch = pitch.unwrap_or(0);
                let short = [Self::COPY, size.0, size.1, left, top, right, bottom, pitch, *within];
                words(&short, &[*number, *surface], "")
            }
            Self::Start(screen) => {
                let (screen, at) = match *screen {
                    Screen::Card(Vendor::Amd, at) => (1, at),
                    Screen::Card(Vendor::Nvidia, at) => (2, at),
                    Screen::Warp => (3, None),
                };
                let [bus, device, function] = at.map_or([0; 3], |at| [at.bus, at.device, at.function]);
                words(&[Self::START, screen, u32::from(at.is_some()), bus, device, function], &[], "")
            }
            Self::Buffer { handle, bytes } => words(&[Self::BUFFER], &[*handle, *bytes], ""),
            Self::Ready(text) => words(&[Self::READY], &[], text),
            Self::NoCard(why) => words(&[Self::NO_CARD], &[], why),
            Self::Copied { number, made: Made { format, has_red_first, by_card, by_processor } } => {
                let red = u32::from(*has_red_first);
                let short = [Self::COPIED, *format as u32, red, *by_card, *by_processor];
                words(&short, &[*number], "")
            }
            Self::NotCopied { number, kind, why } => {
                let kind = match kind {
                    NotMade::Refused => 1,
                    NotMade::NotYet => 2,
                    NotMade::Failed => 3,
                };
                words(&[Self::NOT_COPIED, kind], &[*number], why)
            }
        }
    }

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let short = |at: usize| u32_at(bytes, 4 * at).ok();
        // The long ones are behind `after` short ones.
        let long = |after: usize, at: usize| u64_at(bytes, 4 * after + 8 * at).ok();
        let is_long = |shorts: usize, longs: usize| (bytes.len() == 4 * shorts + 8 * longs).then_some(());
        let text = |after: usize| {
            let text = bytes.get(after..).filter(|text| text.len() <= LONGEST_TEXT)?;
            String::from_utf8(text.to_vec()).ok()
        };
        Some(match short(0)? {
            Self::PREPARE => is_long(1, 0).map(|()| Self::Prepare)?,
            Self::OPEN => {
                is_long(1, 2)?;
                Self::Open { surface: long(1, 0)?, handle: long(1, 1)? }
            }
            Self::FORGET => {
                is_long(1, 1)?;
                Self::Forget { surface: long(1, 0)? }
            }
            Self::COPY => {
                is_long(9, 2)?;
                let side = |at| short(at).map(|side| side as i32);
                let part = Rectangle { left: side(3)?, top: side(4)?, right: side(5)?, bottom: side(6)? };
                let size = (short(1)?, short(2)?);
                let pitch = short(7).filter(|pitch| *pitch != 0);
                let (number, surface, within) = (long(9, 0)?, long(9, 1)?, short(8)?);
                Self::Copy(Order { number, surface, size, part, pitch, within })
            }
            Self::BEGUN => {
                is_long(1, 1)?;
                Self::Begun { number: long(1, 0)? }
            }
            Self::MODEL => {
                is_long(4, 1)?;
                let size = (short(1)?, short(2)?);
                Self::Model(Model { number: long(4, 0)?, size, pitch: short(3).filter(|pitch| *pitch != 0) })
            }
            Self::MODELLED => {
                let data = bytes.get(12..).filter(|data| data.len() <= MOST_DATA)?.to_vec();
                Self::Modelled { number: long(1, 0)?, data }
            }
            Self::START => {
                is_long(6, 0)?;
                let place = Place { bus: short(3)?, device: short(4)?, function: short(5)? };
                let at = match (short(2)?, place) {
                    (0, Place { bus: 0, device: 0, function: 0 }) => None,
                    (1, place) => Some(place),
                    _ => return None,
                };
                Self::Start(match (short(1)?, at) {
                    (1, at) => Screen::Card(Vendor::Amd, at),
                    (2, at) => Screen::Card(Vendor::Nvidia, at),
                    (3, None) => Screen::Warp,
                    _ => return None,
                })
            }
            Self::BUFFER => {
                is_long(1, 2)?;
                Self::Buffer { handle: long(1, 0)?, bytes: long(1, 1)? }
            }
            Self::READY => Self::Ready(text(4)?),
            Self::NO_CARD => Self::NoCard(text(4)?),
            Self::COPIED => {
                is_long(5, 1)?;
                let has_red_first = match short(2)? {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                let format = short(1)? as i32;
                let made = Made { format, has_red_first, by_card: short(3)?, by_processor: short(4)? };
                Self::Copied { number: long(5, 0)?, made }
            }
            Self::NOT_COPIED => {
                let kind = match short(1)? {
                    1 => NotMade::Refused,
                    2 => NotMade::NotYet,
                    3 => NotMade::Failed,
                    _ => return None,
                };
                Self::NotCopied { number: long(2, 0)?, kind, why: text(16)? }
            }
            _ => return None,
        })
    }

    /// Writes it to a pipe, with its length before it.
    pub fn send(&self, to: &mut impl Write) -> io::Result<()> {
        let word = self.encode();
        let mut bytes = Vec::with_capacity(word.len() + 4);
        put_u32(&mut bytes, word.len() as u32);
        bytes.extend_from_slice(&word);
        to.write_all(&bytes)
    }

    /// The next one from a pipe. `None` if the other side has closed it.
    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        let mut length = [0; 4];
        match from.read(&mut length[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => {}
            // Windows' word for the other end being closed.
            Err(e) if e.kind() == ErrorKind::BrokenPipe => return Ok(None),
            Err(e) => return Err(e),
        }
        from.read_exact(&mut length[1..])?;
        let length = u32::from_le_bytes(length) as usize;
        if length > LONGEST {
            return Err(io::Error::other(format!("a word of {length} bytes")));
        }
        let mut bytes = vec![0; length];
        from.read_exact(&mut bytes)?;
        Self::parse(&bytes).map(Some).ok_or_else(|| io::Error::other("a word that makes no sense"))
    }
}

/// As much of the text as there is room for.
fn words(short: &[u32], long: &[u64], text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(64);
    short.iter().for_each(|&value| put_u32(&mut bytes, value));
    long.iter().for_each(|&value| put_u64(&mut bytes, value));
    let end = (0..=text.len().min(LONGEST_TEXT)).rev().find(|&end| text.is_char_boundary(end));
    bytes.extend_from_slice(&text.as_bytes()[..end.unwrap_or(0)]);
    bytes
}

#[cfg(test)]
mod tests;
