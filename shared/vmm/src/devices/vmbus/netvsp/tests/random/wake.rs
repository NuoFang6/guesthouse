// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A card that only goes on when something wakes it, as its thread does, for a driver that asks in the middle of it all.

use super::*;

/// Where a ring says how much room its writer waits for.
const PENDING: u64 = 12;

/// The bytes of a section of the send buffer.
const SECTION: u64 = 6144;

struct Asking {
    wary: Wary,
    /// The free sections of the send buffer.
    sections: Vec<u32>,
    /// The sections of what isn't completed yet, by transaction.
    asked: HashMap<u64, u32>,
    /// The questions without an answer, in order, and what they switch if they do.
    open: VecDeque<(u32, Option<[u8; 2]>)>,
    /// How many times it will still hear what is on.
    states: usize,
    on: [bool; 2],
    next_id: u32,
    woken: bool,
    held: Option<Vec<u8>>,
}

impl Asking {
    fn free(&self) -> u32 {
        let [write, read] = [0, 4].map(|field| self.wary.rig.guest.index(TO_GUEST, field));
        (read + RING as u32 - write - 1) % RING as u32
    }

    /// The guest signals if there is as much room now as the card waits for, and wasn't `before`.
    fn has_made_room(&mut self, before: u32) {
        let pending = self.wary.rig.guest.index(TO_GUEST, PENDING);
        self.woken |= pending != 0 && before < pending && self.free() >= pending;
    }

    fn read(&mut self) -> bool {
        let before = self.free();
        let Some(packet) = self.wary.rig.guest.read() else { return false };
        self.has_made_room(before);
        if packet.kind == COMPLETION {
            self.sections.push(self.asked.remove(&packet.transaction).expect("nobody asked for this"));
            return true;
        }
        if at(&packet.payload, 4) != 1 {
            // A frame. What is asked for may be on already.
            self.wary.on = self.on;
            for on in self.open.iter().filter_map(|(_, on)| *on) {
                self.wary.on.iter_mut().zip(on).for_each(|(may, on)| *may |= on == 2);
            }
            self.wary.take(&packet);
            return true;
        }
        let bytes = self.wary.rig.guest.look(&packet);
        match at(&bytes, 0) {
            7 => self.states -= 1,
            kind => {
                let (id, on) = self.open.pop_front().expect("nobody asked for this");
                let expected = if on.is_some() { 0x8000_0005 } else { 0x8000_0004 };
                assert_eq!((kind, at(&bytes, 8), at(&bytes, 12)), (expected, id, 0));
                for (now, on) in self.on.iter_mut().zip(on.unwrap_or_default()) {
                    *now = if on == 0 { *now } else { on == 2 };
                }
                self.states += usize::from(on.is_some());
            }
        }
        self.wary.rig.guest.give_back(packet.transaction);
        self.woken = true;
        true
    }

    fn ask(&mut self, random: &mut Random) {
        let Some(section) = self.sections.pop() else { return };
        self.next_id += 1;
        let on = (random.below(3) != 0).then(|| [random.below(3) as u8, random.below(3) as u8]);
        let message = match on {
            Some([ipv4, ipv6]) => {
                Guest::request(5, &[self.next_id, 0xfc01_020c, 28, 20, 0], &offloads(ipv4, ipv6))
            }
            None => Guest::request(4, &[self.next_id, 0x1_0107, 0, 20, 0], &[]),
        };
        self.asked.insert(self.wary.rig.guest.rndis_in(section, &message), section);
        self.open.push_back((self.next_id, on));
    }

    /// The card's thread until it sleeps, with so many frames that wait for it.
    fn wake(&mut self, random: &mut Random, streams: &mut [Stream], mut frames: usize) {
        self.woken = false;
        loop {
            let indices = |guest: &Guest| (guest.index(TO_HOST, 4), guest.index(TO_GUEST, 0));
            let before = indices(&self.wary.rig.guest);
            self.wary.rig.net.turn();
            let mut room = self.wary.rig.flush();
            while room && (self.held.is_some() || frames > 0) {
                let frame = self.held.take().unwrap_or_else(|| {
                    frames -= 1;
                    let frame = any_frame(random, streams);
                    self.wary.sent(&frame);
                    frame
                });
                match self.wary.rig.net.deliver(&frame) {
                    Delivery::Sent => {}
                    Delivery::NoRoom => {
                        self.held = Some(frame);
                        room = false;
                    }
                    other => panic!("{other:?}"),
                }
            }
            self.wary.rig.flush();
            assert_eq!(self.wary.rig.broken(), None);
            if before == indices(&self.wary.rig.guest) {
                return;
            }
        }
    }
}

/// The ring is empty before each time, so nothing else is left that could.
#[test]
fn only_the_room_in_the_ring_wakes_it() {
    let mut random = Random(setting("FUZZ_SEED", 0x77aa_1234_5678));
    let wary = Wary::new();
    let before = room(&wary.rig);
    let sections = (0..(SEND_LEN / SECTION) as u32).collect();
    let (asked, open) = Default::default();
    let mut card = Asking {
        wary,
        sections,
        asked,
        open,
        states: 0,
        on: [true; 2],
        next_id: 100,
        woken: false,
        held: None,
    };
    let mut streams = streams(&mut random);
    let (mut unanswered, mut held) = (0, 0);
    for _ in 0..setting("FUZZ_ROUNDS", 8) * 200 {
        let read = leave_room(&card.wary.rig.guest, 8 * (1 + random.below(60) as u32));
        let (asks_first, frames) = (random.below(2) == 0, random.below(40));
        if asks_first {
            card.ask(&mut random);
            card.wake(&mut random, &mut streams, 0);
        }
        card.wake(&mut random, &mut streams, frames);
        if !asks_first {
            card.ask(&mut random);
            card.wake(&mut random, &mut streams, 0);
        }
        unanswered += usize::from(!card.open.is_empty() || card.states > 0);
        held += usize::from(card.held.is_some());

        let squeezed = card.free();
        has_read_to(&card.wary.rig.guest, read);
        card.has_made_room(squeezed);
        loop {
            while card.read() {}
            while !card.wary.lent.is_empty() {
                card.wary.give_back(0);
                card.woken = true;
            }
            if !card.woken {
                break;
            }
            card.wake(&mut random, &mut streams, 0);
        }
        assert!(card.open.is_empty() && card.states == 0 && card.asked.is_empty(), "never answered");
        assert!(card.held.is_none() && card.wary.sent.values().all(VecDeque::is_empty), "never came");
    }
    assert!(unanswered > 100 && held > 100, "the ring was full only {unanswered} and {held} times");
    assert_eq!(room(&card.wary.rig), before, "no place is lost");
}
