// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Sends again at once what a guest threw away.
//!
//! A guest that runs out of memory shuts its window early, and throws away what is on the way to it. smoltcp 0.14
//! then asks from time to time whether the window is open again. Once it is, nothing is left that would send the
//! lost data again, except for the answers to three keep-alives, and there are 30 seconds between two of them.
//!
//! An ACK that comes three times more has smoltcp send again what the guest misses first. So it gets the ACK that
//! opens the window that often, and each later one that says what is missing next. This needs no timer of its own.
//! It only begins with an ACK that has no data with it, as smoltcp doesn't count the others.
//!
//! smoltcp forgets that it wanted to send something again if there is no room for it in the guest's queue just then,
//! and has no timer running either. So [`Repeats`] keeps the guest's ACK until the segment is on its way.
//!
//! Until the guest has all that it missed, smoltcp sees a window that ends there. It would send new data as well
//! otherwise. A guest that is still short of memory may throw that away too, and doesn't shut its window for it.
//!
//! After a single segment with nothing behind it a guest waits with its ACK, Linux for 40 ms. It answers one that it
//! has already at once. So what is sent again goes out twice. If the guest had no room for either of the two, the
//! same segment goes out only once from then on, as each one that it throws away has it answer too.

use super::NetEngine;
use crate::net::dhcp_dns::ETH_HLEN;
use smoltcp::socket::tcp::Socket;

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const ACK: u8 = 0x10;
/// The most that RFC 7323 allows.
const MAX_SCALE: u8 = 14;
/// So many of the same ACK after the first one have smoltcp send again.
const COPIES: usize = 3;

/// What a guest says of its window on one connection.
#[derive(Default)]
pub(super) struct GuestWindow {
    scale: u8,
    /// The furthest that the host was ever let send.
    end: Option<u32>,
    /// It was shut before that.
    is_shut_early: bool,
    /// What the guest may miss is sent again up to here.
    again_to: Option<u32>,
    /// From where it was sent again last.
    again_from: u32,
    /// From where a segment went out twice last.
    twice_from: Option<u32>,
    /// The last ACK and window, and how often they came again as smoltcp counts it.
    last: Option<(u32, u16)>,
    times: u8,
}

/// Whether `a` comes after `b`. The numbers begin again at 0 behind the last one.
fn after(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 > 0
}

impl GuestWindow {
    pub(super) fn of_syn(tcp: &[u8]) -> Self {
        Self { scale: scale(tcp), ..Self::default() }
    }

    /// Looks at a segment of the guest, and gives whether what it misses is to be sent again. `unanswered` is how
    /// much smoltcp has that the guest hasn't said it got.
    fn look_at(&mut self, tcp: &[u8], unanswered: impl FnOnce() -> usize) -> bool {
        let Some(&[_, _, _, _, _, _, _, _, a, b, c, d, _, flags, high, low]) = tcp.first_chunk() else {
            return false;
        };
        if flags & SYN != 0 {
            *self = Self::of_syn(tcp);
            return false;
        }
        if flags & (ACK | RST) != ACK {
            return false;
        }
        let ack = u32::from_be_bytes([a, b, c, d]);
        let window = u32::from(u16::from_be_bytes([high, low]));
        let end = self.end.unwrap_or(ack);
        if window == 0 {
            self.is_shut_early |= after(end, ack);
            self.again_to = None;
            return false;
        }
        let new_end = ack.wrapping_add(window << self.scale);
        self.end = Some(if after(new_end, end) { new_end } else { end });
        self.again_to = self.again_to.filter(|to| after(*to, ack));
        // Only one without data counts for smoltcp.
        if flags & FIN != 0 || tcp.len() > header_len(tcp) {
            return false;
        }
        if std::mem::take(&mut self.is_shut_early) {
            let all = ack.wrapping_add(u32::try_from(unanswered()).unwrap_or(u32::MAX >> 1));
            self.again_to = Some(if after(end, all) { all } else { end });
        } else if self.again_to.is_none() || !after(ack, self.again_from) {
            return false;
        }
        self.again_from = ack;
        self.again_to = self.again_to.filter(|to| after(*to, ack));
        self.again_to.is_some()
    }

    /// Whether what is sent again now is something else than the last time.
    fn is_first_time(&mut self) -> bool {
        self.twice_from.replace(self.again_from) != Some(self.again_from)
    }

    /// The window that smoltcp is to see instead of the one in this segment, which was looked at before.
    fn narrower(&self, tcp: &[u8]) -> Option<u16> {
        let to = self.again_to?;
        let ack = u32::from_be_bytes(*tcp.get(8..)?.first_chunk()?);
        let window = u16::from_be_bytes(*tcp.get(14..)?.first_chunk()?);
        // One of 0 would have it ask the guest for its window.
        let left = u16::try_from(to.wrapping_sub(ack) >> self.scale).unwrap_or(u16::MAX).max(1);
        (left < window).then_some(left)
    }

