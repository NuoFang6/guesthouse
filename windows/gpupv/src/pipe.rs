//! What a program's process and the VMM say to each other, over the process' standard input and output.
//!
//! Neither side waits for the other to read: the VMM has a thread for each direction of each process, and the
//! process has one that does nothing but take in what comes. So a question of the process' can be answered
//! while it is busy with a message.
//!
//! The process reads what the guest sends, and the VMM trusts what comes from it no more than the guest. All
//! that isn't exactly as it is written here ends the process.

use std::io::{self, ErrorKind, Read, Write};

use guesthouse_messages::Malformed;
use guesthouse_messages::notice::Notice;
use guesthouse_messages::wire::{put_u32, put_u64, u32_at, u64_at};

use crate::copier::wire::Word;
use crate::driver::SharedKind;
use crate::goods::Goods;
use crate::guest::Span;
use crate::jailed::Jail;
use crate::link::Behind;
use crate::program::Limits;
use crate::{Place, ProgramId, Vendor, Which};

/// The longest body. The guest's longest message and the driver's longest answer are far shorter.
pub const LONGEST: usize = 8 << 20;
/// Runs of memory that a guest can have.
const MOST_SPANS: usize = 64;

/// Each packet's kind and the length of what follows this.
const HEADER: usize = 8;

/// Who answers the calls for the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kernel {
    /// Windows, with the PC's own card.
    Windows,
    /// The tests' stand-in, which touches no card.
    StandIn,
}

/// The first packet a process gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    pub which: Which,
    pub program: ProgramId,
    /// The guest said so.
    pub is_32_bit: bool,
    pub limits: Limits,
    /// The process' handle to the guest's memory, and what is where in it. Only for the guest's kernel.
    pub memory: Option<(u64, Vec<Span>)>,
}

/// Something shared, on its way between two processes. The VMM copies a handle from one into the other, and each
/// of them is told its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shared {
    pub handle: u64,
    pub kind: SharedKind,
}

