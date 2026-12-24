// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What goes through the pipes between the VMM and the program that serves the folders. A pair of pipes carries one
//! connection of the guest's after another, and each has a number, so that what was still on its way when one ended
//! isn't taken for the next one's.
//!
//! Neither side trusts the other: the guest may have taken over either.

use std::io::{self, ErrorKind, Read, Write};

/// The most bytes in one frame.
pub const MOST: usize = 64 << 10;
const HEADER: usize = 12;

/// What a frame says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// The guest has connected.
    Open = 1,
    /// Bytes of the connection, either way.
    Data = 2,
    /// The connection has ended, whichever side says so.
    Close = 3,
}

/// The start of a frame. Its bytes are in the buffer that it was read into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    /// The connection's number.
    pub connection: u32,
}

/// Writes one frame. `data` is at most [`MOST`] bytes, and there is some only in [`Kind::Data`].
pub fn write(mut to: impl Write, kind: Kind, connection: u32, data: &[u8]) -> io::Result<()> {
    if data.len() > MOST {
        return Err(io::Error::new(ErrorKind::InvalidInput, "too much for one frame"));
    }
    let mut frame = Vec::with_capacity(HEADER + data.len());
    frame.extend_from_slice(&[kind as u8, 0, 0, 0]);
    frame.extend_from_slice(&connection.to_le_bytes());
    frame.extend_from_slice(&(data.len() as u32).to_le_bytes());
    frame.extend_from_slice(data);
    to.write_all(&frame)
}

/// Reads one frame, and its bytes into `data`. There is none once the other side has closed its end between two.
pub fn read(mut from: impl Read, data: &mut Vec<u8>) -> io::Result<Option<Frame>> {
    data.clear();
    let mut header = [0; HEADER];
    let mut there = 0;
    while there < HEADER {
        match from.read(&mut header[there..]) {
            Ok(0) if there == 0 => return Ok(None),
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(read) => there += read,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let word = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    let invalid = |why| io::Error::new(ErrorKind::InvalidData, why);
    let kind = match word(0) {
        1 => Kind::Open,
        2 => Kind::Data,
        3 => Kind::Close,
        _ => return Err(invalid("a frame of no known kind")),
    };
    let length = word(8) as usize;
    if length > MOST || (length != 0) != (kind == Kind::Data) {
        return Err(invalid("a frame with a wrong length"));
    }
    data.resize(length, 0);
    from.read_exact(data)?;
    Ok(Some(Frame { kind, connection: word(4) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_come_out_as_they_went_in() {
        let mut pipe = Vec::new();
        write(&mut pipe, Kind::Open, 7, b"").unwrap();
        write(&mut pipe, Kind::Data, 7, &[3; MOST]).unwrap();
        write(&mut pipe, Kind::Close, u32::MAX, b"").unwrap();
        let (mut from, mut data) = (&pipe[..], Vec::new());
        assert_eq!(read(&mut from, &mut data).unwrap(), Some(Frame { kind: Kind::Open, connection: 7 }));
        assert_eq!(read(&mut from, &mut data).unwrap(), Some(Frame { kind: Kind::Data, connection: 7 }));
        assert_eq!(data, [3; MOST]);
        let last = read(&mut from, &mut data).unwrap();
        assert_eq!((last, data.len()), (Some(Frame { kind: Kind::Close, connection: u32::MAX }), 0));
        assert_eq!(read(&mut from, &mut data).unwrap(), None);
    }

    #[test]
    fn a_frame_that_is_none_is_refused_before_there_is_room_for_it() {
        let frame = |kind: u32, length: u32| [kind, 1, length].map(u32::to_le_bytes).concat();
        for (bytes, why) in [
            (frame(0, 0), ErrorKind::InvalidData),
            (frame(4, 0), ErrorKind::InvalidData),
            (frame(0x102, 1), ErrorKind::InvalidData),
            (frame(2, 0), ErrorKind::InvalidData),
            (frame(2, MOST as u32 + 1), ErrorKind::InvalidData),
            (frame(2, u32::MAX), ErrorKind::InvalidData),
            (frame(1, 1), ErrorKind::InvalidData),
            (frame(2, 5), ErrorKind::UnexpectedEof),
            (frame(1, 0)[..5].to_vec(), ErrorKind::UnexpectedEof),
        ] {
            assert_eq!(read(&bytes[..], &mut Vec::new()).unwrap_err().kind(), why, "{bytes:?}");
        }
        assert!(write(Vec::new(), Kind::Data, 1, &[0; MOST + 1]).is_err());
    }
}
