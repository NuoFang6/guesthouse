//! What the VMM, the starter and whoever launches that say to each other. Each question has one answer, which comes
//! before the next question.

use std::io::{self, Read};

use guesthouse_messages::Malformed;

use super::MOST_PROCESSES;
use crate::pipe::{Packet, read};
use crate::resets::TooMany;
use crate::{ProgramId, Which};

/// Handles go by their numbers in the process that has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToStarter {
    /// The first packet, from whoever started it: the VMM's process, as a handle of the starter's own.
    Meet {
        vmm: u64,
        which: Which,
    },
    Start(ProgramId),
    /// The process that copies the guest's screen is to start. Nothing goes with it: the starter settles the rest.
    StartCopy,
    /// It wants to know what the starter has seen of the card.
    Look,
}

/// A process that was started and the VMM's ends of its pipes, as handles that the VMM has now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ends {
    pub process: u64,
    pub to: u64,
    pub from: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromStarter {
    /// It has met the VMM, which may ask from now on.
    Ready,
    Started(Ends),
    Refused(String),
    /// Nothing starts while nobody counts the card's resets. This says why there is no count, as that there is no
    /// such card.
    Uncounted(String),
    Looked(Looked),
}

/// What the starter knew of the card when it was asked. It asks Windows again and again, and not for this.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Looked {
    /// How often Windows has said its count of the card's resets. While this stays the same nobody counts them.
    pub times: u64,
    /// The card had to be reset too often. Nothing starts any more, and the starter ends all after
    /// [`super::LAST_WORD`].
    pub too_many: Option<TooMany>,
    /// Each process that runs by Windows' number for it, and how many bytes it has for the card if Windows says so.
    pub memory: Vec<(u32, Option<u64>)>,
}

/// All that a launcher is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Launch {
    /// The VMM's process, as a handle of the launcher's own.
    pub vmm: u64,
    pub machine: u128,
    pub which: Which,
}

/// The starter, as handles that the VMM has now, see [`super::VmmsStarter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Numbers {
    pub asks: u64,
    pub answers: u64,
    pub errors: u64,
    pub process: u64,
    pub job: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromLauncher {
    Launched(Numbers),
    Refused(String),
}

impl ToStarter {
    const MEET: u32 = 1;
    const START: u32 = 2;
    const LOOK: u32 = 3;
    const START_COPY: u32 = 4;

    pub fn encode(self) -> Vec<u8> {
        match self {
            Self::Meet { vmm, which } => Packet::new(Self::MEET).u64(vmm).which(which),
            Self::Start(id) => Packet::new(Self::START).u32(id.0),
            Self::Look => Packet::new(Self::LOOK),
            Self::StartCopy => Packet::new(Self::START_COPY),
        }
        .end()
    }

    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        read(from, |kind, body| match kind {
            Self::MEET => Ok(Self::Meet { vmm: body.u64()?, which: body.which()? }),
            Self::START => Ok(Self::Start(ProgramId(body.u32()?))),
            Self::LOOK => Ok(Self::Look),
            Self::START_COPY => Ok(Self::StartCopy),
            _ => Err(Malformed),
        })
    }
}

impl FromStarter {
    const READY: u32 = 1;
    const STARTED: u32 = 2;
    const REFUSED: u32 = 3;
    const LOOKED: u32 = 4;
    const UNCOUNTED: u32 = 5;
    /// In the place of a number of bytes that Windows doesn't say.
    const UNKNOWN: u64 = u64::MAX;

    pub(super) fn encode(&self) -> Vec<u8> {
        match self {
            Self::Ready => Packet::new(Self::READY),
            Self::Started(Ends { process, to, from, errors }) => {
                Packet::new(Self::STARTED).u64(*process).u64(*to).u64(*from).u64(*errors)
            }
            Self::Refused(why) => Packet::new(Self::REFUSED).rest(why.as_bytes()),
            Self::Uncounted(why) => Packet::new(Self::UNCOUNTED).rest(why.as_bytes()),
            Self::Looked(Looked { times, too_many, memory }) => {
                let packet = Packet::new(Self::LOOKED).u64(*times);
                let packet = packet.u32(too_many.map_or(0, TooMany::code)).u32(memory.len() as u32);
                memory.iter().fold(packet, |packet, (number, bytes)| {
                    packet.u32(*number).u64(bytes.unwrap_or(Self::UNKNOWN))
                })
            }
        }
        .end()
    }

    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        read(from, |kind, body| {
            Ok(match kind {
                Self::READY => Self::Ready,
                Self::STARTED => Self::Started(Ends {
                    process: body.u64()?,
                    to: body.u64()?,
                    from: body.u64()?,
                    errors: body.u64()?,
                }),
                Self::REFUSED => Self::Refused(body.text()?),
                Self::UNCOUNTED => Self::Uncounted(body.text()?),
                Self::LOOKED => {
                    let (times, code, count) = (body.u64()?, body.u32()?, body.u32()?);
                    let too_many = TooMany::of_code(code);
                    if count > MOST_PROCESSES || (code != 0 && too_many.is_none()) {
                        return Err(Malformed);
                    }
                    let mut one = || {
                        let (number, bytes) = (body.u32()?, body.u64()?);
                        Ok((number, Some(bytes).filter(|&bytes| bytes != Self::UNKNOWN)))
                    };
                    let memory = (0..count).map(|_| one()).collect::<Result<_, Malformed>>()?;
                    Self::Looked(Looked { times, too_many, memory })
                }
                _ => return Err(Malformed),
            })
        })
    }
}