impl Shared {
    fn is_resource(self) -> bool {
        self.kind == SharedKind::Resource
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToProgram {
    Start(Start),
    /// In the place of a start: it only says whether it can open this card, and ends.
    Try(Which),
    Message {
        /// The answer names it.
        number: u64,
        linux: bool,
        /// What an object is shared by, if this message makes one that is.
        share_by: u32,
        given: Option<Shared>,
        bytes: Vec<u8>,
    },
    /// Where the guest finds what was shown, or that there is no room.
    Shown {
        number: u64,
        at: Option<u64>,
    },
    Hidden {
        number: u64,
    },
    /// How much it got, or how much is left, whichever it asked. `None` if it can't have what it asked for.
    Taken {
        number: u64,
        amount: Option<u64>,
    },
    /// About the screen's copies.
    Copier(Word),
}

/// What a message did about shared objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharing {
    None,
    Offered(Shared, Behind),
    Opened,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromProgram {
    /// Before all others, as the VMM says nothing to a process that isn't jailed.
    Jailed(Jail),
    /// The card is there. The text says which, for the log. Nothing of the guest's was read before this.
    Ready {
        card: String,
        /// How much memory it has of its own, and how much of the PC's it may use.
        own: u64,
        shared: u64,
    },
    /// It isn't, and why. The process ends.
    Failed(String),
    Answer {
        number: u64,
        sharing: Sharing,
        bytes: Vec<u8>,
    },
    Show {
        number: u64,
        address: u64,
        bytes: u64,
        writable: bool,
    },
    Hide {
        number: u64,
        at: u64,
    },
    Notice(Notice),
    /// This sync object, which wakes an event of the guest's, was signaled.
    Rang(u32),
    /// Of the picture's part.
    Tell(Vec<u8>),
    LetGo(u32),
    /// The memory that it shared as this one is gone from here.
    Unmade(u64),
    /// It wants so much, at least.
    Take {
        number: u64,
        goods: Goods,
        amount: u64,
    },
    /// It wants to know how much it could have.
    Left {
        number: u64,
        goods: Goods,
    },
    GiveBack {
        goods: Goods,
        amount: u64,
    },
    /// Work that was held back.
    Held(Vec<u8>),
    /// The card stopped its work, which hung or used memory that isn't there.
    WorkFailed,
    /// The guest's driver gave a device up that the card had done nothing wrong for.
    GaveUp,
    /// It can't go on, and why. It's to be ended.
    Stuck(String),
    /// About the screen's copies.
    Copier(Word),
}

/// A packet that is being written.
pub(crate) struct Packet(Vec<u8>);

impl Packet {
    pub(crate) fn new(kind: u32) -> Self {
        let mut bytes = Vec::with_capacity(64);
        put_u32(&mut bytes, kind);
        put_u32(&mut bytes, 0);
        Self(bytes)
    }

    pub(crate) fn u32(mut self, value: u32) -> Self {
        put_u32(&mut self.0, value);
        self
    }

    pub(crate) fn u64(mut self, value: u64) -> Self {
        put_u64(&mut self.0, value);
        self
    }

    fn shared(self, shared: Option<Shared>) -> Self {
        let Some(Shared { handle, kind }) = shared else { return self.u32(0).u64(0) };
        let kind = match kind {
            SharedKind::Resource => 1,
            SharedKind::MonitoredFence => 2,
            SharedKind::OlderSync => 3,
        };
        self.u32(kind).u64(handle)
    }

    pub(crate) fn which(self, which: Which) -> Self {
        let Which { kernel, vendor, at } = which;
        let packet = self.u32(u32::from(kernel == Kernel::StandIn)).u32(vendor.pci().into());
        let packet = packet.u32(u32::from(at.is_some()));
        let numbers = at.map_or([0; 3], |at| [at.bus, at.device, at.function]);
        numbers.into_iter().fold(packet, Packet::u32)
    }

    pub(crate) fn rest(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    pub(crate) fn end(mut self) -> Vec<u8> {
        let length = (self.0.len() - HEADER) as u32;
        self.0[4..HEADER].copy_from_slice(&length.to_le_bytes());
        self.0
    }
}

/// A packet that is being read.
pub(crate) struct Body {
    bytes: Vec<u8>,
    at: usize,
}

impl Body {
    pub(crate) fn u32(&mut self) -> Result<u32, Malformed> {
        let value = u32_at(&self.bytes, self.at)?;
        self.at += 4;
        Ok(value)
    }

    pub(crate) fn u64(&mut self) -> Result<u64, Malformed> {
        let value = u64_at(&self.bytes, self.at)?;
        self.at += 8;
        Ok(value)
    }

    pub(crate) fn bool(&mut self) -> Result<bool, Malformed> {
        match self.u32()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Malformed),
        }
    }

    fn shared(&mut self) -> Result<Option<Shared>, Malformed> {
        let (kind, handle) = (self.u32()?, self.u64()?);
        let kind = match kind {
            0 => return Ok(None),
            1 => SharedKind::Resource,
            2 => SharedKind::MonitoredFence,
            3 => SharedKind::OlderSync,
            _ => return Err(Malformed),
        };
        Ok(Some(Shared { handle, kind }))
    }

    pub(crate) fn which(&mut self) -> Result<Which, Malformed> {
        let kernel = if self.bool()? { Kernel::StandIn } else { Kernel::Windows };
        let vendor = u16::try_from(self.u32()?).ok().and_then(Vendor::from_pci);
        let has_place = self.bool()?;
        let place = Place { bus: self.u32()?, device: self.u32()?, function: self.u32()? };
        Ok(Which { kernel, vendor: vendor.ok_or(Malformed)?, at: has_place.then_some(place) })
    }

    fn goods(&mut self) -> Result<Goods, Malformed> {
        Goods::ALL.get(self.u32()? as usize).copied().ok_or(Malformed)
    }

    fn rest(&mut self) -> Vec<u8> {
        let rest = self.bytes.split_off(self.at.min(self.bytes.len()));
        self.at = self.bytes.len();
        rest
    }

    pub(crate) fn text(&mut self) -> Result<String, Malformed> {
        String::from_utf8(self.rest()).map_err(|_| Malformed)
    }

    fn end<T>(&self, packet: T) -> Result<T, Malformed> {
        if self.at == self.bytes.len() { Ok(packet) } else { Err(Malformed) }
    }
}

/// The next packet's kind and body. `None` if the other side has closed the pipe between two packets.
fn next(from: &mut impl Read) -> io::Result<Option<(u32, Body)>> {
    let mut header = [0; HEADER];
    let mut got = 0;
    while got < HEADER {
        match from.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(count) => got += count,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            // Windows' word for the other end being closed.
            Err(error) if error.kind() == ErrorKind::BrokenPipe && got == 0 => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    let (kind, length) = (u32_at(&header, 0), u32_at(&header, 4));
    let (kind, length) = (kind.expect("as long as this"), length.expect("as long as this") as usize);
    if length > LONGEST {
        return Err(io::Error::other(format!("a packet of {length} bytes")));
    }
    let mut bytes = vec![0; length];
    from.read_exact(&mut bytes)?;
    Ok(Some((kind, Body { bytes, at: 0 })))
}

pub(crate) fn read<T>(
    from: &mut impl Read,
    parse: impl FnOnce(u32, &mut Body) -> Result<T, Malformed>,
) -> io::Result<Option<T>> {
    let Some((kind, mut body)) = next(from)? else { return Ok(None) };
    let packet = parse(kind, &mut body).and_then(|packet| body.end(packet));
    packet.map(Some).map_err(|Malformed| io::Error::other(format!("a packet of kind {kind} makes no sense")))
}

impl ToProgram {
    const START: u32 = 1;
    const MESSAGE: u32 = 2;
    const SHOWN: u32 = 3;
    const HIDDEN: u32 = 4;
    const TAKEN: u32 = 6;
    const TRY: u32 = 7;
    const COPIER: u32 = 8;

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Try(which) => Packet::new(Self::TRY).which(*which),
            Self::Start(start) => {
                let (section, spans) = match &start.memory {
                    Some((section, spans)) => (*section, &spans[..]),
                    None => (0, &[][..]),
                };
                let packet = Packet::new(Self::START)
                    .which(start.which)
                    .u32(start.program.0)
                    .u32(u32::from(start.is_32_bit))
                    .u32(u32::from(start.limits.hold_work))
                    .u32(u32::from(start.memory.is_some()))
                    .u64(section)
                    .u32(spans.len() as u32);
                let each =
                    |packet: Packet, span: &Span| packet.u64(span.guest).u64(span.offset).u64(span.bytes);
                spans.iter().fold(packet, each)
            }
            Self::Message { number, linux, share_by, given, bytes } => Packet::new(Self::MESSAGE)
                .u64(*number)
                .u32(u32::from(*linux))
                .u32(*share_by)
                .shared(*given)
                .rest(bytes),
            Self::Shown { number, at } => {
                Packet::new(Self::SHOWN).u64(*number).u32(u32::from(at.is_some())).u64(at.unwrap_or(0))
            }
            Self::Hidden { number } => Packet::new(Self::HIDDEN).u64(*number),
            Self::Taken { number, amount } => Packet::new(Self::TAKEN)
                .u64(*number)
                .u32(u32::from(amount.is_some()))
                .u64(amount.unwrap_or(0)),
            Self::Copier(word) => Packet::new(Self::COPIER).rest(&word.encode()),
        }
        .end()
    }

    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        read(from, |kind, body| {
            Ok(match kind {
                Self::START => {
                    let which = body.which()?;
                    let program = ProgramId(body.u32()?);
                    let is_32_bit = body.bool()?;
                    let limits = Limits { hold_work: body.bool()? };
                    let has_memory = body.bool()?;
                    let (section, count) = (body.u64()?, body.u32()? as usize);
                    if count > MOST_SPANS {
                        return Err(Malformed);
                    }
                    let mut spans = Vec::with_capacity(count);
                    for _ in 0..count {
                        spans.push(Span { guest: body.u64()?, offset: body.u64()?, bytes: body.u64()? });
                    }
                    let memory = has_memory.then_some((section, spans));
                    Self::Start(Start { which, program, is_32_bit, limits, memory })
                }
                Self::TRY => Self::Try(body.which()?),
                Self::MESSAGE => Self::Message {
                    number: body.u64()?,
                    linux: body.bool()?,
                    share_by: body.u32()?,
                    given: body.shared()?,
                    bytes: body.rest(),
                },
                Self::SHOWN => {
                    let (number, is_shown, at) = (body.u64()?, body.bool()?, body.u64()?);
                    Self::Shown { number, at: is_shown.then_some(at) }
                }
                Self::HIDDEN => Self::Hidden { number: body.u64()? },
                Self::TAKEN => {
                    let (number, is_taken, amount) = (body.u64()?, body.bool()?, body.u64()?);
                    Self::Taken { number, amount: is_taken.then_some(amount) }
                }
                Self::COPIER => Self::Copier(Word::parse(&body.rest()).ok_or(Malformed)?),
                _ => return Err(Malformed),
            })
        })
    }
}

