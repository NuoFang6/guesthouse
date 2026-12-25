//! What the guest's kernel is told of an allocation, from the driver's private data.

use super::standard::{BLOCKS_DEEP, BLOCKS_WIDE, COLOURS, SIZE, TILED};
use super::tiling::{BLOCK_LIMIT, GOB_HEIGHT, GOB_WIDTH, surface_bytes};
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

/// How a surface lies in its memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rows {
    pub height: u32,
    /// From one row to the next, in bytes.
    pub pitch: u32,
    /// `None` if the rows lie one after the other.
    pub blocks: Option<Blocks>,
}

/// The blocks of a tiled surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blocks {
    /// How high one is: `1 << high` GOBs.
    pub high: u32,
    /// How many there are next to each other. One is a GOB wide.
    pub across: u32,
    pub down: u32,
}

/// `None` for a buffer, and for data that isn't exactly in the form known here. A newer driver may have another, and
/// its numbers would then mean something else.
pub fn rows(data: &[u8]) -> Option<Rows> {
    let at: &AllocationLayout = &ALLOCATION_617;
    let is_known = data.len() == SIZE && word(data, at.own_length)? as usize == SIZE;
    let surface = described(data).filter(|_| is_known)?;
    let across = word(data, at.columns)?;
    let is_tiled = word(data, at.depth_bits)? & TILED != 0;
    let blocks = match across {
        // It says that it has blocks, and not how many.
        0 if is_tiled => return None,
        0 => None,
        // Others need more memory than is reckoned here.
        _ if word(data, BLOCKS_WIDE)? != 0 || word(data, BLOCKS_DEEP)? != 1 => return None,
        across => Some(Blocks { high: word(data, at.tiling)?, across, down: word(data, at.rows)? }),
    };
    let pitch = match word(data, at.pitch)? {
        // Some have none there, but a GOB is always as wide.
        0 => across.checked_mul(GOB_WIDTH as u32)?,
        pitch => pitch,
    };
    Some(Rows { height: surface.height, pitch, blocks })
}

/// Whether a pixel is four bytes with blue first, by the driver's own number for that.
pub fn has_blue_first(data: &[u8]) -> bool {
    let colour = data.get(ALLOCATION_617.colour);
    colour.is_some_and(|colour| COLOURS.iter().any(|(_, known)| known == colour))
}

impl Rows {
    /// How many bytes it fills if each row has at least so many. An error says what in the data can't be.
    pub fn bytes(&self, least_row: u64) -> Result<u64, String> {
        let Self { height, pitch, blocks } = *self;
        if u64::from(pitch) < least_row {
            return Err(format!("the driver's data says {pitch:#x} bytes for a row of {least_row:#x}"));
        }
        let Some(Blocks { high, across, down }) = blocks else {
            return Ok(u64::from(pitch) * u64::from(height));
        };
        if high >= BLOCK_LIMIT {
            return Err(format!("blocks of height {high} aren't known"));
        }
        let (wide, rows) = (u64::from(across) * GOB_WIDTH, u64::from(down) * (GOB_HEIGHT << high));
        if wide < least_row || rows < u64::from(height) {
            return Err(format!("{across} by {down} blocks of height {high} are too few for the picture"));
        }
        let by_blocks = wide.checked_mul(rows);
        let by_pitch = surface_bytes(pitch, height, high);
        by_blocks.zip(by_pitch).map(|(one, other)| one.max(other)).ok_or_else(|| "it's too large".into())
    }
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
        assert_eq!(rows(&buffer), None, "a buffer");
    }

    fn full_hd() -> Vec<u8> {
        let (refresh, source) = ((60, 1), 0);
        let primary =
            StandardSurface { kind: 1, width: 1920, height: 1080, format: 21, pitch: 0, refresh, source };
        standard::data(&ALLOCATION_617, &primary).unwrap()
    }

    fn with(at: usize, value: u32) -> Vec<u8> {
        changed(full_hd(), at, value)
    }

    fn changed(mut data: Vec<u8>, at: usize, value: u32) -> Vec<u8> {
        data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        data
    }

    #[test]
    fn a_tiled_surface_fills_whole_blocks() {
        let tiled = rows(&full_hd()).unwrap();
        let blocks = Some(Blocks { high: 4, across: 120, down: 9 });
        assert_eq!(tiled, Rows { height: 1080, pitch: 7680, blocks });
        assert_eq!(tiled.bytes(7680), Ok(7680 * 1152));
        let no_blocks = with(ALLOCATION_617.columns, 0);
        assert_eq!(rows(&no_blocks), None, "tiled, and without blocks");
        let plain = rows(&changed(no_blocks, ALLOCATION_617.depth_bits, 4)).unwrap();
        assert_eq!((plain.blocks, plain.bytes(7680)), (None, Ok(7680 * 1080)));
        // With no row length, the blocks say it.
        assert_eq!(rows(&with(ALLOCATION_617.pitch, 0)), Some(tiled));
    }

    #[test]
    fn a_layout_that_can_not_be_is_refused() {
        let layout = &ALLOCATION_617;
        for (at, value, why) in [
            (layout.pitch, 7679, "for a row of"),
            (layout.tiling, BLOCK_LIMIT, "aren't known"),
            (layout.tiling, u32::MAX, "aren't known"),
            (layout.tiling, 3, "too few"),
            (layout.columns, 119, "too few"),
            (layout.rows, 8, "too few"),
        ] {
            let refused = rows(&with(at, value)).unwrap().bytes(7680).unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
        // The largest numbers there are make 77 bits, which don't wrap.
        let mut most = with(layout.columns, u32::MAX);
        most[layout.rows..layout.rows + 4].fill(0xFF);
        assert_eq!(rows(&most).unwrap().bytes(7680), Err("it's too large".into()));
    }

    #[test]
    fn data_in_another_form_says_nothing_of_the_rows() {
        let good = full_hd();
        assert_eq!(rows(&good[..SIZE - 1]), None);
        assert_eq!(rows(&[good.as_slice(), &[0]].concat()), None);
        assert_eq!(rows(&with(ALLOCATION_617.own_length, SIZE as u32 + 8)), None);
        assert_eq!(rows(&with(0, 0)), None);
        for (at, value) in [(BLOCKS_WIDE, 1), (BLOCKS_DEEP, 0), (BLOCKS_DEEP, 2)] {
            assert_eq!(rows(&with(at, value)), None, "blocks that aren't one GOB wide, or not one deep");
        }
        assert_eq!(rows(&[]), None);
    }
}
