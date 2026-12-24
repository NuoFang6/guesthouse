// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The messages of Hyper-V's screen, in both directions. Numbers are little-endian and nothing is aligned.
//!
//! The layouts are those of `vm/devices/uidevices/src/video/protocol.rs` in Microsoft's OpenVMM (MIT licence).
//! What the guest sends is read here and nowhere else, and is no longer than its packet.

use super::edid;
use crate::devices::vmbus::proto::{le16, le32, le64};

/// The kinds of message, as the guest and we number them.
const VERSION_REQUEST: u32 = 1;
const VERSION_RESPONSE: u32 = 2;
const VIDEO_MEMORY: u32 = 3;
const VIDEO_MEMORY_ACK: u32 = 4;
const SITUATION: u32 = 5;
const SITUATION_ACK: u32 = 6;
const POINTER_POSITION: u32 = 7;
const POINTER_SHAPE: u32 = 8;
const FEATURE_CHANGE: u32 = 9;
const DIRT: u32 = 10;
const BIOS_INFO_REQUEST: u32 = 11;
const BIOS_INFO_RESPONSE: u32 = 12;
const RESOLUTIONS_REQUEST: u32 = 13;
const RESOLUTIONS_RESPONSE: u32 = 14;
const CAPABILITIES_REQUEST: u32 = 15;
const CAPABILITIES_RESPONSE: u32 = 16;

/// What the pipe puts before each message: that it is one, and its length.
const PIPE_HEADER: usize = 8;
const PIPE_DATA: u32 = 1;
/// The kind and the length once more. OpenVMM counts only what comes after it, and Linux all of it, so nobody
/// goes by that.
const HEADER: usize = 8;

/// Every version so far is a 3, up to 3.5. A minor number only says what a guest knows, and does so in its lower
/// byte. From this one on it takes an EDID with a change.
const MAJOR: u16 = 3;
const MINOR_WITH_EDID: u16 = 4;
/// Yes, and the guest may ask again later.
const ACCEPTED: u8 = 2;

/// The most sizes that a guest has room for.
const MOST_SIZES: usize = 64;

/// What a guest may choose from, the one to begin with first. Any other size that it draws in is shown too.
///
/// Linux takes the widest and the highest of them for its limits. Each fits into the video memory.
pub(super) const SIZES: [(u16, u16); 33] = [
    (1920, 1080),
    (800, 600),
    (1024, 768),
    (1152, 864),
    (1280, 720),
    (1280, 768),
    (1280, 800),
    (1280, 960),
    (1280, 1024),
    (1360, 768),
    (1366, 768),
    (1400, 1050),
    (1440, 900),
    (1600, 900),
    (1600, 1200),
    (1680, 1050),
    (1920, 1200),
    (1920, 1440),
    (2048, 1152),
    (2048, 1536),
    (2560, 1080),
    (2560, 1440),
    (2560, 1600),
    (2880, 1800),
    (3200, 1800),
    (3440, 1440),
    (3840, 1600),
    (3840, 2160),
    (3840, 2400),
    (5120, 1440),
    (5120, 2160),
    (5120, 2880),
    (7680, 4320),
];

/// The size nearest to what a viewer has room for that a guest can be asked for.
pub(super) fn nearest(width: u32, height: u32) -> (u16, u16) {
    let side = |side: u32, least| side.clamp(least, edid::MOST.into()) as u16;
    // Two pixels are the least that a timing counts in on some monitors.
    (side(width, 640) & !1, side(height, 480) & !1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Version {
    pub major: u16,
    pub minor: u16,
}

impl Version {
    pub fn is_known(self) -> bool {
        self.major == MAJOR
    }

    fn takes_edid(self) -> bool {
        self.minor & 0xff >= MINOR_WITH_EDID
    }
}

/// What the guest shows of its video memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Output {
    pub is_on: bool,
    pub offset: u32,
    pub depth: u8,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
}

/// A piece of a pointer's picture. Large ones come in several.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ShapePart<'a> {
    /// From 0 on, and [`Self::LAST`] for the last one or the only one.
    pub index: u8,
    /// 32 bits a pixel. Otherwise there are two pictures of one bit a pixel.
    pub is_coloured: bool,
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub data: &'a [u8],
}

impl ShapePart<'_> {
    pub const LAST: u8 = 0xff;
}

/// A part of the screen, up to but not including `right` and `bottom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rectangle {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rectangle {
    /// Whether any of it is on a screen of this size.
    pub fn is_on(self, width: u32, height: u32) -> bool {
        let shown = |from: i32, to: i32, size: u32| i64::from(from.max(0)) < i64::from(to).min(size.into());
        shown(self.left, self.right, width) && shown(self.top, self.bottom, height)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Request<'a> {
    Version(Version),
    /// Where the guest wants its video memory, or that it wants it no longer.
    VideoMemory {
        context: u64,
        at: Option<u64>,
    },
    /// `None` from a guest that has no screen at all.
    Situation {
        context: u64,
        output: Option<Output>,
    },
    PointerPosition {
        x: i32,
        y: i32,
        visible: bool,
    },
    PointerShape(ShapePart<'a>),
    Changes(Vec<Rectangle>),
    BiosInfo,
    Sizes {
        most: u8,
    },
    Capabilities,
}

/// Why a message isn't taken.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Wrong {
    TooShort,
    Unknown(u32),
}

/// The front `N` bytes of a message's body, which has to have them.
fn front<const N: usize>(body: &[u8]) -> Result<&[u8; N], Wrong> {
    body.first_chunk().ok_or(Wrong::TooShort)
}

