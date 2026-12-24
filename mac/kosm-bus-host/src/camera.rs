// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the VMM and `guesthouse-camera-helper` say to each other on a [`crate::packet_pipe`].
//!
//! The VMM asks again and again while the guest uses its camera, each time with the number of this use. The helper
//! has the PC's camera only while it's asked, and sends each picture in parts that carry the number, so that a
//! picture of an earlier use never gets to the guest. Neither trusts the other's numbers and lengths.

use std::time::Duration;

/// The one size the guest's camera has.
pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 480;
/// Two bytes for each point, as YUY2 has them.
pub const PICTURE_BYTES: usize = WIDTH * HEIGHT * 2;
/// The guest's camera says that it has ten pictures a second.
pub const PICTURE_EVERY: Duration = Duration::from_millis(100);
/// How often the VMM asks.
pub const ASK_EVERY: Duration = Duration::from_millis(100);
/// The helper lets go of the camera when it wasn't asked for so long.
pub const LINGERS: Duration = Duration::from_millis(500);

/// What the helper is handed by whoever serves the pipe in its place, as its command line names it.
pub const HANDLES: [&str; 1] = ["camera"];
/// How the helper ends what it says when it has turned the camera on, and off.
pub const IS_ON: &str = "the guest uses the PC's camera";
pub const IS_OFF: &str = "the PC's camera is off again";

const ASK: u8 = 1;
const PART: u8 = 2;
/// A kind, three zeros, the use's number and, for a part, its place in the picture.
const ASK_BYTES: usize = 8;
const PART_HEADER: usize = 12;
/// The pipe has room for two of these.
const PART_BYTES: usize = 24 * 1024;
/// The longest packet there is, either way.
pub const LONGEST_PACKET: usize = PART_HEADER + PART_BYTES;

/// What the VMM says first, as whoever says nothing only looked for the pipe.
pub const HELLO: [u8; ASK_BYTES] = [0; ASK_BYTES];

fn number(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Asks for pictures for the use with this number.
pub fn ask(of_use: u32) -> [u8; ASK_BYTES] {
    let mut packet = [0; ASK_BYTES];
    packet[0] = ASK;
    packet[4..].copy_from_slice(&of_use.to_le_bytes());
    packet
}

/// The number in a packet that asks, or none for any other packet.
pub fn asked(packet: &[u8]) -> Option<u32> {
    if packet.len() == ASK_BYTES && packet[..4] == [ASK, 0, 0, 0] { number(&packet[4..]) } else { None }
}

/// The packets with a picture, one after the other in `packet`. `send` says whether to go on.
pub fn in_parts(of_use: u32, picture: &[u8], mut send: impl FnMut(&[u8]) -> bool) -> bool {
    let mut packet = Vec::with_capacity(LONGEST_PACKET);
    picture.chunks(PART_BYTES).enumerate().all(|(n, part)| {
        packet.clear();
        packet.extend([PART, 0, 0, 0]);
        packet.extend(of_use.to_le_bytes());
        packet.extend(((n * PART_BYTES) as u32).to_le_bytes());
        packet.extend(part);
        send(&packet)
    })
}

/// Puts a picture together from its parts, for one use of the camera.
pub struct Picture {
    of_use: u32,
    so_far: Vec<u8>,
}

impl Picture {
    pub fn new(of_use: u32) -> Self {
        Self { of_use, so_far: Vec::new() }
    }

    /// Takes a packet, and returns the picture that it completes. A part of another use, or one that isn't the next, is
    /// left out, and with it the picture that it would have been in.
    pub fn take(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let (header, part) = packet.split_at_checked(PART_HEADER)?;
        if header[..4] != [PART, 0, 0, 0] || number(&header[4..8]) != Some(self.of_use) {
            return None;
        }
        let at = number(&header[8..])? as usize;
        if at == 0 {
            self.so_far.clear();
        }
        if part.is_empty() || at != self.so_far.len() || part.len() > PICTURE_BYTES - at {
            self.so_far.clear();
            return None;
        }
        self.so_far.reserve_exact(PICTURE_BYTES - at);
        self.so_far.extend_from_slice(part);
        (self.so_far.len() == PICTURE_BYTES).then(|| std::mem::take(&mut self.so_far))
    }
}

/// The `n`th picture of a camera that there isn't: stripes that move, with the number in the first points.
pub fn made_up(n: u32) -> Vec<u8> {
    let mut picture = Vec::with_capacity(PICTURE_BYTES);
    for y in 0..HEIGHT {
        for x in 0..WIDTH / 2 {
            let brightness = (2 * x + y).wrapping_add(8 * n as usize) as u8;
            picture.extend([brightness, (x / 2) as u8, brightness, (y / 2) as u8]);
        }
    }
    picture[..4].copy_from_slice(&n.to_le_bytes());
    picture
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(seed: u8) -> Vec<u8> {
        (0..PICTURE_BYTES).map(|n| (n / 251) as u8 ^ seed).collect()
    }

    fn parts(of_use: u32, picture: &[u8]) -> Vec<Vec<u8>> {
        let mut all = Vec::new();
        assert!(in_parts(of_use, picture, |packet| {
            all.push(packet.to_vec());
            true
        }));
        all
    }

    #[test]
    fn a_picture_comes_out_as_it_went_in() {
        let mut into = Picture::new(7);
        for seed in [1, 2] {
            let packets = parts(7, &picture(seed));
            assert!(packets.iter().all(|packet| packet.len() <= LONGEST_PACKET));
            let (last, first) = packets.split_last().unwrap();
            assert!(first.iter().all(|packet| into.take(packet).is_none()));
            assert!(into.take(last) == Some(picture(seed)));
        }
        assert_eq!(asked(&ask(0xfedc_ba98)), Some(0xfedc_ba98));
        assert_eq!(asked(&HELLO), None);
    }

    #[test]
    fn a_part_that_is_missing_or_of_another_use_leaves_its_picture_out() {
        let packets = parts(7, &picture(1));
        let mut into = Picture::new(7);
        let mut complete = |packets: &[Vec<u8>]| packets.iter().filter_map(|p| into.take(p)).count();
        assert_eq!(complete(&[&packets[..3], &packets[4..]].concat()), 0);
        assert_eq!(complete(&[&packets[..3], &packets[2..]].concat()), 0, "one came twice");
        assert_eq!(complete(&parts(6, &picture(1))), 0);
        // Those of another use in between change nothing.
        assert_eq!(complete(&[&packets[..3], &parts(6, &picture(2))[..], &packets[3..]].concat()), 1);
    }

    #[test]
    fn nothing_that_is_no_packet_is_taken_for_one() {
        let mut into = Picture::new(7);
        let packet = |at: u32, size: usize| {
            [&[PART, 0, 0, 0][..], &7u32.to_le_bytes(), &at.to_le_bytes(), &vec![0; size]].concat()
        };
        for (at, size) in [(0, 0), (u32::MAX, 16), (PICTURE_BYTES as u32, 1), (0, PICTURE_BYTES + 1)] {
            assert_eq!(into.take(&packet(at, size)), None);
        }
        for size in 0..PART_HEADER {
            assert_eq!(into.take(&packet(0, 1)[..size]), None);
        }
        assert!(into.take(&packet(0, PICTURE_BYTES)).is_some());
        for wrong in [&[][..], &[ASK], &[ASK, 0, 0, 0, 1, 2, 3], &[ASK, 1, 0, 0, 1, 2, 3, 4], &[0; 9]] {
            assert_eq!(asked(wrong), None);
        }
    }
}
