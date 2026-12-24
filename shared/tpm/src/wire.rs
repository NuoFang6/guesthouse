// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a VMM and its TPM's process say to each other, each way through a pipe of its own.
//!
//! Neither trusts the other: what a guest sends may have taken the process over, and then it says what it
//! likes. So a frame has a head of fixed size, and what the head says is held to the limits before anything
//! more is read. None is longer than what fits into the TPM's registers.

use std::io::{self, Read, Write};

/// The longest command and the longest answer: the buffer of the TPM's registers, which is also the
/// reference TPM's `MAX_COMMAND_SIZE`.
pub const MOST: usize = 0x1000 - 0x80;
/// The shortest command and the shortest answer: a tag, a length and a code.
pub const LEAST: usize = 10;
/// Kind, a byte whose meaning is the kind's, the length of what follows, and the command's number.
const HEAD: usize = 8;

/// `TPM_RC_FAILURE` as a whole answer, which is what the guest gets from a TPM that is broken or gone.
pub const FAILURE: [u8; 10] = [0x80, 0x01, 0, 0, 0, 10, 0, 0, 0x01, 0x01];

/// What the VMM asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// The guest's command, sent while the guest has this locality. It is answered under its number, each in its turn.
    /// One that waited when the machine was reset is never run and answered all the same, so that the VMM knows of a
    /// process that hangs.
    Command { number: u32, locality: u8, command: Vec<u8> },
    /// The command with this number isn't wanted any more. It's still answered, if it wasn't yet.
    Cancel { number: u32 },
    /// The machine was reset, and the TPM with it. Has no answer.
    Reset,
}

/// What the TPM's process says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The state is read and whole, and the TPM waits for commands. Comes once, first.
    Ready,
    /// The answer to a command. `saved` says whether the TPM could last put its state on the disk. Without
    /// that the answer is an error.
    Answer { number: u32, saved: bool, answer: Vec<u8> },
}

const COMMAND: u8 = 1;
const CANCEL: u8 = 2;
const RESET: u8 = 3;
const READY: u8 = 0x81;
const ANSWER: u8 = 0x82;

impl Request {
    pub fn write(&self, to: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Command { number, locality, command } => write(to, COMMAND, *locality, *number, command),
            Self::Cancel { number } => write(to, CANCEL, 0, *number, &[]),
            Self::Reset => write(to, RESET, 0, 0, &[]),
        }
    }

    /// The next one, or `None` if the VMM is gone.
    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        let Some(Frame { kind, byte, number, body }) = read(from)? else { return Ok(None) };
        Ok(Some(match (kind, byte, body.len()) {
            (COMMAND, 0..=4, LEAST..) => Self::Command { number, locality: byte, command: body },
            (CANCEL, 0, 0) => Self::Cancel { number },
            (RESET, 0, 0) => Self::Reset,
            _ => return Err(nonsense()),
        }))
    }
}

impl Reply {
    pub fn write(&self, to: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Ready => write(to, READY, 0, 0, &[]),
            Self::Answer { number, saved, answer } => write(to, ANSWER, u8::from(*saved), *number, answer),
        }
    }

    /// The next one, or `None` if the process is gone. An answer is as long as it says itself.
    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        let Some(Frame { kind, byte, number, body }) = read(from)? else { return Ok(None) };
        Ok(Some(match (kind, byte, body.len()) {
            (READY, 0, 0) => Self::Ready,
            (ANSWER, 0 | 1, length @ LEAST..) if body[2..6] == (length as u32).to_be_bytes() => {
                Self::Answer { number, saved: byte == 1, answer: body }
            }
            _ => return Err(nonsense()),
        }))
    }
}

struct Frame {
    kind: u8,
    byte: u8,
    number: u32,
    body: Vec<u8>,
}

fn nonsense() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "what came through the pipe makes no sense")
}

/// In one piece, so that a frame is never in the pipe without its end for longer than it takes.
fn write(to: &mut impl Write, kind: u8, byte: u8, number: u32, body: &[u8]) -> io::Result<()> {
    if body.len() > MOST {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "too long for the pipe"));
    }
    let mut frame = Vec::with_capacity(HEAD + body.len());
    frame.extend([kind, byte]);
    frame.extend((body.len() as u16).to_le_bytes());
    frame.extend(number.to_le_bytes());
    frame.extend(body);
    to.write_all(&frame)?;
    to.flush()
}