/// What the guest says with one packet. That is filled up to eight bytes, so the pipe's own length counts.
pub(super) fn parse(packet: &[u8]) -> Result<Request<'_>, Wrong> {
    let (pipe, rest) = packet.split_at_checked(PIPE_HEADER).ok_or(Wrong::TooShort)?;
    if le32(pipe, 0) != PIPE_DATA {
        return Err(Wrong::Unknown(le32(pipe, 0)));
    }
    let message = rest.get(..le32(pipe, 4) as usize).ok_or(Wrong::TooShort)?;
    let (header, body) = message.split_at_checked(HEADER).ok_or(Wrong::TooShort)?;
    Ok(match le32(header, 0) {
        VERSION_REQUEST => {
            let body = front::<4>(body)?;
            Request::Version(Version { major: le16(body, 0), minor: le16(body, 2) })
        }
        VIDEO_MEMORY => {
            let body = front::<17>(body)?;
            Request::VideoMemory { context: le64(body, 0), at: (body[8] != 0).then(|| le64(body, 9)) }
        }
        SITUATION => {
            let context = le64(front::<9>(body)?, 0);
            let output = if body[8] == 0 {
                None
            } else {
                // There is never more than one.
                let body = front::<27>(body)?;
                Some(Output {
                    is_on: body[9] != 0,
                    offset: le32(body, 10),
                    depth: body[14],
                    width: le32(body, 15),
                    height: le32(body, 19),
                    pitch: le32(body, 23),
                })
            };
            Request::Situation { context, output }
        }
        POINTER_POSITION => {
            let body = front::<10>(body)?;
            let [x, y] = [2, 6].map(|at| le32(body, at).cast_signed());
            Request::PointerPosition { x, y, visible: body[0] != 0 }
        }
        POINTER_SHAPE => {
            let (body, data) = body.split_at_checked(18).ok_or(Wrong::TooShort)?;
            let [width, height, hot_x, hot_y] = [2, 6, 10, 14].map(|at| le32(body, at));
            Request::PointerShape(ShapePart {
                index: body[0],
                is_coloured: body[1] != 0,
                width,
                height,
                hot_x,
                hot_y,
                data,
            })
        }
        DIRT => {
            let count = usize::from(front::<2>(body)?[1]);
            let rectangles = body[2..].get(..count * 16).ok_or(Wrong::TooShort)?;
            let read = |bytes: &[u8; 16]| {
                let [left, top, right, bottom] = [0, 4, 8, 12].map(|at| le32(bytes, at).cast_signed());
                Rectangle { left, top, right, bottom }
            };
            Request::Changes(rectangles.as_chunks::<16>().0.iter().map(read).collect())
        }
        BIOS_INFO_REQUEST => Request::BiosInfo,
        RESOLUTIONS_REQUEST => Request::Sizes { most: front::<1>(body)?[0] },
        CAPABILITIES_REQUEST => Request::Capabilities,
        kind => return Err(Wrong::Unknown(kind)),
    })
}

fn message(kind: u32, body: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(PIPE_HEADER + HEADER + body.len());
    for number in [PIPE_DATA, (HEADER + body.len()) as u32, kind, body.len() as u32] {
        packet.extend(number.to_le_bytes());
    }
    packet.extend(body);
    packet
}

pub(super) fn version_response(asked: Version) -> Vec<u8> {
    let mut body = [asked.major.to_le_bytes(), asked.minor.to_le_bytes()].concat();
    body.push(if asked.is_known() { ACCEPTED } else { 0 });
    // One screen.
    body.push(1);
    message(VERSION_RESPONSE, &body)
}

/// The guest may draw there from now on.
pub(super) fn video_memory_ack(context: u64) -> Vec<u8> {
    message(VIDEO_MEMORY_ACK, &context.to_le_bytes())
}

pub(super) fn situation_ack(context: u64) -> Vec<u8> {
    message(SITUATION_ACK, &context.to_le_bytes())
}

/// Asks the guest to tell of changed areas, of its pointer and of its situation. Linux tells of none before. The
/// monitor that comes along likes `size` best, which is the one that the guest was given to begin with.
pub(super) fn feature_change(version: Version, size: (u16, u16)) -> Vec<u8> {
    let mut body = vec![1; 4];
    if version.takes_edid() {
        body.extend(edid::block(size));
    }
    message(FEATURE_CHANGE, &body)
}

/// The list of sizes with `first` before all others, or as much of it as the guest has room for.
pub(super) fn sizes(most: u8, first: (u16, u16)) -> Vec<u8> {
    let others = SIZES.into_iter().filter(|size| *size != first);
    let sizes = std::iter::once(first).chain(others).take(MOST_SIZES.min(most.into()));
    let sizes: Vec<_> = sizes.collect();
    let mut body = edid::block(first).to_vec();
    // How many, which of them is the one to begin with, and that they are our own choice.
    body.extend([sizes.len() as u8, 0, 0]);
    for (width, height) in sizes {
        body.extend(width.to_le_bytes());
        body.extend(height.to_le_bytes());
    }
    message(RESOLUTIONS_RESPONSE, &body)
}

/// That this is a machine whose driver may be stopped, as one of Hyper-V's second generation.
pub(super) fn bios_info() -> Vec<u8> {
    let mut body = [0; 16];
    body[0] = 1;
    message(BIOS_INFO_RESPONSE, &body)
}

/// There are none: the guest isn't to lock itself when a viewer goes.
pub(super) fn capabilities() -> Vec<u8> {
    message(CAPABILITIES_RESPONSE, &[0; 64])
}

#[cfg(test)]
mod tests;