    /// Whether smoltcp sends again by itself after this one. It does so once, but it knows better than we do from
    /// when on something was on its way. So this says it for each later one too. It sees `narrower` if there is one.
    fn is_repeated(&mut self, tcp: &[u8], narrower: Option<u16>, is_unanswered: bool) -> bool {
        let Some(&[_, _, _, _, _, _, _, _, a, b, c, d, _, flags, high, low]) = tcp.first_chunk() else {
            return false;
        };
        if flags & (ACK | SYN | RST) != ACK {
            return false;
        }
        let window = narrower.unwrap_or(u16::from_be_bytes([high, low]));
        let this = Some((u32::from_be_bytes([a, b, c, d]), window));
        let counts = self.last == this && is_unanswered && tcp.len() <= header_len(tcp);
        self.times = if counts { self.times.saturating_add(1) } else { 0 };
        self.last = this;
        usize::from(self.times) >= COPIES
    }
}

fn header_len(tcp: &[u8]) -> usize {
    tcp.get(12).map_or(0, |len| usize::from(len >> 4) * 4)
}

/// By how much the window of a guest is shifted, from the options of its SYN.
fn scale(tcp: &[u8]) -> u8 {
    let mut options = tcp.get(20..header_len(tcp)).unwrap_or_default();
    loop {
        options = match options {
            [3, 3, scale, ..] => return (*scale).min(MAX_SCALE),
            [1, rest @ ..] => rest,
            [] | [_] | [0, ..] => return 0,
            [_, len, ..] => options.get(usize::from(*len).max(2)..).unwrap_or_default(),
        };
    }
}

/// The ACKs of the guest after which smoltcp was to send a segment again that isn't on its way yet. There is one for
/// a connection at most, without anything behind its headers. So it's never more than [`Self::MOST_BYTES`] for each.
#[derive(Default)]
pub(super) struct Repeats {
    all: Vec<Repeat>,
    /// Whether smoltcp was refused something in its last turn.
    pub(super) is_one_refused: bool,
}

struct Repeat {
    id: usize,
    port: u16,
    number: u32,
    ack: Vec<u8>,
    goes_twice: bool,
    /// smoltcp hasn't had a turn since.
    is_new: bool,
}

impl Repeats {
    /// The longest headers that Ethernet, IPv4 and TCP can have.
    const MOST_BYTES: usize = ETH_HLEN + 60 + 60;

    fn expect(&mut self, id: usize, frame: &[u8], tcp: &[u8], goes_twice: bool) {
        let ack = port_and_ack(tcp).map(|(_, number)| number);
        let is_this = |one: &Repeat| one.id == id && Some(one.number) == ack;
        let goes_twice = goes_twice || self.all.iter().any(|one| is_this(one) && one.goes_twice);
        self.forget(id);
        let Some(at) = ip_end(frame) else { return };
        let len = at + header_len(tcp);
        if let (Some(ack), Some((port, number))) = (frame.get(..len), port_and_ack(tcp))
            && len <= Self::MOST_BYTES
        {
            let mut one = Repeat { id, port, number, ack: ack.to_vec(), goes_twice, is_new: true };
            // The guest's FIN counts once only.
            if let Some(flags) = one.ack.get_mut(at + 13) {
                *flags &= !FIN;
            }
            if one.renew(tcp).is_some() {
                self.all.push(one);
            }
        }
    }

    /// What the guest says since then on a connection. The kept ACK says what one without data would now.
    fn hear(&mut self, id: usize, tcp: &[u8]) {
        self.all.retain_mut(|one| one.id != id || one.renew(tcp).is_some());
    }

    /// The connection is gone.
    pub(super) fn forget(&mut self, id: usize) {
        self.all.retain(|one| one.id != id);
    }

    pub(super) fn clear(&mut self) {
        self.all.clear();
    }

    /// smoltcp sends this frame to the guest. Gives whether it's to go out twice.
    #[inline]
    pub(super) fn goes_out(&mut self, frame: &[u8]) -> bool {
        let mut goes_twice = false;
        if !self.all.is_empty()
            && let Some((port, number)) = port_and_number_of_data(frame)
        {
            self.all.retain(|one| {
                let is_this = (one.port, one.number) == (port, number);
                goes_twice |= is_this && one.goes_twice;
                !is_this
            });
        }
        goes_twice
    }

    /// Whether there is one that may have been refused.
    pub(super) fn is_waiting(&self) -> bool {
        self.is_one_refused && !self.all.is_empty()
    }
}

