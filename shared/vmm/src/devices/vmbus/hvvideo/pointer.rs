// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's pointer, put together from the pieces that it is sent in.

use std::sync::Arc;

use super::messages::ShapePart;
use crate::devices::ramfb::PointerShape;

/// The widest and the highest pointer that the protocol has.
const MOST: u32 = 96;

const CLEAR: [u8; 4] = [0; 4];
const BLACK: [u8; 4] = [0, 0, 0, 0xff];
const WHITE: [u8; 4] = [0xff; 4];

/// The pieces of a shape so far.
#[derive(Default)]
pub(super) struct Pieces {
    /// What the pieces have in common.
    of: (bool, [u32; 4]),
    next: u8,
    data: Vec<u8>,
}

impl Pieces {
    /// The whole shape, if this was the last piece of one. Pieces that don't belong together make none.
    pub(super) fn add(&mut self, part: &ShapePart) -> Option<Arc<PointerShape>> {
        let ShapePart { index, is_coloured, width, height, hot_x, hot_y, data } = *part;
        let of = (is_coloured, [width, height, hot_x, hot_y]);
        if !(1..=MOST).contains(&width) || !(1..=MOST).contains(&height) {
            *self = Self::default();
            return None;
        }
        let (width, height) = (width as usize, height as usize);
        let needed = if is_coloured { width * 4 * height } else { width.div_ceil(8) * height * 2 };
        let is_last = index == ShapePart::LAST;
        let goes_on = self.next > 0 && self.of == of && (is_last || index == self.next);
        // The last piece may be the only one, whatever was begun before it.
        if !goes_on || is_last && data.len() >= needed {
            *self = Self { of, ..Self::default() };
            if index != 0 && !is_last {
                return None;
            }
        }
        // Never more than a whole shape.
        self.data.extend(&data[..data.len().min(needed - self.data.len())]);
        if !is_last {
            self.next += 1;
            return None;
        }
        let data = std::mem::take(self).data;
        if data.len() < needed {
            return None;
        }
        let pixels = if is_coloured {
            // The lowest row comes first, as in Windows' own bitmaps. The hot spot is counted from the top even so.
            data.rchunks_exact(width * 4).collect::<Vec<_>>().concat()
        } else {
            two_colours(width, height, &data)
        };
        let hot = |at: u32, size: usize| at.min(size as u32 - 1);
        Some(Arc::new(PointerShape {
            width: width as u32,
            height: height as u32,
            hot_x: hot(hot_x, width),
            hot_y: hot(hot_y, height),
            pixels,
        }))
    }
}

/// The pixels of a pointer in black and white. The first picture has a one where the screen stays, the second one
/// where the pointer is white, and both where it turns the screen's colours around. No viewer can do that, so it
/// is black there, with an edge of white to be seen on black too.
fn two_colours(width: usize, height: usize, data: &[u8]) -> Vec<u8> {
    let row = width.div_ceil(8);
    let bit = |picture: usize, x: usize, y: usize| {
        data[(picture * height + y) * row + x / 8] & 0x80 >> (x % 8) != 0
    };
    let turns = |x: usize, y: usize| bit(0, x, y) && bit(1, x, y);
    let is_edge = |x: usize, y: usize| {
        let near = |at: usize, size: usize| at.saturating_sub(1)..(at + 2).min(size);
        near(y, height).any(|y| near(x, width).any(|x| turns(x, y)))
    };
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            pixels.extend(match (bit(0, x, y), bit(1, x, y)) {
                (false, false) | (true, true) => BLACK,
                (false, true) => WHITE,
                (true, false) if is_edge(x, y) => WHITE,
                (true, false) => CLEAR,
            });
        }
    }
    pixels
}

#[cfg(test)]
mod tests;