impl FromProgram {
    const READY: u32 = 1;
    const FAILED: u32 = 2;
    const ANSWER: u32 = 3;
    const SHOW: u32 = 4;
    const HIDE: u32 = 5;
    const WAKE_EVENT: u32 = 6;
    const PRESENT_DONE: u32 = 7;
    const TELL: u32 = 8;
    const LET_GO: u32 = 9;
    const HELD: u32 = 10;
    const WORK_FAILED: u32 = 11;
    const JAILED: u32 = 12;
    const UNMADE: u32 = 13;
    const TAKE: u32 = 14;
    const LEFT: u32 = 15;
    const GIVE_BACK: u32 = 16;
    const GAVE_UP: u32 = 17;
    const RANG: u32 = 18;
    const COPIER: u32 = 19;
    const STUCK: u32 = 20;

    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Jailed(jail) => {
                let Jail { container, no_new_code, no_processes, ends_with_the_vmm, memory_limit } = *jail;
                let each = [container, no_new_code, no_processes, ends_with_the_vmm, memory_limit];
                each.iter().fold(Packet::new(Self::JAILED), |packet, &is| packet.u32(u32::from(is)))
            }
            Self::Ready { card, own, shared } => {
                Packet::new(Self::READY).u64(*own).u64(*shared).rest(card.as_bytes())
            }
            Self::Failed(text) => Packet::new(Self::FAILED).rest(text.as_bytes()),
            Self::Answer { number, sharing, bytes } => {
                let (opened, offered, behind) = match sharing {
                    Sharing::None => (0, None, Behind::default()),
                    Sharing::Offered(shared, behind) => (0, Some(*shared), *behind),
                    Sharing::Opened => (1, None, Behind::default()),
                };
                let packet = Packet::new(Self::ANSWER).u64(*number).u32(opened).shared(offered);
                packet.u64(behind.resource).u64(behind.bytes).rest(bytes)
            }
            Self::Show { number, address, bytes, writable } => {
                Packet::new(Self::SHOW).u64(*number).u64(*address).u64(*bytes).u32(u32::from(*writable))
            }
            Self::Hide { number, at } => Packet::new(Self::HIDE).u64(*number).u64(*at),
            Self::Notice(Notice::WakeEvent { event, release }) => {
                Packet::new(Self::WAKE_EVENT).u64(*event).u64(*release)
            }
            Self::Notice(Notice::PresentDone { token }) => {
                token.iter().fold(Packet::new(Self::PRESENT_DONE), |packet, part| packet.u64(*part))
            }
            Self::Rang(object) => Packet::new(Self::RANG).u32(*object),
            Self::Tell(bytes) => Packet::new(Self::TELL).rest(bytes),
            Self::LetGo(number) => Packet::new(Self::LET_GO).u32(*number),
            Self::Unmade(resource) => Packet::new(Self::UNMADE).u64(*resource),
            Self::Take { number, goods, amount } => {
                Packet::new(Self::TAKE).u64(*number).u32(*goods as u32).u64(*amount)
            }
            Self::Left { number, goods } => Packet::new(Self::LEFT).u64(*number).u32(*goods as u32),
            Self::GiveBack { goods, amount } => Packet::new(Self::GIVE_BACK).u32(*goods as u32).u64(*amount),
            Self::Held(bytes) => Packet::new(Self::HELD).rest(bytes),
            Self::WorkFailed => Packet::new(Self::WORK_FAILED),
            Self::GaveUp => Packet::new(Self::GAVE_UP),
            Self::Stuck(why) => Packet::new(Self::STUCK).rest(why.as_bytes()),
            Self::Copier(word) => Packet::new(Self::COPIER).rest(&word.encode()),
        }
        .end()
    }

    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        read(from, |kind, body| {
            Ok(match kind {
                Self::JAILED => Self::Jailed(Jail {
                    container: body.bool()?,
                    no_new_code: body.bool()?,
                    no_processes: body.bool()?,
                    ends_with_the_vmm: body.bool()?,
                    memory_limit: body.bool()?,
                }),
                Self::READY => Self::Ready { own: body.u64()?, shared: body.u64()?, card: body.text()? },
                Self::FAILED => Self::Failed(body.text()?),
                Self::ANSWER => {
                    let number = body.u64()?;
                    let (opened, offered) = (body.bool()?, body.shared()?);
                    let behind = Behind { resource: body.u64()?, bytes: body.u64()? };
                    let sharing = match (opened, offered, behind) {
                        (false, None, Behind { resource: 0, bytes: 0 }) => Sharing::None,
                        // There is memory behind a resource, and behind nothing else.
                        (false, Some(shared), Behind { resource, bytes })
                            if shared.is_resource() == (resource != 0) && (resource != 0 || bytes == 0) =>
                        {
                            Sharing::Offered(shared, behind)
                        }
                        (true, None, Behind { resource: 0, bytes: 0 }) => Sharing::Opened,
                        _ => return Err(Malformed),
                    };
                    Self::Answer { number, sharing, bytes: body.rest() }
                }
                Self::SHOW => Self::Show {
                    number: body.u64()?,
                    address: body.u64()?,
                    bytes: body.u64()?,
                    writable: body.bool()?,
                },
                Self::HIDE => Self::Hide { number: body.u64()?, at: body.u64()? },
                Self::WAKE_EVENT => {
                    Self::Notice(Notice::WakeEvent { event: body.u64()?, release: body.u64()? })
                }
                Self::PRESENT_DONE => {
                    Self::Notice(Notice::PresentDone { token: [body.u64()?, body.u64()?, body.u64()?] })
                }
                Self::RANG => Self::Rang(body.u32()?),
                Self::TELL => Self::Tell(body.rest()),
                Self::LET_GO => Self::LetGo(body.u32()?),
                Self::UNMADE => Self::Unmade(body.u64()?),
                Self::TAKE => Self::Take { number: body.u64()?, goods: body.goods()?, amount: body.u64()? },
                Self::LEFT => Self::Left { number: body.u64()?, goods: body.goods()? },
                Self::GIVE_BACK => Self::GiveBack { goods: body.goods()?, amount: body.u64()? },
                Self::HELD => Self::Held(body.rest()),
                Self::WORK_FAILED => Self::WorkFailed,
                Self::GAVE_UP => Self::GaveUp,
                Self::STUCK => Self::Stuck(body.text()?),
                Self::COPIER => Self::Copier(Word::parse(&body.rest()).ok_or(Malformed)?),
                _ => return Err(Malformed),
            })
        })
    }
}

