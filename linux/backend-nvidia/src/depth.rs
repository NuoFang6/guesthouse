//! Depth and stencil surfaces. On Turing, Ampere and Ada the depth unit only takes memory whose page kind
//! matches the surface's packing, and faults on anything else. The RM picks that kind when it's asked
//! for depth memory and told the packing, so a depth surface passes on the packing its driver chose.
//! Blackwell's RM gives such memory the plain kind anyway, so nothing changes there.

use crate::page_kind::{CLASS_S8, CLASS_S8Z24, CLASS_Z16, CLASS_Z24S8, CLASS_ZF32_X24S8};
use guesthouse_backend::MemoryKind;

/// Bit 1 of the usage byte marks a surface the guest's driver will use for depth or stencil.
const USAGE_DEPTH_STENCIL: u8 = 1 << 1;

// The fields of the RM's attribute word that say how a depth surface is packed.
const DEPTH_SHIFT: u32 = 0;
const DEPTH_MASK: u32 = 7;
const Z_FLOAT_SHIFT: u32 = 18;
const PACKING_SHIFT: u32 = 19;
const PACKING_MASK: u32 = 7;
const DEPTH_UNKNOWN: u32 = 0;
const DEPTH_8: u32 = 1;
const DEPTH_16: u32 = 2;
const DEPTH_32: u32 = 4;
const DEPTH_64: u32 = 5;
const Z_FLOAT: u32 = 1 << Z_FLOAT_SHIFT;

/// The packings the RM has a depth kind for. Any other leaves it with no kind, and it refuses. The
/// first, 8 bits deep, is stencil alone.
const FIXED_PACKINGS: [u32; 5] = [PACKING_Z24S8, PACKING_S8Z24, PACKING_Z24X8, PACKING_X8Z24, PACKING_Z16];
const FLOAT_PACKINGS: [u32; 2] = [PACKING_Z32, PACKING_Z32_X24S8];
const PACKING_Z24S8: u32 = 0;
const PACKING_S8Z24: u32 = 1;
const PACKING_Z32: u32 = 2;
const PACKING_Z24X8: u32 = 3;
const PACKING_X8Z24: u32 = 4;
const PACKING_Z32_X24S8: u32 = 5;
const PACKING_Z16: u32 = 7;

/// The attribute bits the RM chooses a depth kind from. Nothing else is passed on, so the guest's
/// requests for compression or Z culling don't reach it.
const KIND_BITS: u32 = DEPTH_MASK << DEPTH_SHIFT | Z_FLOAT | PACKING_BITS;
const PACKING_BITS: u32 = PACKING_MASK << PACKING_SHIFT;

const fn packed(packing: u32) -> u32 {
    packing << PACKING_SHIFT
}

// The guest's format byte for each depth format its driver makes, and the packing each one is laid
// out in. A typeless surface a program may bind for depth gets one of these too.
const FORMAT_Z16: u8 = 0x16;
const FORMAT_S8Z24: u8 = 0x17;
/// A second 24 bit depth format. NVIDIA's Vulkan driver describes a depth image with it on a Turing
/// card, and asks for the packing of the one above.
const FORMAT_DEPTH_24: u8 = 0x19;
const FORMAT_Z32_FLOAT: u8 = 0x38;
const FORMAT_Z32_FLOAT_X24S8: u8 = 0x39;
const FORMAT_PACKINGS: [(u8, u32); 5] = [
    (FORMAT_Z16, packed(PACKING_Z16) | DEPTH_16),
    (FORMAT_S8Z24, packed(PACKING_S8Z24) | DEPTH_32),
    (FORMAT_DEPTH_24, packed(PACKING_S8Z24) | DEPTH_32),
    (FORMAT_Z32_FLOAT, Z_FLOAT | packed(PACKING_Z32) | DEPTH_32),
    (FORMAT_Z32_FLOAT_X24S8, Z_FLOAT | packed(PACKING_Z32_X24S8) | DEPTH_64),
];

/// Which surfaces a generation gives a depth kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepthKinds {
    /// A surface its usage marks for depth, if it states its packing. Blackwell, whose RM gives
    /// plain memory for these anyway.
    AsStated,
    /// Every depth surface, found by its usage or its format, as the depth unit faults on any left
    /// plain. Small ones come with no usage, and one that states no packing gets its format's.
    /// Turing, Ampere and Ada.
    Always,
}

