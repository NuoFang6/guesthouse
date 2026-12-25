//! The shape the core makes an allocation in, from its private data. The Windows host reads the same
//! data, so reading it is in `guesthouse-surface-data-core`.

use super::tiling::Layout;
use guesthouse_backend::{AllocationShape, MemoryKind, SurfaceShape};
use guesthouse_surface_data_core::REFRESH_NOT_SPECIFIED;
pub use guesthouse_surface_data_core::amd::allocation::*;

const PAGE: u64 = 0x1000;
const DEFAULT_SIZE: u64 = PAGE;

/// The shape the core makes the allocation in. Data the kernel would refuse gets a page, and
/// [`parse`] then refuses the call before anything is made.
pub fn shape(data: &[u8]) -> AllocationShape {
    let Ok(allocation) = parse(data) else {
        return AllocationShape {
            size: DEFAULT_SIZE,
            exact_size: DEFAULT_SIZE,
            surface: None,
            gpu_cached: false,
            kind: MemoryKind::PLAIN,
            cpu_in_video: false,
        };
    };
    let grain = u64::from(allocation.alignment).max(PAGE);
    let size = allocation.size.div_ceil(grain).saturating_mul(grain);
    let first = allocation.surfaces.first();
    AllocationShape {
        size,
        exact_size: allocation.size,
        surface: first.map(|surface| SurfaceShape {
            width: surface.width,
            height: surface.height,
            format: surface.format,
            pitch: surface.pitch,
            tiling: Layout { swizzle_mode: surface.swizzle_mode, tile_swizzle: surface.tile_swizzle }
                .tiling(),
            refresh: (REFRESH_NOT_SPECIFIED, REFRESH_NOT_SPECIFIED),
            samples: (1, 0),
            colour: surface.format,
        }),
        // The guest's driver keeps the card's caches right itself, as it does on a Windows host,
        // and counts on them: depth and stencil mapped uncached come back wrong in whole tiles.
        gpu_cached: true,
        // The swizzle mode, so the allocation path can tile the host buffer to match.
        kind: first.map_or(MemoryKind::PLAIN, |surface| MemoryKind(surface.swizzle_mode)),
        // The guest's CPU writes it write-combined and doesn't read it back at speed, as on a PC,
        // so a CPU lock can leave it in video memory, which the card reads quicker than guest
        // pages. Cacheable system memory, and any heap not known here, moves to guest pages.
        cpu_in_video: matches!(
            allocation.heap_types.first(),
            Some(&(HEAP_LOCAL_VIDEO | HEAP_INVISIBLE_VIDEO | HEAP_WRITE_COMBINED_SYSTEM))
        ),
    }
}

/// [`shape`] for a card: an APU's video memory is system RAM with no BAR to lay into the window.
pub fn shape_on(data: &[u8], is_apu: bool) -> AllocationShape {
    let mut shape = shape(data);
    shape.cpu_in_video &= !is_apu;
    shape
}

#[cfg(test)]
mod tests {
    use super::sample::{Builder, surface};
    use super::*;
    use crate::protocol::standard;
    use guesthouse_messages::standard::StandardSurface;

    #[test]
    fn a_plain_buffer_is_taken_and_sized_to_its_alignment() {
        let data = Builder { size: 0x1234, ..Builder::default() }.build();
        let allocation = parse(&data).unwrap();
        assert_eq!(allocation.size, 0x1234);
        assert!(allocation.surfaces.is_empty());
        let shape = shape(&data);
        assert_eq!(shape.size, 0x2000);
        assert_eq!(shape.exact_size, 0x1234);
        assert_eq!(shape.surface, None);
        assert_eq!(shape.kind, MemoryKind::PLAIN);
    }

    #[test]
    fn what_the_cpu_writes_combined_stays_in_video_for_it_but_not_on_an_apu() {
        let with = |heap_types: Vec<u8>| Builder { heap_types, ..Builder::default() }.build();
        for heaps in [vec![1, 1, 3, 3, 0], vec![2, 1, 3, 0, 0], vec![3, 3, 0, 0, 0]] {
            assert!(shape(&with(heaps.clone())).cpu_in_video, "{heaps:?}");
            assert!(shape_on(&with(heaps.clone()), false).cpu_in_video);
            assert!(!shape_on(&with(heaps), true).cpu_in_video);
        }
        assert!(!shape(&with(vec![4, 3, 0, 0, 0])).cpu_in_video, "a readback buffer");
        assert!(!shape(&with(vec![9])).cpu_in_video, "a heap not known here");
        assert!(!shape(&with(vec![])).cpu_in_video);
        assert!(!shape(&[0; 4]).cpu_in_video, "data the kernel would refuse");
    }

    #[test]
    fn the_first_surface_gives_the_shape() {
        let surfaces = vec![surface(1920, 1080, 27), surface(960, 540, 27)];
        let data = Builder { surfaces, second_block: true, checksum: true, ..Builder::default() }.build();
        let shape = shape(&data);
        let surface = shape.surface.unwrap();
        assert_eq!((surface.width, surface.height, surface.tiling), (1920, 1080, Some(27)));
        assert_eq!(surface.refresh, (0xFFFF_FFFE, 0xFFFF_FFFE));
        assert_eq!(shape.kind, MemoryKind(27));
    }

    #[test]
    fn the_guests_memory_may_sit_in_the_cards_caches() {
        let surfaces = vec![surface(1920, 1080, 27)];
        assert!(shape(&Builder { surfaces, ..Builder::default() }.build()).gpu_cached);
        assert!(shape(&Builder::default().build()).gpu_cached);
    }

    #[test]
    fn a_surface_keeps_its_tile_swizzle() {
        let swizzled = Surface { tile_swizzle: 0x80, ..surface(800, 600, 27) };
        let data = Builder { surfaces: vec![swizzled], ..Builder::default() }.build();
        let tiling = shape(&data).surface.unwrap().tiling.unwrap();
        assert_eq!(Layout::of(tiling), Layout { swizzle_mode: 27, tile_swizzle: 0x80 });
    }

    #[test]
    fn a_standard_surface_is_rows_in_order() {
        let (refresh, source) = ((144, 1), 0);
        let primary =
            StandardSurface { kind: 1, width: 1920, height: 1080, format: 21, pitch: 7680, refresh, source };
        let shape = shape(&standard::data(&primary));
        assert_eq!(shape.surface.unwrap().tiling, None);
        assert_eq!(shape.exact_size, 7680 * 1080);
    }

    #[test]
    fn short_or_empty_data_is_refused_and_gets_a_page() {
        for data in [&[][..], &[0u8; 3][..], &[0u8; 0x40][..]] {
            assert!(parse(data).is_err());
            assert_eq!(shape(data).size, DEFAULT_SIZE);
        }
    }
}
