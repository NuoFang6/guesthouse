// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! RNDIS, the messages that are a network card. Numbers and layouts follow OpenVMM's `netvsp_protocol`.
//!
//! Each has its kind and its whole length before it. All offsets in one count from after those two.

use std::ops::Range;

use super::{Broken, word};

pub(super) const HEADER: usize = 8;

pub(super) const PACKET: u32 = 1;
pub(super) const INITIALIZE: u32 = 2;
pub(super) const HALT: u32 = 3;
pub(super) const QUERY: u32 = 4;
pub(super) const SET: u32 = 5;
pub(super) const INDICATE_STATUS: u32 = 7;
pub(super) const KEEPALIVE: u32 = 8;
/// Set in the kind of an answer.
pub(super) const COMPLETE: u32 = 0x8000_0000;

pub(super) const SUCCESS: u32 = 0;
pub(super) const NOT_SUPPORTED: u32 = 0xc000_00bb;
pub(super) const INVALID_DATA: u32 = 0xc001_0015;
pub(super) const MEDIA_CONNECT: u32 = 0x4001_000b;
pub(super) const MEDIA_DISCONNECT: u32 = 0x4001_000c;
pub(super) const OFFLOADS_NOW: u32 = 0x4002_0006;

/// The fields of a frame's message, after the header.
const PACKET_FIELDS: usize = 36;
/// What a message says about its frame beside the data, each with a length, a kind and an offset before it.
const INFO_HEADER: usize = 12;
const INFO_CHECKSUMS: u32 = 0;
const INFO_VLAN: u32 = 6;
/// Which piece of a packet a message has. The highest bit is for kinds that NDIS itself doesn't know.
const INFO_PIECE: u32 = 1 | 1 << 31;
/// Either of the two that go with a piece.
const INFO: usize = INFO_HEADER + 4;
const VLAN_ID: u32 = 0xfff0;

/// What the guest wants of the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Request<'a> {
    Initialize {
        id: u32,
    },
    Halt,
    Query {
        id: u32,
        oid: u32,
    },
    Set {
        id: u32,
        oid: u32,
        value: &'a [u8],
    },
    KeepAlive {
        id: u32,
    },
    /// Where the frames are in what was read.
    Frames(Vec<Range<usize>>),
    /// Frames of which one makes no sense. None of them is sent, and the driver hears that of this message.
    Refused(&'static str),
}

/// The part of `bytes` that a guest's offset and length name.
fn part(bytes: &[u8], offset: u32, len: u32) -> Option<Range<usize>> {
    let (start, len) = (usize::try_from(offset).ok()?, usize::try_from(len).ok()?);
    let end = start.checked_add(len)?;
    (end <= bytes.len()).then_some(start..end)
}

/// Reads what one NVSP message carries: one request, or one frame after the other.
pub(super) fn request(message: &[u8]) -> Result<Request<'_>, Broken> {
    if word(message, 0) == Some(PACKET) {
        return Ok(match frames(message) {
            Ok(frames) => Request::Frames(frames),
            Err(Broken(what)) => Request::Refused(what),
        });
    }
    let (kind, body) = first(message)?;
    let field = |at| word(body, at).ok_or(Broken("sent an RNDIS message that is too short"));
    Ok(match kind {
        INITIALIZE => Request::Initialize { id: field(0)? },
        HALT => Request::Halt,
        QUERY => Request::Query { id: field(0)?, oid: field(4)? },
        SET => {
            let value = part(body, field(12)?, field(8)?)
                .ok_or(Broken("set a value that is not in its RNDIS message"))?;
            Request::Set { id: field(0)?, oid: field(4)?, value: &body[value] }
        }
        KEEPALIVE => Request::KeepAlive { id: field(0)? },
        _ => return Err(Broken("sent an RNDIS message of an unknown kind")),
    })
}

/// The first message in `bytes`: its kind, and what follows its header.
fn first(bytes: &[u8]) -> Result<(u32, &[u8]), Broken> {
    let broken = Broken("sent an RNDIS message whose length is wrong");
    let (kind, len) = word(bytes, 0).zip(word(bytes, 4)).ok_or(broken)?;
    let body = usize::try_from(len).ok().and_then(|len| bytes.get(HEADER..len)).ok_or(broken)?;
    Ok((kind, body))
}

fn frames(message: &[u8]) -> Result<Vec<Range<usize>>, Broken> {
    let mut frames = Vec::new();
    let mut at = 0;
    while at < message.len() {
        let (kind, body) = first(&message[at..])?;
        if kind != PACKET {
            return Err(Broken("sent another RNDIS message behind a frame"));
        }
        let start = at + HEADER;
        if let Some(frame) = frame(body)? {
            frames.push(start + frame.start..start + frame.end);
        }
        at = start + body.len();
    }
    Ok(frames)
}