/// The kind bits of the packing an attribute word states, if the RM has a kind for it.
fn stated(attributes: u32) -> Option<u32> {
    let depth = attributes >> DEPTH_SHIFT & DEPTH_MASK;
    let packing = attributes >> PACKING_SHIFT & PACKING_MASK;
    let float = attributes >> Z_FLOAT_SHIFT & 1 == 1;
    let has_kind = match (depth, float) {
        (DEPTH_UNKNOWN, _) => false,
        (_, false) => FIXED_PACKINGS.contains(&packing),
        (_, true) => FLOAT_PACKINGS.contains(&packing),
    };
    has_kind.then_some(attributes & KIND_BITS)
}

/// Whether a word's packing gives pages of another kind than its format's, which the depth unit would
/// fault on. OpenGL makes a big depth buffer from pieces, and a piece's word can give its depth and
/// leave the packing at zero, which reads as [`PACKING_Z24S8`] whatever the format is. Stencil alone
/// has a kind of its own under any fixed point format, so there it's no mistake.
fn disagrees(stated: u32, format: u32) -> bool {
    let class = view_class(MemoryKind(stated));
    let stencil_alone = class == Some(CLASS_S8) && format & Z_FLOAT == 0;
    !stencil_alone && class != view_class(MemoryKind(format))
}

/// What a surface's memory should be, from its usage byte, its format byte and the attribute word its
/// driver asked for. A depth surface that states its packing gets those bits, unless its format is
/// known and lives on pages of another kind: then it gets its format's. Where the rule is
/// [`DepthKinds::Always`], so does one that states none. Anything else is plain memory, as
/// everything was before.
pub fn memory_kind(rule: DepthKinds, usage: u8, format: u8, attributes: u32) -> MemoryKind {
    let marked = usage & USAGE_DEPTH_STENCIL != 0;
    let format_bits = FORMAT_PACKINGS.iter().find(|known| known.0 == format).map(|known| known.1);
    let is_depth = match rule {
        DepthKinds::AsStated => marked,
        DepthKinds::Always => marked || format_bits.is_some(),
    };
    if !is_depth {
        if rule == DepthKinds::Always {
            // Says which surface it was, should the depth unit fault on one this didn't know.
            log::debug!(
                "a surface (usage {usage:#x}, format {format:#x}, attributes {attributes:#x}) is plain"
            );
        }
        return MemoryKind::PLAIN;
    }
    let said = format!("usage {usage:#x}, format {format:#x}, attributes {attributes:#x}");
    let chosen = match (stated(attributes), rule) {
        (Some(bits), _) if format_bits.is_some_and(|known| disagrees(bits, known)) => {
            log::debug!("a depth surface's attributes name another page kind than its format ({said})");
            format_bits
        }
        (Some(bits), _) => {
            let packing_unsaid =
                view_class(MemoryKind(bits)) == Some(CLASS_Z24S8) && bits & PACKING_BITS == 0;
            if format_bits.is_none() && packing_unsaid && rule == DepthKinds::Always {
                log::debug!("a depth surface's format isn't known here ({said}), so it's taken as Z24S8");
            }
            Some(bits)
        }
        (None, DepthKinds::Always) => format_bits,
        (None, DepthKinds::AsStated) => None,
    };
    match chosen {
        Some(bits) => {
            log::debug!("a depth surface ({said}) gets depth memory with {bits:#x}");
            MemoryKind(bits)
        }
        None if rule == DepthKinds::Always => {
            log::warn!("a depth surface ({said}) has no depth kind here, so it gets plain memory");
            MemoryKind::PLAIN
        }
        None => {
            log::debug!("a depth surface ({said}) doesn't say its packing, so it gets plain memory");
            MemoryKind::PLAIN
        }
    }
}

