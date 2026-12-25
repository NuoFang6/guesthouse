//! A guest's pictures in memory that their producer and its viewer share, for a producer that can't share a
//! graphics card's textures: Guesthouse's own VMM in its container on Windows, where Direct3D doesn't start.
//! Whoever starts the producer makes the memory, gives it to the producer, and gives the viewer a handle that
//! can only read it. A ring's handles ([`crate::wire::Handles`]) then say where in it each slot starts, in
//! bytes.

use std::ops::Range;

use crate::Descriptor;

/// The room for one slot. The largest picture is of 7680x4320 pixels, and a guest may leave some bytes between
/// its rows.
pub const PLACE: usize = 128 << 20;
/// Two rings of three. A viewer may still show a picture of the ring before the last.
pub const PLACES: usize = 6;
/// How many may look at the same time, each with as many places: a window, a program and a preview.
pub const VIEWERS: usize = 3;
/// All of it. Memory is only taken for what pictures were put in.
pub const SIZE: usize = PLACE * PLACES * VIEWERS;

/// Which bytes of the memory a picture is in, if all of it is in there. `slot` and the descriptor come from
/// the producer, which a guest may have taken over.
pub fn bytes_of(slot: u64, descriptor: &Descriptor) -> Option<Range<usize>> {
    let left = (SIZE as u64).checked_sub(slot)?;
    if !descriptor.fits(left) {
        return None;
    }
    // Neither sum is larger than the memory after that.
    let start = usize::try_from(slot + descriptor.offset).ok()?;
    Some(start..start + descriptor.stride as usize * descriptor.height as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Colour, Format};

    fn picture(width: u32, height: u32, stride: u32, offset: u64) -> Descriptor {
        let format = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };
        Descriptor { width, height, stride, offset, format, colour: Colour::SRGB }
    }

    #[test]
    fn a_picture_is_read_only_where_all_of_it_is_in_the_memory() {
        let small = picture(4, 2, 32, 8);
        assert_eq!(bytes_of(0, &small), Some(8..72));
        let last = (SIZE - 72) as u64;
        assert_eq!(bytes_of(last, &small), Some(SIZE - 64..SIZE));
        for slot in [last + 1, SIZE as u64 - 1, SIZE as u64, SIZE as u64 + 1, u64::MAX] {
            assert_eq!(bytes_of(slot, &small), None, "{slot}");
        }
        let largest = picture(7680, 4320, 7680 * 4, 0);
        let last = ((VIEWERS * PLACES - 1) * PLACE) as u64;
        assert!(bytes_of(last, &largest).is_some_and(|bytes| bytes.len() <= PLACE));
        for wrong in [
            picture(0, 2, 32, 0),
            picture(4, 0, 32, 0),
            picture(4, 2, 15, 0),
            picture(4, 2, 32, u64::MAX),
            picture(u32::MAX, u32::MAX, u32::MAX, 0),
        ] {
            assert_eq!(bytes_of(0, &wrong), None, "{wrong:?}");
        }
    }
}
