// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the guest reads of the monitor on Hyper-V's screen: VESA's block of 128 bytes, EDID 1.4.

/// Three letters of five bits each, for a maker of monitors that there isn't.
const MAKER: u16 = letter(b'G') << 10 | letter(b'S') << 5 | letter(b'T');

const fn letter(ascii: u8) -> u16 {
    (ascii - b'A' + 1) as u16
}

/// 13 bytes, as each name has.
const NAME: &[u8; 13] = b"Guesthouse\n  ";
/// The widest and the highest that a timing has the bits for.
pub(super) const MOST: u16 = 0xfff;

/// The timing of a size at 60 Hz, with gaps as short as VESA's for flat screens. A large one that has no number for
/// its clock gets the fastest that there is. It says nothing of a size in millimetres.
fn timing((width, height): (u16, u16)) -> [u8; 18] {
    const GAP: u16 = 160;
    // The picture has to stand still for 460 microseconds.
    let lines = (height / 34).max(16);
    let clock = u32::from(width + GAP) * u32::from(height + lines) * 60 / 10_000;
    let [clock, faster] = u16::try_from(clock).unwrap_or(u16::MAX).to_le_bytes();
    let [w, h, gap, lines] = [width, height, GAP, lines].map(u16::to_le_bytes);
    let upper = |size: [u8; 2], gap: [u8; 2]| size[1] << 4 | gap[1];
    let (across, down) = (upper(w, gap), upper(h, lines));
    [clock, faster, w[0], gap[0], across, h[0], lines[0], down, 48, 32, 3 << 4 | 5, 0, 0, 0, 0, 0, 0, 0x1a]
}

/// Of a monitor that likes this size best, each side of which is [`MOST`] at most.
pub(super) fn block(size: (u16, u16)) -> [u8; 128] {
    let mut block = [0; 128];
    block[1..7].fill(0xff);
    block[8..10].copy_from_slice(&MAKER.to_be_bytes());
    // The product's number, and that it was made in 2026. One of another size is another monitor, by its serial
    // number.
    block[10] = 1;
    block[12..14].copy_from_slice(&size.0.to_le_bytes());
    block[14..16].copy_from_slice(&size.1.to_le_bytes());
    block[17] = (2026 - 1990) as u8;
    // Version 1.4, digital, of no known size, gamma 2.2, sRGB, and the first timing is the preferred one.
    block[18..25].copy_from_slice(&[1, 4, 0x80, 0, 0, 120, 0x06]);
    // Where red, green, blue and white are in sRGB.
    block[25..35].copy_from_slice(&[0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54]);
    // No standard timings.
    block[38..54].fill(1);
    block[54..72].copy_from_slice(&timing(size));
    block[75] = 0xfc;
    block[77..90].copy_from_slice(NAME);
    // Two more places, with nothing in them.
    block[93] = 0x10;
    block[111] = 0x10;
    block[127] = block.iter().fold(0u8, |sum, byte| sum.wrapping_sub(*byte));
    block
}
