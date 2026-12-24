// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One opening of the card's channel, from the guest's INIT until it closes it. Nothing here waits or has a
//! thread: whoever serves it calls again when the guest has signaled, or the network has something.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use super::nvsp::{self, Request};
use super::oids::{self, Change, Facts};
use super::{Broken, ETHERNET_HEADER, rndis, word};
use crate::devices::vmbus::{
    BufferRange, COMPLETION_REQUESTED, GuestBuffer, VmbusChannelHandle, VmbusPacket, VmbusPacketKind,
};
use crate::mem::GuestMemory;

/// Every section of the send buffer, as Hyper-V has it.
const SECTION: usize = 6144;
/// The frames a guest may choose the longest of, with their header. Any other choice is the first of them.
const LONGEST_FRAMES: std::ops::RangeInclusive<u32> = 1514..=9216;
/// Where a frame starts in its place. OpenVMM leaves as much for what is said about it.
const FRAME_AT: usize = 256;
/// The driver of newer Windows doesn't use the end of a place, OpenVMM has found.
const PLACE_END: usize = 36;
/// Places that only answers get, so that frames can't keep the guest from having them stopped.
const PLACES_FOR_ANSWERS: usize = 16;
/// A driver asks one thing after the other.
const MAX_ANSWERS: usize = 64;
/// More than eight of the longest frames with all that is said about them.
const MAX_MESSAGE: usize = 128 << 10;

/// The card itself, which stays the same from one opening to the next.
#[derive(Clone)]
pub(super) struct Card {
    pub mem: Arc<GuestMemory>,
    pub mac: [u8; 6],
    /// Without the Ethernet header.
    pub mtu: u16,
}

/// What became of a frame for the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Sent,
    /// The guest doesn't listen.
    Dropped,
    /// To be tried again when the guest has signaled.
    NoRoom,
    /// The guest's driver takes none that is longer than this.
    TooLong(usize),
}

/// What the log should hear of, though the card goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Remark {
    /// Frames that make no sense, which the driver got back.
    Refused(&'static str),
}

pub(super) struct Session {
    card: Card,
    channel: VmbusChannelHandle,
    link: bool,
    version: Option<u32>,
    ndis: Option<(u32, u32)>,
    longest_frame: Option<usize>,
    receive: Option<Receive>,
    send: Send,
    /// RNDIS has been started.
    running: bool,
    filter: u32,
    /// What the ring has no room for yet, by the guest's number for what is complete.
    completion: Option<(u64, Vec<u8>)>,
    /// RNDIS messages that wait for a place.
    answers: VecDeque<Vec<u8>>,
    outgoing: Outgoing,
    /// A frame to the guest, filled up to whole words.
    padded: Vec<u8>,
    remark: Option<Remark>,
}

/// The buffer for what goes to the guest.
struct Receive {
    /// `None` once the guest has taken it back. Completions for what is in it still come.
    buffer: Option<GuestBuffer>,
    id: u16,
    place: usize,
    free: Vec<u32>,
    /// The places that are the guest's, until its completion.
    lent: Vec<bool>,
    for_answers: usize,
}

/// The buffer for what the guest sends.
enum Send {
    NotYet,
    Here(GuestBuffer),
    TakenBack,
}

/// The guest's message whose frames are being sent.
#[derive(Default)]
struct Outgoing {
    message: Vec<u8>,
    frames: VecDeque<Range<usize>>,
    /// The guest's number for it, if it wants to hear when it's done.
    transaction: Option<u64>,
}