impl Launch {
    const LAUNCH: u32 = 1;

    pub fn encode(self) -> Vec<u8> {
        let Self { vmm, machine, which } = self;
        let [high, low] = [machine >> 64, machine].map(|half| half as u64);
        Packet::new(Self::LAUNCH).u64(vmm).u64(high).u64(low).which(which).end()
    }

    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        read(from, |kind, body| {
            if kind != Self::LAUNCH {
                return Err(Malformed);
            }
            let (vmm, high, low) = (body.u64()?, body.u64()?, body.u64()?);
            let machine = u128::from(high) << 64 | u128::from(low);
            Ok(Self { vmm, machine, which: body.which()? })
        })
    }
}

impl FromLauncher {
    const LAUNCHED: u32 = 1;
    const REFUSED: u32 = 2;

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Launched(Numbers { asks, answers, errors, process, job }) => {
                let packet = Packet::new(Self::LAUNCHED);
                packet.u64(*asks).u64(*answers).u64(*errors).u64(*process).u64(*job)
            }
            Self::Refused(why) => Packet::new(Self::REFUSED).rest(why.as_bytes()),
        }
        .end()
    }

    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        read(from, |kind, body| {
            Ok(match kind {
                Self::LAUNCHED => Self::Launched(Numbers {
                    asks: body.u64()?,
                    answers: body.u64()?,
                    errors: body.u64()?,
                    process: body.u64()?,
                    job: body.u64()?,
                }),
                Self::REFUSED => Self::Refused(body.text()?),
                _ => return Err(Malformed),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use super::*;
    use crate::pipe::Kernel;
    use crate::{Place, Vendor};

    const NONE: Which = Which { kernel: Kernel::StandIn, vendor: Vendor::Nvidia, at: None };
    const REAL: Which = Which {
        kernel: Kernel::Windows,
        vendor: Vendor::Amd,
        at: Some(Place { bus: 11, device: 0, function: 1 }),
    };

    fn are_read_as_written<T: PartialEq + Debug>(
        packets: &[T],
        encode: impl Fn(&T) -> Vec<u8>,
        read: impl Fn(&mut &[u8]) -> io::Result<Option<T>>,
    ) {
        let bytes: Vec<u8> = packets.iter().flat_map(encode).collect();
        let mut from = &bytes[..];
        for packet in packets {
            assert_eq!(read(&mut from).unwrap().as_ref(), Some(packet));
        }
        assert_eq!(read(&mut from).unwrap(), None);
    }

    #[test]
    fn each_packet_is_read_as_it_was_written() {
        let to = [
            ToStarter::Meet { vmm: 0x1C, which: NONE },
            ToStarter::Meet { vmm: 0x20, which: REAL },
            ToStarter::Start(ProgramId(0x4000_0100)),
            ToStarter::Look,
            ToStarter::StartCopy,
        ];
        are_read_as_written(&to, |packet| packet.encode(), |from| ToStarter::read(from));
        let answers = [
            FromStarter::Ready,
            FromStarter::Started(Ends { process: 4, to: 8, from: 12, errors: 16 }),
            FromStarter::Refused("no".into()),
            FromStarter::Uncounted("no such card".into()),
            FromStarter::Looked(Looked::default()),
            FromStarter::Looked(Looked {
                times: 5,
                too_many: Some(TooMany::InAll),
                memory: vec![(7, Some(0)), (8, None)],
            }),
        ];
        are_read_as_written(&answers, FromStarter::encode, |from| FromStarter::read(from));

        let machine = 7 << 100 | 9;
        let launch = Launch { vmm: 0x24, machine, which: REAL };
        are_read_as_written(&[launch], |launch| launch.encode(), |from| Launch::read(from));
        let launched = [
            FromLauncher::Launched(Numbers { asks: 4, answers: 8, errors: 12, process: 16, job: 20 }),
            FromLauncher::Refused("not here".into()),
        ];
        are_read_as_written(&launched, FromLauncher::encode, |from| FromLauncher::read(from));
    }
}
