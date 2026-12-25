//! What the guest's kernel is told of an allocation, from the driver's private data.

use super::{ALLOCATION_617, AllocationLayout};
use crate::Surface;

fn word(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().expect("four bytes")))
}

/// `None` for a buffer, which has no width or height, and for data in another format.
pub fn described(data: &[u8]) -> Option<Surface> {
    let at: &AllocationLayout = &ALLOCATION_617;
    // The same least length as the Linux host asks for.
    if data.first_chunk::<4>() != Some(at.magic) || word(data, at.rows).is_none() {
        return None;
    }
    let surface = Surface {
        width: word(data, at.width)?,
        height: word(data, at.height)?,
        format: u32::from(data[at.format]),
        samples: (word(data, at.samples)?, word(data, at.samples + 4)?),
        refresh: (word(data, at.refresh)?, word(data, at.refresh + 4)?),
    };
    (surface.width != 0 && surface.height != 0).then_some(surface)
}

#[cfg(test)]
mod tests {
    use super::super::standard;
    use super::*;
    use guesthouse_messages::standard::StandardSurface;

    #[test]
    fn a_shared_primary_reads_back() {
        let (refresh, source) = ((144, 1), 0);
        let primary =
            StandardSurface { kind: 1, width: 2560, height: 1440, format: 21, pitch: 0, refresh, source };
        let data = standard::data(&ALLOCATION_617, &primary).unwrap();
        let surface = described(&data).unwrap();
        assert_eq!((surface.width, surface.height, surface.refresh), (2560, 1440, (144, 1)));
        assert_eq!(described(&data[..ALLOCATION_617.rows + 3]), None, "cut short");
        assert_eq!(described(&[]), None);
        let mut buffer = data;
        buffer[ALLOCATION_617.height..ALLOCATION_617.height + 4].fill(0);
        assert_eq!(described(&buffer), None, "a buffer");
    }
}