impl Repeat {
    /// `None` if the guest has given the connection up.
    fn renew(&mut self, tcp: &[u8]) -> Option<()> {
        let flags = *tcp.get(13)?;
        let at = ip_end(&self.ack)?;
        let kept = self.ack.get_mut(at..)?;
        if flags & RST != 0 {
            return None;
        }
        // smoltcp only looks at an ACK whose own number is the one that it expects next. It has taken all that the
        // guest sent before, as a guest sends no more than it was let.
        let len = tcp.len().saturating_sub(header_len(tcp)) + usize::from(flags & FIN != 0);
        let next = u32::from_be_bytes(*tcp.get(4..)?.first_chunk()?).wrapping_add(u32::try_from(len).ok()?);
        let before = u32::from_be_bytes(*kept.get(4..)?.first_chunk()?);
        if after(next, before) {
            kept.get_mut(4..8)?.copy_from_slice(&next.to_be_bytes());
        }
        let (_, number) = port_and_ack(tcp)?;
        if !after(self.number, number) {
            self.number = number;
            kept.get_mut(8..12)?.copy_from_slice(&number.to_be_bytes());
            kept.get_mut(14..16)?.copy_from_slice(tcp.get(14..16)?);
        }
        Some(())
    }
}

/// The guest's port, and what it misses first.
fn port_and_ack(tcp: &[u8]) -> Option<(u16, u32)> {
    Some((u16::from_be_bytes(*tcp.first_chunk()?), u32::from_be_bytes(*tcp.get(8..)?.first_chunk()?)))
}

/// The same of a frame to the guest that has data in it.
fn port_and_number_of_data(frame: &[u8]) -> Option<(u16, u32)> {
    let tcp = frame.get(ip_end(frame)?..)?;
    let port = u16::from_be_bytes(*tcp.get(2..)?.first_chunk()?);
    let number = u32::from_be_bytes(*tcp.get(4..)?.first_chunk()?);
    (tcp.len() > header_len(tcp).max(20)).then_some((port, number))
}

/// Where the IP header of a frame ends.
fn ip_end(frame: &[u8]) -> Option<usize> {
    let first = frame.get(ETH_HLEN)?;
    Some(ETH_HLEN + if first >> 4 == 6 { 40 } else { usize::from(first & 0x0f) * 4 })
}

/// A TCP frame of the guest with another window. smoltcp doesn't look at the sums of what the guest sends.
fn with_window(frame: &[u8], window: u16) -> Option<Vec<u8>> {
    let at = ip_end(frame)? + 14;
    let mut frame = frame.to_vec();
    frame.get_mut(at..)?.first_chunk_mut::<2>()?.copy_from_slice(&window.to_be_bytes());
    Some(frame)
}

impl NetEngine {
    /// Has smoltcp send again what it was refused, once there is room. This is before a turn of smoltcp.
    pub(super) fn repeat_what_was_refused(&mut self) {
        let sink = &mut self.dev.tx_sink;
        if !sink.repeats.is_waiting() {
            // It had its turn, and didn't want to send what is left here.
            sink.repeats.all.retain_mut(|one| std::mem::take(&mut one.is_new));
            sink.repeats.is_one_refused = false;
            return;
        }
        if !sink.has_space_for(self.mtu as usize + ETH_HLEN) {
            return;
        }
        sink.repeats.is_one_refused = false;
        let acks: Vec<_> = sink.repeats.all.iter().map(|one| (one.id, one.ack.clone())).collect();
        for (id, ack) in &acks {
            let Some(tcp) = ip_end(ack).and_then(|end| ack.get(end..)) else { continue };
            let Some(window) = tcp.get(14..).and_then(<[u8]>::first_chunk) else { continue };
            let narrower = self.tcp_conns.get(id).and_then(|conn| conn.guest_window.narrower(tcp));
            let window = narrower.unwrap_or(u16::from_be_bytes(*window));
            let Some(ack) = &with_window(ack, window) else { continue };
            // smoltcp counts the same ACK from the start again after one with another window.
            let Some(other) = with_window(ack, window.checked_sub(1).unwrap_or(1)) else { continue };
            self.dev.push_ingress(&other);
            for _ in 0..1 + COPIES {
                self.dev.push_ingress(ack);
            }
        }
    }

    /// Gives smoltcp a segment of a connection that there is.
    pub(super) fn pass_on_segment(&mut self, id: usize, frame: &[u8], tcp: &[u8]) {
        self.mark_tcp_ready(id);
        let Some(conn) = self.tcp_conns.get_mut(&id) else {
            self.enqueue_tcp_ingress(frame);
            return;
        };
        let socket = self.sockets.get::<Socket>(conn.smol_handle);
        self.dev.tx_sink.repeats.hear(id, tcp);
        let again = conn.guest_window.look_at(tcp, || socket.send_queue());
        let is_unanswered = socket.send_queue() > 0;
        let narrower = conn.guest_window.narrower(tcp);
        let is_repeated = conn.guest_window.is_repeated(tcp, narrower, is_unanswered);
        let goes_twice = again && conn.guest_window.is_first_time();
        if (again || is_repeated) && is_unanswered {
            self.dev.tx_sink.repeats.expect(id, frame, tcp, goes_twice);
        }
        let times = if again { 1 + COPIES } else { 1 };
        let narrower = narrower.and_then(|window| with_window(frame, window));
        for _ in 0..times {
            self.enqueue_tcp_ingress(narrower.as_deref().unwrap_or(frame));
        }
    }
}

#[cfg(test)]
#[path = "thrown_tests.rs"]
mod tests;