impl Session {
    pub fn new(card: Card, channel: VmbusChannelHandle, link: bool) -> Self {
        Self {
            card,
            channel,
            link,
            version: None,
            ndis: None,
            longest_frame: None,
            receive: None,
            send: Send::NotYet,
            running: false,
            filter: 0,
            completion: None,
            answers: VecDeque::new(),
            outgoing: Outgoing::default(),
            padded: Vec::new(),
            remark: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.channel.is_open()
    }

    /// The last thing to say since the last call.
    pub fn take_remark(&mut self) -> Option<Remark> {
        self.remark.take()
    }

    /// Whether the guest is to signal what it writes. While somebody looks anyway, it needs not.
    pub fn want_signals(&self, wanted: bool) {
        self.channel.set_host_interrupt_mask(!wanted);
    }

    /// The guest's driver hears of a change of the link.
    pub fn set_link(&mut self, link: bool) -> Result<(), Broken> {
        if self.link == link {
            return Ok(());
        }
        self.link = link;
        if !self.running {
            // It asks when it starts.
            return Ok(());
        }
        let status = if link { rndis::MEDIA_CONNECT } else { rndis::MEDIA_DISCONNECT };
        self.answer(rndis::status(status, &[]))?;
        self.settle(&mut |_| false).map(drop)
    }

    /// Takes up to `limit` of the guest's packets, and says how many there were. Its frames go to `send`, which
    /// answers `false` when it has no room. Then the frame is the first again at the next call.
    pub fn serve_guest(
        &mut self,
        limit: usize,
        send: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<usize, Broken> {
        let mut taken = 0;
        while self.settle(send)? && taken < limit {
            let packet = self.channel.try_recv_packet();
            let Some(packet) = packet.map_err(|_| Broken("broke the ring it sends by"))? else { break };
            taken += 1;
            self.take(packet)?;
        }
        Ok(taken)
    }

    /// Brings to its end what was begun. `false` while the guest's next packet has to wait for that.
    fn settle(&mut self, send: &mut dyn FnMut(&[u8]) -> bool) -> Result<bool, Broken> {
        loop {
            if let Some((transaction, message)) = &self.completion {
                let sent = self.channel.send_completion(message, *transaction);
                if !sent.map_err(|_| Broken("broke the ring it receives by"))? {
                    return Ok(false);
                }
                self.completion = None;
            }
            while let Some(frame) = self.outgoing.frames.front() {
                if !send(&self.outgoing.message[frame.clone()]) {
                    return Ok(false);
                }
                self.outgoing.frames.pop_front();
            }
            if let Some(transaction) = self.outgoing.transaction.take() {
                self.completion = Some((transaction, self.message(nvsp::RNDIS_COMPLETE, &[nvsp::SUCCESS])));
                continue;
            }
            // A question is complete before its answer comes, as the driver may forget it with that. An answer
            // holds nothing up: the place it waits for comes with one of the guest's next packets.
            self.send_answers()?;
            return Ok(true);
        }
    }

    fn message(&self, kind: u32, fields: &[u32]) -> Vec<u8> {
        nvsp::message(self.version, kind, fields)
    }

    fn take(&mut self, packet: VmbusPacket) -> Result<(), Broken> {
        if packet.kind == VmbusPacketKind::Completion {
            return self.take_back(packet.transaction_id, &packet.payload);
        }
        let wanted = (packet.flags & COMPLETION_REQUESTED != 0).then_some(packet.transaction_id);
        let request = nvsp::request(&packet.payload, self.version)?;
        if let Request::Rndis { section, section_len } = request {
            self.read_message(&packet, section, section_len)?;
            self.outgoing.transaction = wanted;
            return self.take_message();
        }
        let answer = self.negotiate(request)?;
        self.completion = wanted.map(|transaction| (transaction, answer));
        Ok(())
    }

    /// Everything but RNDIS. The answer is empty where the guest expects none in particular.
    fn negotiate(&mut self, request: Request) -> Result<Vec<u8>, Broken> {
        Ok(match request {
            Request::Init { version } => {
                let known = nvsp::is_known(version);
                self.version = known.then_some(version);
                // The first field is of no use any more, but of the first version. The second is how many pieces
                // of memory a message may have, which nothing here depends on.
                let first = if version == nvsp::V1 { nvsp::V1 } else { u32::MAX };
                let status = if known { nvsp::SUCCESS } else { nvsp::STATUS_NONE };
                // The longer messages of a version begin after this one.
                nvsp::message(None, nvsp::INIT_COMPLETE, &[first, 34, status])
            }
            Request::NdisVersion { major, minor } => {
                if self.ndis.replace((major, minor)).is_some() {
                    return Err(Broken("named its NDIS version twice"));
                }
                Vec::new()
            }
            Request::NdisConfig { longest_frame } => {
                // The places have been divided by it.
                if self.receive.is_some() || self.longest_frame.is_some() {
                    return Err(Broken("changed its MTU too late"));
                }
                let known = LONGEST_FRAMES.contains(&longest_frame);
                self.longest_frame =
                    Some(if known { longest_frame } else { *LONGEST_FRAMES.start() } as usize);
                Vec::new()
            }
            Request::ReceiveBuffer { gpadl, id } => self.receive_buffer(gpadl, id)?,
            Request::RevokeReceiveBuffer => {
                if let Some(receive) = &mut self.receive {
                    receive.buffer = None;
                }
                self.answers.clear();
                Vec::new()
            }
            Request::SendBuffer { gpadl } => {
                if !matches!(self.send, Send::NotYet) {
                    return Err(Broken("named a second send buffer"));
                }
                let buffer = self.channel.guest_buffer(gpadl);
                let status = if buffer.is_some() { nvsp::SUCCESS } else { nvsp::FAILURE };
                self.send = buffer.map_or(Send::NotYet, Send::Here);
                self.message(nvsp::SEND_BUFFER_COMPLETE, &[status, SECTION as u32])
            }
            Request::RevokeSendBuffer => {
                self.send = Send::TakenBack;
                Vec::new()
            }
            // RNDIS has been taken before this.
            Request::KeepSyntheticPath | Request::Rndis { .. } => Vec::new(),
            Request::OidQueryEx => self.message(nvsp::OID_QUERY_EX_COMPLETE, &[rndis::NOT_SUPPORTED, 0]),
            Request::Subchannels => self.message(nvsp::SUBCHANNELS, &[nvsp::FAILURE, 0]),
        })
    }

    fn receive_buffer(&mut self, gpadl: u32, id: u16) -> Result<Vec<u8>, Broken> {
        if self.receive.is_some() {
            return Err(Broken("named a second receive buffer"));
        }
        let longest = match self.longest_frame {
            Some(longest) => longest,
            None if self.version < Some(nvsp::V2) => *LONGEST_FRAMES.start() as usize,
            None => return Err(Broken("named its receive buffer before its MTU")),
        };
        // Every place starts at a whole word, as the buffer is written in those.
        let place = (FRAME_AT + longest + PLACE_END).next_multiple_of(8);
        let buffer = self.channel.guest_buffer(gpadl).filter(|buffer| buffer.len() >= place);
        let Some(buffer) = buffer else {
            return Ok(self.message(nvsp::RECEIVE_BUFFER_COMPLETE, &[nvsp::FAILURE]));
        };
        let places = buffer.len() / place;
        self.receive = Some(Receive {
            buffer: Some(buffer),
            id,
            place,
            // The first is on top, and one that has come back is taken again first, as it's still in the cache.
            free: (0..places as u32).rev().collect(),
            lent: vec![false; places],
            for_answers: PLACES_FOR_ANSWERS.min(places / 2),
        });
        let fields = [nvsp::SUCCESS, 1, 0, place as u32, places as u32, (places * place) as u32];
        Ok(self.message(nvsp::RECEIVE_BUFFER_COMPLETE, &fields))
    }

    /// The guest has read what is in this place.
    fn take_back(&mut self, transaction: u64, payload: &[u8]) -> Result<(), Broken> {
        if word(payload, 0) != Some(nvsp::RNDIS_COMPLETE) {
            return Err(Broken("completed something with the wrong message"));
        }
        let lent = self.receive.as_mut().and_then(|receive| {
            let lent = receive.lent.get_mut(usize::try_from(transaction).ok()?)?;
            std::mem::take(lent).then_some(&mut receive.free)
        });
        lent.ok_or(Broken("completed what it was not sent"))?.push(transaction as u32);
        Ok(())
    }

    /// Copies the guest's RNDIS message, of which a part may be in its send buffer and a part elsewhere.
    fn read_message(&mut self, packet: &VmbusPacket, section: Option<u32>, len: u32) -> Result<(), Broken> {
        if self.receive.is_none() || self.ndis.is_none() {
            return Err(Broken("sent an RNDIS message before it was ready for one"));
        }
        let in_section = if section.is_some() { len as usize } else { 0 };
        if in_section > SECTION {
            return Err(Broken("sent more than a section of its send buffer holds"));
        }
        let elsewhere = packet.ranges.iter().try_fold(0usize, |all, range| {
            all.checked_add(usize::try_from(range.len).ok()?).filter(|all| *all <= MAX_MESSAGE)
        });
        let elsewhere = elsewhere.ok_or(Broken("sent an RNDIS message that is too long"))?;

        let message = &mut self.outgoing.message;
        message.clear();
        // The section is read in whole words, and what follows it comes over the rest of the last one.
        message.resize(in_section.next_multiple_of(4).max(in_section + elsewhere), 0);
        if let Some(section) = section {
            let Send::Here(buffer) = &self.send else {
                return Err(Broken("sent a section of a buffer that is not there"));
            };
            (section as usize)
                .checked_mul(SECTION)
                .and_then(|at| buffer.read(at, &mut message[..in_section.next_multiple_of(4)]).ok())
                .ok_or(Broken("sent a section that its send buffer does not have"))?;
        }
        let mut at = in_section;
        for range in &packet.ranges {
            let end = at + range.len as usize;
            let read = self.card.mem.read_bytes(range.base, &mut message[at..end]);
            read.ok_or(Broken("sent a frame that is not in its memory"))?;
            at = end;
        }
        message.truncate(at);
        Ok(())
    }

    fn take_message(&mut self) -> Result<(), Broken> {
        let answer = match rndis::request(&self.outgoing.message)? {
            rndis::Request::Frames(frames) => {
                // A card that hasn't been started sends nothing.
                if self.running {
                    self.outgoing.frames.extend(frames);
                }
                return Ok(());
            }
            rndis::Request::Refused(what) => {
                self.remark = Some(Remark::Refused(what));
                let refused = self.message(nvsp::RNDIS_COMPLETE, &[nvsp::FAILURE]);
                self.completion = self.outgoing.transaction.take().map(|transaction| (transaction, refused));
                return Ok(());
            }
            rndis::Request::Halt => {
                self.running = false;
                self.filter = 0;
                return Ok(());
            }
            rndis::Request::Initialize { id } => {
                self.running = true;
                self.filter = 0;
                rndis::initialized(id)
            }
            rndis::Request::Query { id, oid } => rndis::queried(id, oids::query(&self.facts(), oid)),
            rndis::Request::Set { id, oid, value } => match oids::set(oid, value) {
                Ok(change) => {
                    let done = rndis::set(id, rndis::SUCCESS);
                    match change {
                        Change::Nothing => done,
                        Change::Filter(filter) => {
                            self.filter = filter;
                            done
                        }
                        Change::Offloads => {
                            let now = rndis::status(rndis::OFFLOADS_NOW, &oids::offloads());
                            self.answer(done)?;
                            now
                        }
                    }
                }
                Err(status) => rndis::set(id, status),
            },
            rndis::Request::KeepAlive { id } => rndis::alive(id),
        };
        self.answer(answer)
    }

    fn facts(&self) -> Facts {
        Facts {
            mac: self.card.mac,
            longest_frame: self.longest(),
            link: self.link,
            filter: self.filter,
            ndis: self.ndis.unwrap_or_default(),
        }
    }

    /// The longest frame that both the guest and the network take, with its header.
    fn longest(&self) -> usize {
        let of_the_guest = self.longest_frame.unwrap_or(*LONGEST_FRAMES.start() as usize);
        of_the_guest.min(usize::from(self.card.mtu) + ETHERNET_HEADER)
    }

    fn answer(&mut self, answer: Vec<u8>) -> Result<(), Broken> {
        if self.answers.len() >= MAX_ANSWERS {
            return Err(Broken("asked for more than it takes answers to"));
        }
        self.answers.push_back(answer);
        Ok(())
    }

    fn send_answers(&mut self) -> Result<(), Broken> {
        while let Some(mut answer) = self.answers.pop_front() {
            let len = answer.len();
            answer.resize(len.next_multiple_of(4), 0);
            let parts = [(0, &answer[..])];
            if self.put(0, nvsp::CONTROL, len, &parts)? == Delivery::NoRoom {
                answer.truncate(len);
                self.answers.push_front(answer);
                break;
            }
        }
        Ok(())
    }

    /// Brings a frame of the network to the guest.
    pub fn deliver(&mut self, frame: &[u8]) -> Result<Delivery, Broken> {
        if !self.running || self.filter == 0 {
            return Ok(Delivery::Dropped);
        }
        let longest = self.longest();
        if frame.len() > longest {
            return Ok(Delivery::TooLong(longest));
        }
        let Some(Receive { place, for_answers, .. }) = self.receive else { return Ok(Delivery::Dropped) };
        let header = rndis::before_frame(place as u32, FRAME_AT as u32, frame.len() as u32);
        let mut padded = std::mem::take(&mut self.padded);
        padded.clear();
        padded.extend_from_slice(frame);
        padded.resize(frame.len().next_multiple_of(4), 0);
        // The whole place is said to be the message, as OpenVMM does, and as the driver counts from its end.
        let sent = self.put(for_answers, nvsp::DATA, place, &[(0, &header), (FRAME_AT, &padded)]);
        self.padded = padded;
        sent
    }

    /// Writes an RNDIS message of `len` bytes into a free place and tells the guest. `spare` places have to be
    /// left after that. The parts are whole words, each with where it goes.
    fn put(
        &mut self,
        spare: usize,
        channel: u32,
        len: usize,
        parts: &[(usize, &[u8])],
    ) -> Result<Delivery, Broken> {
        let told = nvsp::message(self.version, nvsp::RNDIS, &[channel, nvsp::NO_SECTION, 0]);
        let Some(receive) = &mut self.receive else { return Ok(Delivery::Dropped) };
        let Some(buffer) = &receive.buffer else { return Ok(Delivery::Dropped) };
        if parts.iter().any(|(at, part)| at + part.len() > receive.place) {
            return Ok(Delivery::Dropped);
        }
        if receive.free.len() <= spare {
            return Ok(Delivery::NoRoom);
        }
        let Some(&place) = receive.free.last() else { return Ok(Delivery::NoRoom) };
        let start = place as usize * receive.place;
        if parts.iter().any(|(at, part)| buffer.write(start + at, part).is_err()) {
            // A driver that goes takes the memory back while its last message about that is still on its way.
            receive.buffer = None;
            return Ok(Delivery::Dropped);
        }
        let range = BufferRange { offset: start as u32, len: len as u32 };
        let sent = self.channel.send_transfer_pages(u64::from(place), receive.id, &[range], &told);
        if !sent.map_err(|_| Broken("broke the ring it receives by"))? {
            return Ok(Delivery::NoRoom);
        }
        receive.free.pop();
        receive.lent[place as usize] = true;
        Ok(Delivery::Sent)
    }
}
