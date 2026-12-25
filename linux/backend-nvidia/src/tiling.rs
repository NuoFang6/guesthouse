//! How the copy engine lays out a tiled surface. Field names and limits are in the open kernel
//! module's header for the copy class, `clc7b5.h`.
//!
//! A surface is built from GOBs of 64 bytes by 8 rows. A block is one GOB wide and `1 << block` GOBs
//! high, and a surface fills whole blocks, so its pitch and height both round up to them.

pub use guesthouse_surface_data_core::nvidia::tiling::{BLOCK_LIMIT, GOB_HEIGHT, GOB_WIDTH, surface_bytes};

/// The source's origin is two 16-bit fields of one word.
const ORIGIN_LIMIT: u64 = 1 << 16;

/// Whether a corner fits the engine's origin fields.
pub fn origin_fits(x: u64, y: u64) -> bool {
    x < ORIGIN_LIMIT && y < ORIGIN_LIMIT
}

/// The block height of the frame ring's tiles: sixteen GOBs, 128 rows.
pub const RING_BLOCK: u32 = 4;

// The parts of a DRM format modifier for NVIDIA's 2D block-linear layout, from the kernel's
// `drm_fourcc.h` (DRM_FORMAT_MOD_NVIDIA_BLOCK_LINEAR_2D).
const MODIFIER_VENDOR_NVIDIA: u64 = 0x03 << 56;
const MODIFIER_2D: u64 = 0x10;
const MODIFIER_KIND_SHIFT: u32 = 12;
const MODIFIER_GOB_KIND_SHIFT: u32 = 20;
const MODIFIER_SECTOR_LAYOUT_SHIFT: u32 = 22;
/// The page kind of plain block-linear memory, from Turing on.
const KIND_GENERIC: u64 = 0x06;
/// GOBs as Turing and every later generation lay them out.
const GOB_KIND_TURING: u64 = 2;
/// Desktop GPUs' sector layout, as against Tegra's.
const SECTOR_LAYOUT_DESKTOP: u64 = 1;

/// The modifier that names uncompressed block-linear memory of this block height to EGL and a
/// compositor.
pub fn block_linear_modifier(block: u32) -> u64 {
    MODIFIER_VENDOR_NVIDIA
        | MODIFIER_2D
        | u64::from(block)
        | KIND_GENERIC << MODIFIER_KIND_SHIFT
        | GOB_KIND_TURING << MODIFIER_GOB_KIND_SHIFT
        | SECTOR_LAYOUT_DESKTOP << MODIFIER_SECTOR_LAYOUT_SHIFT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rings_tiles_are_named_as_nvidias_egl_names_them() {
        // From eglQueryDmaBufModifiersEXT for XB30 on an RTX 5090 with driver 620.70.06.
        assert_eq!(block_linear_modifier(RING_BLOCK), 0x0300_0000_0060_6014);
        assert_eq!(block_linear_modifier(5), 0x0300_0000_0060_6015);
    }

    #[test]
    fn a_4k_slot_in_the_rings_tiles_ends_on_a_whole_block() {
        let rows = 2160u64.div_ceil(GOB_HEIGHT << RING_BLOCK) * (GOB_HEIGHT << RING_BLOCK);
        assert_eq!(surface_bytes(15360, 2160, RING_BLOCK), Some(15360 * rows));
    }

    #[test]
    fn a_corner_has_sixteen_bits_each_way() {
        assert!(origin_fits(0xFFFF, 0xFFFF));
        assert!(!origin_fits(0x1_0000, 0));
        assert!(!origin_fits(0, 0x1_0000));
    }
}
