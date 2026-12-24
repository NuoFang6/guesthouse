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

use super::NetEngine;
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

impl NetEngine {
    /// Gives smoltcp a segment of a connection that there is.
    pub(super) fn pass_on_segment(&mut self, id: usize, frame: &[u8], tcp: &[u8]) {
        self.mark_tcp_ready(id);
        self.enqueue_tcp_ingress(frame);
        let Some(conn) = self.tcp_conns.get_mut(&id) else { return };
        let socket = self.sockets.get::<Socket>(conn.smol_handle);
        if conn.guest_window.look_at(tcp, || socket.send_queue()) {
            for _ in 0..COPIES {
                self.enqueue_tcp_ingress(frame);
            }
        }
    }
}

#[cfg(test)]
#[path = "thrown_tests.rs"]
mod tests;