/// The depth class a map names for pages laid out as this kind of memory, in the numbering of
/// [`crate::page_kind`]. `None` for plain memory, and for 32 bit float depth with no stencil, whose
/// pages are of the plain kind.
pub fn view_class(kind: MemoryKind) -> Option<u8> {
    let bits = stated(kind.0)?;
    let depth = bits >> DEPTH_SHIFT & DEPTH_MASK;
    let packing = bits >> PACKING_SHIFT & PACKING_MASK;
    let float = bits & Z_FLOAT != 0;
    match (packing, float) {
        (PACKING_Z24S8, false) if depth == DEPTH_8 => Some(CLASS_S8),
        (PACKING_Z24S8 | PACKING_Z24X8, false) => Some(CLASS_Z24S8),
        (PACKING_S8Z24 | PACKING_X8Z24, false) => Some(CLASS_S8Z24),
        (PACKING_Z16, false) => Some(CLASS_Z16),
        (PACKING_Z32_X24S8, true) => Some(CLASS_ZF32_X24S8),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DepthKinds::{Always, AsStated};

    #[test]
    fn each_kind_of_depth_memory_names_its_class() {
        let class_of = |format: u8| view_class(memory_kind(Always, NO_USAGE, format, 0));
        assert_eq!(class_of(FORMAT_Z16), Some(CLASS_Z16));
        assert_eq!(class_of(FORMAT_S8Z24), Some(CLASS_S8Z24));
        assert_eq!(class_of(FORMAT_Z32_FLOAT_X24S8), Some(CLASS_ZF32_X24S8));
        assert_eq!(class_of(FORMAT_Z32_FLOAT), None, "its pages are plain");
        assert_eq!(view_class(MemoryKind::PLAIN), None);
        assert_eq!(view_class(MemoryKind(packed(PACKING_Z24S8) | DEPTH_32)), Some(CLASS_Z24S8));
        assert_eq!(view_class(MemoryKind(packed(PACKING_Z24S8) | DEPTH_8)), Some(CLASS_S8));
    }

    const RENDER_TARGET: u8 = 0x11;
    const DEPTH_STENCIL: u8 = 0x12;
    /// What a small depth surface carries, which the driver places itself.
    const NO_USAGE: u8 = 0;
    const BLOCK_LINEAR: u32 = 2 << 16;
    const COMPRESS_ANY: u32 = 2 << 12;
    const FOUR_SAMPLES: u32 = 3 << 4;
    const FORMAT_RGBA8: u8 = 0x20;
    const FORMAT_BGRA8: u8 = 0x07;
    /// The formats typeless surfaces get when nothing may bind them for depth.
    const FORMAT_R24G8_TYPELESS: u8 = 0x64;
    const FORMAT_R32G8X24_TYPELESS: u8 = 0x53;

    /// What Ada's driver asks for each depth format.
    const ADA_D16: u32 = 0x3A_0002;
    const ADA_D24S8: u32 = 0x0A_0004;
    const ADA_D32F: u32 = 0x16_0004;
    const ADA_D32FS8: u32 = 0x2E_0005;

    #[test]
    fn each_depth_format_from_ada_keeps_its_packing() {
        for (format, asked, kind) in [
            (FORMAT_Z16, ADA_D16, 0x38_0002),
            (FORMAT_S8Z24, ADA_D24S8, 0x08_0004),
            (FORMAT_Z32_FLOAT, ADA_D32F, 0x14_0004),
            (FORMAT_Z32_FLOAT_X24S8, ADA_D32FS8, 0x2C_0005),
        ] {
            for rule in [AsStated, Always] {
                assert_eq!(memory_kind(rule, DEPTH_STENCIL, format, asked), MemoryKind(kind), "{format:#x}");
            }
            let multisampled = asked | FOUR_SAMPLES | COMPRESS_ANY;
            assert_eq!(memory_kind(Always, DEPTH_STENCIL, format, multisampled), MemoryKind(kind));
        }
    }

    #[test]
    fn a_vulkan_depth_image_on_turing_is_known_by_its_format() {
        // As an RTX 2080's log has it: the image's description, with a usage that marks nothing.
        const DESCRIPTION: u8 = 0x01;
        let kind = memory_kind(Always, DESCRIPTION, FORMAT_DEPTH_24, ADA_D24S8);
        assert_eq!(kind, MemoryKind(0x08_0004));
        assert_eq!(view_class(kind), Some(crate::page_kind::CLASS_S8Z24));
        assert_eq!(memory_kind(Always, DESCRIPTION, FORMAT_DEPTH_24, 0), MemoryKind(0x08_0004));
        assert_eq!(memory_kind(AsStated, DESCRIPTION, FORMAT_DEPTH_24, ADA_D24S8), MemoryKind::PLAIN);
    }

    #[test]
    fn a_small_depth_surface_with_no_usage_still_gets_its_kind() {
        let small = ADA_D24S8 | 5 << 4;
        assert_eq!(memory_kind(Always, NO_USAGE, FORMAT_S8Z24, small), MemoryKind(0x08_0004));
        assert_eq!(memory_kind(Always, NO_USAGE, FORMAT_Z16, ADA_D16), MemoryKind(0x38_0002));
        assert_eq!(memory_kind(AsStated, NO_USAGE, FORMAT_S8Z24, small), MemoryKind::PLAIN);
    }

    #[test]
    fn a_depth_surface_that_does_not_say_its_packing_gets_its_formats() {
        // Blackwell's driver keeps stencil apart and asks this way.
        for (format, kind) in FORMAT_PACKINGS {
            assert_eq!(memory_kind(Always, DEPTH_STENCIL, format, BLOCK_LINEAR), MemoryKind(kind));
            assert_eq!(memory_kind(Always, NO_USAGE, format, BLOCK_LINEAR), MemoryKind(kind));
            assert_eq!(memory_kind(AsStated, DEPTH_STENCIL, format, BLOCK_LINEAR), MemoryKind::PLAIN);
        }
    }

    #[test]
    fn a_float_format_wins_over_a_word_that_says_fixed_point() {
        // As an RTX 2080's OpenGL log has it: the first piece of a float depth buffer.
        const OPENGL_PIECE: u32 = 0x80_0004;
        let float = Z_FLOAT | packed(PACKING_Z32) | DEPTH_32;
        for rule in [AsStated, Always] {
            assert_eq!(memory_kind(rule, DEPTH_STENCIL, FORMAT_Z32_FLOAT, OPENGL_PIECE), MemoryKind(float));
        }
        let fixed = packed(PACKING_S8Z24) | DEPTH_32;
        assert_eq!(memory_kind(Always, DEPTH_STENCIL, FORMAT_S8Z24, float), MemoryKind(fixed));
    }

    #[test]
    fn a_piece_that_leaves_its_packing_out_gets_its_formats() {
        /// A piece's word: its depth, and the packing field at zero.
        const PIECE: u32 = 0x80_0000;
        for rule in [AsStated, Always] {
            for (format, word, kind) in [
                (FORMAT_Z16, PIECE | DEPTH_16, 0x38_0002),
                (FORMAT_S8Z24, PIECE | DEPTH_32, 0x08_0004),
                (FORMAT_DEPTH_24, PIECE | DEPTH_32, 0x08_0004),
                (FORMAT_S8Z24, packed(PACKING_Z24X8) | DEPTH_32, 0x08_0004),
                (FORMAT_Z32_FLOAT, 0x2C_0005, 0x14_0004),
                (FORMAT_Z32_FLOAT_X24S8, 0x14_0004, 0x2C_0005),
                (0x99, PIECE | DEPTH_32, 0x00_0004),
            ] {
                let made = memory_kind(rule, DEPTH_STENCIL, format, word);
                assert_eq!(made, MemoryKind(kind), "format {format:#x}, word {word:#x}");
            }
        }
    }

    #[test]
    fn every_known_format_gets_pages_of_its_own_kind_whatever_the_word_says() {
        // Bits the kind doesn't come from: samples, compression, Z culling, layout, and the top byte.
        const NOISE: [u32; 5] = [0, 3 << 23, FOUR_SAMPLES | COMPRESS_ANY, 1 << 10, BLOCK_LINEAR];
        let words = (0..=DEPTH_MASK)
            .flat_map(|depth| [0, Z_FLOAT].map(|float| depth | float))
            .flat_map(|word| (0..=PACKING_MASK).map(move |packing| word | packed(packing)));
        for (word, noise) in words.flat_map(|word| NOISE.map(|noise| (word, noise))) {
            let asked = word | noise;
            assert_eq!(asked & KIND_BITS, word, "the noise must leave the kind bits alone");
            for ((format, own), rule) in
                FORMAT_PACKINGS.into_iter().flat_map(|known| [(known, AsStated), (known, Always)])
            {
                let made = memory_kind(rule, DEPTH_STENCIL, format, asked);
                let at = format!("format {format:#x}, word {asked:#x}, {rule:?}: {made:?}");
                let Some(said) = stated(asked) else {
                    let expected = if rule == Always { MemoryKind(own) } else { MemoryKind::PLAIN };
                    assert_eq!(made, expected, "{at}");
                    continue;
                };
                let stencil_alone = word == DEPTH_8;
                if stencil_alone && own & Z_FLOAT == 0 {
                    assert_eq!(made, MemoryKind(DEPTH_8), "{at}");
                    continue;
                }
                assert_eq!(view_class(made), view_class(MemoryKind(own)), "{at}");
                assert_eq!(made.0 & Z_FLOAT, own & Z_FLOAT, "{at}");
                if view_class(MemoryKind(said)) == view_class(MemoryKind(own)) {
                    assert_eq!(made, MemoryKind(word), "a word that agrees keeps its bits: {at}");
                }
            }
        }
    }

    #[test]
    fn an_unknown_format_leaves_the_words_packing_in_force() {
        let unknown = 0x99;
        for word in 0..=PACKING_MASK {
            for depth in [DEPTH_16, DEPTH_32, DEPTH_64] {
                let (fixed, float) = (packed(word) | depth, packed(word) | depth | Z_FLOAT);
                for asked in [fixed, float] {
                    let kind = stated(asked).map_or(MemoryKind::PLAIN, MemoryKind);
                    for rule in [AsStated, Always] {
                        assert_eq!(memory_kind(rule, DEPTH_STENCIL, unknown, asked), kind, "{asked:#x}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_stated_packing_on_pages_of_the_formats_kind_keeps_its_bits() {
        let asked = packed(PACKING_X8Z24) | DEPTH_32;
        assert_eq!(memory_kind(Always, DEPTH_STENCIL, FORMAT_S8Z24, asked), MemoryKind(asked));
    }

    #[test]
    fn stencil_alone_stays_stencil_under_a_fixed_point_format() {
        for rule in [AsStated, Always] {
            for format in [FORMAT_Z16, FORMAT_S8Z24, FORMAT_DEPTH_24] {
                assert_eq!(memory_kind(rule, DEPTH_STENCIL, format, DEPTH_8), MemoryKind(DEPTH_8));
            }
            // Under a float format the word is wrong on float, and that comes first.
            assert_eq!(memory_kind(rule, DEPTH_STENCIL, FORMAT_Z32_FLOAT, DEPTH_8), MemoryKind(0x14_0004));
        }
        // The RM reads 8 bits as stencil only with the packing at zero. With any other it goes by the
        // packing, so such a word is held to its format like the rest.
        let odd = packed(PACKING_Z16) | DEPTH_8;
        assert_eq!(memory_kind(Always, DEPTH_STENCIL, FORMAT_S8Z24, odd), MemoryKind(0x08_0004));
    }

    #[test]
    fn a_stencil_surface_is_8_bits_deep() {
        const DEPTH_8: u32 = 1;
        for rule in [AsStated, Always] {
            assert_eq!(memory_kind(rule, DEPTH_STENCIL, 0, BLOCK_LINEAR | DEPTH_8), MemoryKind(DEPTH_8));
        }
    }

    #[test]
    fn compression_and_the_rest_are_not_passed_on() {
        let asked = 0x3 << 23 | BLOCK_LINEAR | COMPRESS_ANY | 1 << 10 | packed(PACKING_S8Z24) | DEPTH_32;
        for rule in [AsStated, Always] {
            let kind = memory_kind(rule, DEPTH_STENCIL, FORMAT_S8Z24, asked);
            assert_eq!(kind, MemoryKind(packed(PACKING_S8Z24) | DEPTH_32));
        }
    }

    #[test]
    fn a_depth_surface_of_an_unknown_format_that_does_not_say_is_plain() {
        for rule in [AsStated, Always] {
            assert_eq!(memory_kind(rule, DEPTH_STENCIL, 0x99, BLOCK_LINEAR), MemoryKind::PLAIN);
        }
    }

    #[test]
    fn a_packing_the_rm_has_no_kind_for_is_not_a_stated_one() {
        let unknown = 0x99;
        let wrong =
            [packed(PACKING_Z32) | DEPTH_32, Z_FLOAT | packed(PACKING_Z16) | DEPTH_16, packed(6) | DEPTH_32];
        for asked in wrong {
            assert_eq!(memory_kind(AsStated, DEPTH_STENCIL, unknown, asked), MemoryKind::PLAIN);
            assert_eq!(memory_kind(Always, DEPTH_STENCIL, unknown, asked), MemoryKind::PLAIN);
        }
        let asked = packed(PACKING_Z32) | DEPTH_32;
        assert_eq!(memory_kind(Always, DEPTH_STENCIL, FORMAT_Z32_FLOAT, asked), MemoryKind(0x14_0004));
    }

    #[test]
    fn colour_surfaces_are_plain_whatever_they_ask() {
        let asked = BLOCK_LINEAR | COMPRESS_ANY | DEPTH_32;
        for rule in [AsStated, Always] {
            assert_eq!(memory_kind(rule, RENDER_TARGET, FORMAT_RGBA8, asked), MemoryKind::PLAIN);
            let z16 = packed(PACKING_Z16) | DEPTH_16;
            assert_eq!(memory_kind(rule, 0x10, FORMAT_BGRA8, z16), MemoryKind::PLAIN);
            assert_eq!(memory_kind(rule, 0, 0, 0), MemoryKind::PLAIN);
        }
    }

    #[test]
    fn a_typeless_surface_nothing_may_bind_for_depth_is_plain() {
        for format in [FORMAT_R24G8_TYPELESS, FORMAT_R32G8X24_TYPELESS] {
            assert_eq!(memory_kind(Always, 0x10, format, BLOCK_LINEAR | DEPTH_32), MemoryKind::PLAIN);
        }
    }
}
