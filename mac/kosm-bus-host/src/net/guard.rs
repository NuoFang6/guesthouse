// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a guest that is bridged onto a network may send there, and what it hears of it. Whatever is inside its
//! frames is its own business, as with any other computer there, but it speaks as its own card alone and not to
//! the network's switches, and it can't fill the network with what goes to everybody.

use super::bridged::BridgedBackend;
use crate::fd::RawFd;
use std::io;
use std::time::Instant;

/// Two addresses and the kind of what follows.
const HEADER: usize = 14;
const ARP: u16 = 0x0806;
/// A frame that says how long it is in place of its kind, which is how switches speak to each other. What a
/// guest sends has had a kind for decades.
const LEAST_KIND: u16 = 0x0600;
/// The tags of networks that share a cable. Which one the guest is in isn't its to choose.
const TAGS: [u16; 3] = [0x8100, 0x88a8, 0x9100];
/// What only the two ends of a cable say to each other, as that the other one should pause or that two cables are
/// one.
const FOR_CABLES: [u16; 2] = [0x8808, 0x8809];
/// Where the sender's card is in an ARP message, which is as long as this and the three addresses after it.
const ARP_SENDER: usize = HEADER + 8;
const ARP_END: usize = HEADER + 28;
/// Ethernet's addresses for IPv4's, 6 and 4 bytes long.
const ARP_FOR_IPV4: [u8; 6] = [0, 1, 8, 0, 6, 4];

/// The most frames for more than one receiver, a second and at once. A guest that asks for neighbours or
/// streams to a group stays far below that.
const FOR_MANY: f64 = 2000.0;

pub(super) struct Guard {
    mac: [u8; 6],
    /// How many frames for more than one receiver may go now, and when that was counted.
    left: f64,
    counted: Instant,
}

/// Whether more than one card takes what is sent to this address.
fn is_for_many(mac: &[u8]) -> bool {
    mac[0] & 1 != 0
}

/// The addresses that no switch passes on, as they are for the switch itself.
fn is_for_the_switch(mac: &[u8]) -> bool {
    mac[..5] == [0x01, 0x80, 0xc2, 0, 0] && mac[5] < 0x10
}

impl Guard {
    pub(super) fn new(mac: [u8; 6], now: Instant) -> Self {
        Self { mac, left: FOR_MANY, counted: now }
    }

    /// Whether the guest may send `frame`.
    pub(super) fn lets_out(&mut self, frame: &[u8], now: Instant) -> bool {
        if frame.len() < HEADER || frame[6..12] != self.mac || is_for_the_switch(&frame[..6]) {
            return false;
        }
        let kind = u16::from_be_bytes([frame[12], frame[13]]);
        if kind < LEAST_KIND || TAGS.contains(&kind) || FOR_CABLES.contains(&kind) {
            return false;
        }
        // Others take from it which card has an address.
        if kind == ARP
            && (frame.len() < ARP_END
                || frame[HEADER..HEADER + 6] != ARP_FOR_IPV4
                || frame[ARP_SENDER..ARP_SENDER + 6] != self.mac)
        {
            return false;
        }
        !is_for_many(&frame[..6]) || self.has_one_left(now)
    }

    fn has_one_left(&mut self, now: Instant) -> bool {
        let since = now.saturating_duration_since(self.counted).as_secs_f64();
        self.left = (self.left + since * FOR_MANY).min(FOR_MANY);
        self.counted = now;
        let one = self.left >= 1.0;
        if one {
            self.left -= 1.0;
        }
        one
    }

    /// Whether `frame` is one that the guest's card would take. What is for others is none of its business, and a
    /// network that sends the guest's own back would have it hear itself.
    pub(super) fn lets_in(&self, frame: &[u8]) -> bool {
        frame.len() >= HEADER
            && (frame[..6] == self.mac || is_for_many(&frame[..6]))
            && frame[6..12] != self.mac
    }
}

/// A network with the guard before it.
pub(super) struct Guarded<B> {
    network: B,
    guard: Guard,
}

impl<B: BridgedBackend> Guarded<B> {
    pub(super) fn new(network: B, mac: [u8; 6]) -> Self {
        Self { network, guard: Guard::new(mac, Instant::now()) }
    }
}

impl<B: BridgedBackend> BridgedBackend for Guarded<B> {
    fn wake_fd(&self) -> RawFd {
        self.network.wake_fd()
    }

    fn drain_wake(&self) {
        self.network.drain_wake();
    }

    /// One that isn't for the guest is an empty one, so that a network full of those doesn't keep the caller
    /// from the guest's own.
    fn read_packet(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let read = self.network.read_packet(buf)?;
        Ok(read.map(|len| if self.guard.lets_in(&buf[..len]) { len } else { 0 }))
    }

    fn write_packet(&mut self, frame: &[u8]) -> io::Result<()> {
        if self.guard.lets_out(frame, Instant::now()) { self.network.write_packet(frame) } else { Ok(()) }
    }