fn read(from: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut head = [0; HEAD];
    let mut there = 0;
    while there < HEAD {
        match from.read(&mut head[there..]) {
            Ok(0) if there == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(more) => there += more,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // How Windows says that the other end was closed.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe && there == 0 => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    let [kind, byte, low, high, number @ ..] = head;
    let length = usize::from(u16::from_le_bytes([low, high]));
    if length > MOST {
        return Err(nonsense());
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    Ok(Some(Frame { kind, byte, number: u32::from_le_bytes(number), body }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(length: usize) -> Request {
        Request::Command { number: 7, locality: 3, command: vec![0xA5; length] }
    }

    fn answer(length: usize) -> Reply {
        let mut answer = vec![0x5A; length];
        answer[2..6].copy_from_slice(&(length as u32).to_be_bytes());
        Reply::Answer { number: u32::MAX, saved: false, answer }
    }

    #[test]
    fn what_goes_in_comes_out() {
        let requests = [command(LEAST), Request::Cancel { number: 9 }, command(MOST), Request::Reset];
        let mut pipe = Vec::new();
        requests.iter().for_each(|request| request.write(&mut pipe).unwrap());
        let mut pipe = pipe.as_slice();
        for request in requests {
            assert_eq!(Request::read(&mut pipe).unwrap(), Some(request));
        }
        assert_eq!(Request::read(&mut pipe).unwrap(), None);

        let replies = [Reply::Ready, answer(LEAST), answer(MOST)];
        let mut pipe = Vec::new();
        replies.iter().for_each(|reply| reply.write(&mut pipe).unwrap());
        let mut pipe = pipe.as_slice();
        for reply in replies {
            assert_eq!(Reply::read(&mut pipe).unwrap(), Some(reply));
        }
        assert_eq!(Reply::read(&mut pipe).unwrap(), None);
    }

    /// Gives its head and panics when more is asked for.
    struct OnlyAHead([u8; HEAD], bool);

    impl Read for OnlyAHead {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            assert!(!std::mem::replace(&mut self.1, true), "read past a head that is too long");
            into.copy_from_slice(&self.0);
            Ok(HEAD)
        }
    }

    #[test]
    fn a_length_is_checked_before_anything_is_read() {
        for length in [MOST as u16 + 1, u16::MAX] {
            let [low, high] = length.to_le_bytes();
            for kind in [COMMAND, ANSWER] {
                let head = [kind, 0, low, high, 0, 0, 0, 0];
                assert!(Request::read(&mut OnlyAHead(head, false)).is_err());
                assert!(Reply::read(&mut OnlyAHead(head, false)).is_err());
            }
        }
        assert!(command(MOST + 1).write(&mut Vec::new()).is_err());
    }

    #[test]
    fn what_makes_no_sense_is_refused() {
        let frame = |kind, byte, body: &[u8]| {
            let mut frame = Vec::new();
            write(&mut frame, kind, byte, 1, body).unwrap();
            frame
        };
        let requests = [
            frame(0, 0, &[]),
            frame(COMMAND, 5, &[0; LEAST]),     // There is no such locality.
            frame(COMMAND, 0, &[0; LEAST - 1]), // Too short for a command's head.
            frame(CANCEL, 0, &[0]),
            frame(RESET, 0, &[0]),
            frame(ANSWER, 0, &FAILURE),
            frame(COMMAND, 0, &[0; LEAST])[..HEAD + 3].to_vec(), // Ends in the middle,
            frame(COMMAND, 0, &[0; LEAST])[..HEAD - 1].to_vec(), // or in its head.
        ];
        for request in requests {
            assert!(Request::read(&mut request.as_slice()).is_err(), "{request:02x?}");
        }
        let mut longer = FAILURE.to_vec();
        longer.push(0);
        let replies = [
            frame(READY, 0, &[0]),
            frame(ANSWER, 2, &FAILURE),
            frame(ANSWER, 0, &longer),
            frame(ANSWER, 0, &FAILURE[..9]),
            frame(COMMAND, 0, &FAILURE),
        ];
        for reply in replies {
            assert!(Reply::read(&mut reply.as_slice()).is_err(), "{reply:02x?}");
        }
        assert!(Reply::read(&mut frame(ANSWER, 1, &FAILURE).as_slice()).unwrap().is_some());
    }
}