/// Where the frame is in the body of its message. `None` for one on a VLAN, as there are none here.
fn frame(body: &[u8]) -> Result<Option<Range<usize>>, Broken> {
    let mut fields = [0; PACKET_FIELDS / 4];
    for (n, field) in fields.iter_mut().enumerate() {
        *field = word(body, 4 * n).ok_or(Broken("sent a frame whose RNDIS message is too short"))?;
    }
    let [offset, len, oob_offset, oob_len, oob_count, info_offset, info_len, connection, _] = fields;
    if [oob_offset, oob_len, oob_count, connection] != [0; 4] {
        return Err(Broken("sent a frame with what no Ethernet card has"));
    }
    let frame = part(body, offset, len)
        .filter(|frame| !frame.is_empty())
        .ok_or(Broken("sent a frame that is not in its RNDIS message"))?;

    let broken = Broken("sent a frame with broken information about it");
    let info_offset = if info_len == 0 { 0 } else { info_offset };
    let mut infos = &body[part(body, info_offset, info_len).ok_or(broken)?];
    let mut vlan = false;
    while !infos.is_empty() {
        let (len, kind, offset) = (word(infos, 0), word(infos, 4), word(infos, 8));
        let (len, offset) = (len.ok_or(broken)? as usize, offset.ok_or(broken)? as usize);
        if len < INFO_HEADER || offset > len {
            return Err(broken);
        }
        let (info, rest) = infos.split_at_checked(len).ok_or(broken)?;
        // With only a priority in it, the number is 0.
        vlan |= kind == Some(INFO_VLAN) && word(info, offset).ok_or(broken)? & VLAN_ID != 0;
        infos = rest;
    }
    Ok((!vlan).then_some(frame))
}

/// A whole message of `kind` with these fields, and `rest` behind them.
fn message(kind: u32, fields: &[u32], rest: &[u8]) -> Vec<u8> {
    let len = HEADER + 4 * fields.len() + rest.len();
    let mut message = Vec::with_capacity(len);
    for field in [kind, len as u32].iter().chain(fields) {
        message.extend(field.to_le_bytes());
    }
    message.extend(rest);
    message
}

pub(super) fn initialized(id: u32) -> Vec<u8> {
    // Version 1.0 of RNDIS, a card without connections, for Ethernet. Up to 8 frames may be in one message, each
    // from a multiple of 8 on. The longest message is the one OpenVMM names, and no card sends as much.
    message(INITIALIZE | COMPLETE, &[id, SUCCESS, 1, 0, 1, 0, 8, 0xefff_ffff, 3, 0, 0], &[])
}

pub(super) fn queried(id: u32, answer: Result<Vec<u8>, u32>) -> Vec<u8> {
    let (status, value) = match answer {
        Ok(value) => (SUCCESS, value),
        Err(status) => (status, Vec::new()),
    };
    message(QUERY | COMPLETE, &[id, status, value.len() as u32, 16], &value)
}

pub(super) fn set(id: u32, status: u32) -> Vec<u8> {
    message(SET | COMPLETE, &[id, status], &[])
}

pub(super) fn alive(id: u32) -> Vec<u8> {
    message(KEEPALIVE | COMPLETE, &[id, SUCCESS], &[])
}

pub(super) fn status(status: u32, about: &[u8]) -> Vec<u8> {
    let offset = if about.is_empty() { 0 } else { 12 };
    message(INDICATE_STATUS, &[status, about.len() as u32, offset], about)
}

/// What comes before a frame of `len` bytes that starts `data_at` bytes into its message of `whole` bytes.
pub(super) fn before_frame(whole: u32, data_at: u32, len: u32) -> [u8; HEADER + PACKET_FIELDS] {
    let mut header = [0; HEADER + PACKET_FIELDS];
    let fields = [PACKET, whole, data_at - HEADER as u32, len];
    for (bytes, field) in header.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
        *bytes = field.to_le_bytes();
    }
    header
}

/// One of the pieces that a packet of joined frames comes in.
#[derive(Clone, Copy, Debug)]
pub(super) struct Piece {
    /// The same for all of a packet.
    pub packet: u16,
    pub first: bool,
    pub last: bool,
    pub ipv6: bool,
}

/// As [`before_frame`], for a piece. The first has the headers of the whole and says that its checksums are right.
pub(super) fn before_piece(
    whole: u32,
    data_at: u32,
    len: u32,
    piece: Piece,
) -> [u8; HEADER + PACKET_FIELDS + 2 * INFO] {
    const PIECE: u32 = 1;
    const FIRST: u32 = 1 << 1;
    const LAST: u32 = 1 << 2;
    const TCP_IS_RIGHT: u32 = 1 << 3;
    const IPV4_IS_RIGHT: u32 = 1 << 5;
    let Piece { packet, first, last, ipv6 } = piece;
    let flag = |set, flag| if set { flag } else { 0 };
    let flags = PIECE | flag(first, FIRST) | flag(last, LAST);
    // The version of this comes first.
    let which = 1 | flags << 8 | u32::from(packet) << 16;
    let right = TCP_IS_RIGHT | flag(!ipv6, IPV4_IS_RIGHT);

    let mut header = [0; HEADER + PACKET_FIELDS + 2 * INFO];
    header[..HEADER + PACKET_FIELDS].copy_from_slice(&before_frame(whole, data_at, len));
    let infos = if first { 2 } else { 1 };
    let mut put = |at: usize, field: u32| header[at..at + 4].copy_from_slice(&field.to_le_bytes());
    put(HEADER + 20, PACKET_FIELDS as u32);
    put(HEADER + 24, (infos * INFO) as u32);
    for (n, (kind, value)) in
        [(INFO_PIECE, which), (INFO_CHECKSUMS, right)].into_iter().take(infos).enumerate()
    {
        for (field, value) in [INFO as u32, kind, INFO_HEADER as u32, value].into_iter().enumerate() {
            put(HEADER + PACKET_FIELDS + n * INFO + 4 * field, value);
        }
    }
    header
}
