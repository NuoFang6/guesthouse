//! The shape of a shared primary, the surface the guest's kernel makes for a display source, and its
//! private data, which the Windows host uses too.

use guesthouse_backend::{AllocationShape, MemoryKind, SurfaceShape};
use guesthouse_messages::standard::StandardSurface;
pub use guesthouse_surface_data_core::nvidia::standard::*;

/// Video memory comes in pages of this size for anything as large as a screen.
const BIG_PAGE: u64 = 0x1_0000;
/// The core's own colour word for a standard surface, which is no special case for a copy.
const STANDARD_COLOUR: u32 = 0;

/// The shape of a shared primary [`data`] describes: tiled the same way.
pub fn shape(surface: &StandardSurface) -> Option<AllocationShape> {
    let tiled = blocks_of(surface)?;
    Some(AllocationShape {
        size: tiled.bytes.div_ceil(BIG_PAGE).checked_mul(BIG_PAGE)?,
        exact_size: tiled.bytes,
        surface: Some(SurfaceShape {
            width: surface.width,
            height: surface.height,
            format: surface.format,
            pitch: tiled.pitch,
            tiling: Some(tiled.block),
            refresh: surface.refresh,
            samples: (1, 0),
            colour: STANDARD_COLOUR,
        }),
        gpu_cached: false,
        kind: MemoryKind::PLAIN,
        cpu_in_video: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::private_data;
    use crate::profile::{AllocationLayout, GUEST_617};

    const LAYOUT: &AllocationLayout = &GUEST_617.allocation;

    fn surface(kind: u32, format: u32) -> StandardSurface {
        StandardSurface {
            kind,
            width: 1920,
            height: 1080,
            format,
            pitch: 7680,
            refresh: (0xFFFF_FFFE, 0xFFFF_FFFE),
            source: 0,
        }
    }

    #[test]
    fn the_data_and_the_shape_agree() {
        let primary = surface(1, 21);
        let read = private_data::surface_shape(LAYOUT, &data(LAYOUT, &primary).unwrap()).unwrap();
        let shape = shape(&primary).unwrap();
        let made = shape.surface.unwrap();
        assert_eq!((read.width, read.height, read.pitch, read.tiling), (1920, 1080, 7680, Some(4)));
        assert_eq!((made.pitch, made.tiling), (read.pitch, read.tiling));
        assert_eq!(shape.exact_size, 0x87_0000);
        assert_eq!(shape.size, 0x87_0000);
    }

    #[test]
    fn other_surfaces_keep_the_daemons_record() {
        for kind in [2, 3, 4] {
            assert_eq!(data(LAYOUT, &surface(kind, 21)), None, "kind {kind}");
            assert_eq!(shape(&surface(kind, 21)), None, "kind {kind}");
        }
        assert_eq!(data(LAYOUT, &surface(1, 113)), None);
    }

    #[test]
    fn a_short_screen_gets_a_shorter_block() {
        let short = StandardSurface { height: 60, ..surface(1, 21) };
        assert_eq!(shape(&short).unwrap().surface.unwrap().tiling, Some(3));
    }
}