/// Writes a packet whole. The pipe has no buffer of its own that would have to be flushed.
pub fn send(to: &mut impl Write, packet: &[u8]) -> io::Result<()> {
    to.write_all(packet)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_program() -> Vec<ToProgram> {
        let spans = vec![
            Span { guest: 0, offset: 0, bytes: 0x1000 },
            Span { guest: 1 << 32, offset: 0x1000, bytes: 0x2000 },
        ];
        let start = Start {
            which: Which { kernel: Kernel::StandIn, vendor: Vendor::Nvidia, at: None },
            program: ProgramId(0x40),
            is_32_bit: false,
            limits: Limits { hold_work: true },
            memory: Some((0x1C, spans)),
        };
        vec![
            ToProgram::Try(start.which),
            ToProgram::Start(start.clone()),
            ToProgram::Start(Start {
                memory: None,
                is_32_bit: true,
                which: Which {
                    kernel: Kernel::Windows,
                    vendor: Vendor::Amd,
                    at: Some(Place { bus: 11, device: 1, function: 2 }),
                },
                ..start
            }),
            ToProgram::Message {
                number: 7,
                linux: true,
                share_by: 9,
                given: Some(Shared { handle: 0x2C, kind: SharedKind::OlderSync }),
                bytes: vec![1, 2, 3],
            },
            ToProgram::Message {
                number: 8,
                linux: false,
                share_by: 0,
                given: Some(Shared { handle: 5, kind: SharedKind::Resource }),
                bytes: vec![],
            },
            ToProgram::Shown { number: 1, at: Some(0x8000_0000_0000) },
            ToProgram::Shown { number: 2, at: None },
            ToProgram::Hidden { number: 3 },
            ToProgram::Taken { number: 4, amount: Some(1 << 33) },
            ToProgram::Taken { number: 5, amount: None },
            ToProgram::Copier(Word::Buffer { handle: 0x20, bytes: 0x1000 }),
        ]
    }

    fn from_program() -> Vec<FromProgram> {
        let jail = Jail {
            container: true,
            no_new_code: false,
            no_processes: true,
            ends_with_the_vmm: false,
            memory_limit: false,
        };
        vec![
            FromProgram::Jailed(jail),
            FromProgram::Ready { card: "a card".into(), own: 1 << 31, shared: 1 << 36 },
            FromProgram::Failed(String::new()),
            FromProgram::Answer { number: 1, sharing: Sharing::None, bytes: vec![0; 24] },
            FromProgram::Answer { number: 2, sharing: Sharing::Opened, bytes: vec![] },
            FromProgram::Answer {
                number: 3,
                sharing: Sharing::Offered(
                    Shared { handle: 0x40, kind: SharedKind::Resource },
                    Behind { resource: 5, bytes: 0x7000 },
                ),
                bytes: vec![1],
            },
            FromProgram::Answer {
                number: 4,
                sharing: Sharing::Offered(
                    Shared { handle: 0x44, kind: SharedKind::MonitoredFence },
                    Behind::default(),
                ),
                bytes: vec![],
            },
            FromProgram::Show { number: 4, address: 0x1000, bytes: 0x2000, writable: false },
            FromProgram::Hide { number: 5, at: 0x3000 },
            FromProgram::Notice(Notice::WakeEvent { event: 1, release: 0 }),
            FromProgram::Notice(Notice::PresentDone { token: [1, 2, 3] }),
            FromProgram::Rang(0x4000_0040),
            FromProgram::Tell(vec![1, 2]),
            FromProgram::LetGo(77),
            FromProgram::Unmade(1 << 40),
            FromProgram::Take { number: 6, goods: Goods::Memory, amount: 1 << 40 },
            FromProgram::Left { number: 7, goods: Goods::Memory },
            FromProgram::GiveBack { goods: Goods::Memory, amount: 9 },
            FromProgram::Held(vec![5; 9]),
            FromProgram::WorkFailed,
            FromProgram::GaveUp,
            FromProgram::Stuck("it waits".into()),
            FromProgram::Copier(Word::Prepare),
            FromProgram::Copier(Word::Open { surface: 1, handle: 0x24 }),
        ]
    }

    #[test]
    fn each_packet_is_read_as_it_was_written() {
        let bytes: Vec<u8> = to_program().iter().flat_map(ToProgram::encode).collect();
        let mut from = &bytes[..];
        for packet in to_program() {
            assert_eq!(ToProgram::read(&mut from).unwrap(), Some(packet));
        }
        assert_eq!(ToProgram::read(&mut from).unwrap(), None);
        let bytes: Vec<u8> = from_program().iter().flat_map(FromProgram::encode).collect();
        let mut from = &bytes[..];
        for packet in from_program() {
            assert_eq!(FromProgram::read(&mut from).unwrap(), Some(packet));
        }
        assert_eq!(FromProgram::read(&mut from).unwrap(), None);
    }

    /// What comes from a program's process is checked like what comes from a guest.
    #[test]
    fn a_packet_that_is_cut_or_changed_is_an_error_and_no_panic() {
        for packet in from_program().iter().map(FromProgram::encode) {
            for cut in 1..packet.len() {
                assert!(FromProgram::read(&mut &packet[..cut]).is_err());
            }
            for at in 0..packet.len() {
                for value in [0, 1, 0x7F, 0xFF] {
                    let mut wrong = packet.clone();
                    wrong[at] = value;
                    let _ = FromProgram::read(&mut &wrong[..]);
                }
            }
        }
        // A kind of shared thing that there isn't.
        let shared =
            Sharing::Offered(Shared { handle: 0x44, kind: SharedKind::OlderSync }, Behind::default());
        let mut unknown = FromProgram::Answer { number: 1, sharing: shared, bytes: vec![] }.encode();
        assert!(FromProgram::read(&mut &unknown[..]).is_ok());
        unknown[HEADER + 12] = 4;
        assert!(FromProgram::read(&mut &unknown[..]).is_err());
        // Memory behind something that has none, and none behind a resource.
        for (kind, resource, bytes) in [
            (SharedKind::OlderSync, 1, 0),
            (SharedKind::MonitoredFence, 1, 9),
            (SharedKind::MonitoredFence, 0, 9),
            (SharedKind::Resource, 0, 0),
            (SharedKind::Resource, 0, 9),
        ] {
            let sharing = Sharing::Offered(Shared { handle: 0x44, kind }, Behind { resource, bytes });
            let packet = FromProgram::Answer { number: 1, sharing, bytes: vec![] }.encode();
            assert!(FromProgram::read(&mut &packet[..]).is_err(), "{kind:?} {resource} {bytes}");
        }
        // One field too many.
        let mut long = FromProgram::LetGo(1).encode();
        long.extend([0; 4]);
        long[4] += 4;
        assert!(FromProgram::read(&mut &long[..]).is_err());
        let mut huge = FromProgram::LetGo(1).encode();
        huge[4..8].copy_from_slice(&(LONGEST as u32 + 1).to_le_bytes());
        assert!(FromProgram::read(&mut &huge[..]).unwrap_err().to_string().contains("bytes"));
    }
}