    fn max_packet_size(&self) -> usize {
        self.network.max_packet_size()
    }

    fn mtu(&self) -> u32 {
        self.network.mtu()
    }

    fn gone(&self) -> bool {
        self.network.gone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const MAC: [u8; 6] = [0x00, 0x15, 0x5d, 1, 2, 3];
    const ANOTHER: [u8; 6] = [0x00, 0x15, 0x5d, 1, 2, 4];
    const EVERYBODY: [u8; 6] = [0xff; 6];
    const IPV4: u16 = 0x0800;

    fn frame(to: [u8; 6], from: [u8; 6], kind: u16, rest: &[u8]) -> Vec<u8> {
        [&to[..], &from, &kind.to_be_bytes(), rest].concat()
    }

    fn arp(sender: [u8; 6]) -> Vec<u8> {
        let message = [&ARP_FOR_IPV4[..], &[0, 1], &sender, &[192, 0, 2, 7], &[0; 6], &[192, 0, 2, 1]];
        frame(EVERYBODY, MAC, ARP, &message.concat())
    }

    #[test]
    fn a_guest_speaks_as_its_own_card_alone() {
        let now = Instant::now();
        let mut guard = Guard::new(MAC, now);
        let mut may = |frame: &[u8]| guard.lets_out(frame, now);
        assert!(may(&frame(ANOTHER, MAC, IPV4, &[0; 46])));
        assert!(may(&frame(EVERYBODY, MAC, 0x86dd, &[0; 46])));
        assert!(may(&arp(MAC)));
        assert!(!may(&frame(EVERYBODY, ANOTHER, IPV4, &[0; 46])), "another card's address");
        assert!(!may(&frame(ANOTHER, EVERYBODY, IPV4, &[0; 46])), "everybody's");
        assert!(!may(&arp(ANOTHER)), "another card in an ARP message");
        let whole = arp(MAC);
        assert!(!may(&whole[..whole.len() - 1]), "half an ARP message");
        let mut odd = whole;
        odd[HEADER + 4] = 8;
        assert!(!may(&odd), "an ARP message whose addresses are elsewhere");
    }

    #[test]
    fn a_guest_does_not_speak_to_switches_or_choose_its_network() {
        let now = Instant::now();
        let mut guard = Guard::new(MAC, now);
        let mut may = |to, kind| guard.lets_out(&frame(to, MAC, kind, &[0; 46]), now);
        assert!(!may([0x01, 0x80, 0xc2, 0, 0, 0], 0x0027));
        assert!(!may([0x01, 0x80, 0xc2, 0, 0, 0x0e], 0x88cc));
        assert!(!may(ANOTHER, 46), "a length in place of a kind");
        for kind in TAGS.into_iter().chain(FOR_CABLES) {
            assert!(!may(ANOTHER, kind));
        }
        assert!(may([0x01, 0x80, 0xc2, 0, 0, 0x10], IPV4), "one that switches pass on");
    }

    #[test]
    fn frames_too_short_for_a_header_go_neither_way() {
        let mut guard = Guard::new(MAC, Instant::now());
        let whole = frame(MAC, ANOTHER, IPV4, &[]);
        assert!(guard.lets_in(&whole));
        for len in 0..HEADER {
            assert!(!guard.lets_in(&whole[..len]) && !guard.lets_out(&whole[..len], Instant::now()));
        }
    }

    #[test]
    fn what_goes_to_everybody_has_a_limit_and_the_rest_has_none() {
        let start = Instant::now();
        let mut guard = Guard::new(MAC, start);
        let (loud, quiet) = (frame(EVERYBODY, MAC, IPV4, &[0; 46]), frame(ANOTHER, MAC, IPV4, &[0; 46]));
        let mut sent = |frame: &[u8], now| (0..10_000).filter(|_| guard.lets_out(frame, now)).count();
        assert_eq!(sent(&loud, start), 2000);
        assert_eq!(sent(&quiet, start), 10_000);
        let later = start + Duration::from_millis(500);
        assert!((999..=1001).contains(&sent(&loud, later)));
        // A long rest saves nothing up, and a clock that goes back gives nothing.
        assert_eq!(sent(&loud, later + Duration::from_secs(3600)), 2000);
        assert_eq!(sent(&loud, start), 0);
    }

    #[test]
    fn a_guest_hears_what_is_for_it_and_for_everybody() {
        let guard = Guard::new(MAC, Instant::now());
        let hears = |to, from| guard.lets_in(&frame(to, from, IPV4, &[0; 46]));
        assert!(hears(MAC, ANOTHER) && hears(EVERYBODY, ANOTHER) && hears([0x33, 0x33, 0, 0, 0, 1], ANOTHER));
        assert!(!hears(ANOTHER, [2; 6]), "what is for another card");
        assert!(!hears(EVERYBODY, MAC), "its own come back");
    }
}
