//! What the guest's kernel is told of the surfaces that it makes itself, and what is known of any surface.
//!
//! The kernel asks once for the size of the data and once for the data, and hands that back when it makes the
//! surface. The data has the form that the vendor's own kernel driver uses, as on a Linux host. What is chosen
//! for each kind is in [`AMD`] and [`NVIDIA`] below, and what is in the data is in `amd::standard` and
//! `nvidia::standard` of `guesthouse-surface-data-core`.

use guesthouse_messages::standard::{StandardRecord, StandardSurface};
use guesthouse_surface_data_core::nvidia::allocation::Blocks;
use guesthouse_surface_data_core::{REFRESH_NOT_SPECIFIED, Surface, amd, nvidia};

use super::bounds::Size;
use crate::Vendor;

/// The largest texture that Direct3D has. No screen is larger.
pub(crate) const LONGEST_SIDE: u32 = 16384;

/// How a surface is described.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Data {
    /// As the vendor's kernel driver does it, or as [`Data::Ours`] where that isn't known.
    Vendors,
    /// As a program of the guest's would describe it, without what only the vendor's kernel driver writes. Only
    /// there for AMD's.
    #[cfg_attr(not(test), expect(dead_code, reason = "the other choice, which only the tests use"))]
    Programs,
    /// By our own record, which no driver knows. For a surface that no driver gets: in the guest's own pages, or for its
    /// processor alone (`program/staging.rs`).
    Ours,
    /// Not at all: the guest hears that it isn't supported, and has no such surface.
    Refused,
}

/// What each kind of surface is described with.
struct Choices {
    /// What a screen shows when a program has it to itself, or before DWM runs.
    shared_primary: Data,
    /// What the guest's processor draws on, in the card's memory.
    shadow: Data,
    /// What a finished picture is copied to for a display with no card. In the guest's pages, or in memory of the
    /// process where no driver would know it.
    staging: Data,
    /// What GDI draws on, or a program's own memory for the card to reach.
    gdi: Data,
}

/// The same as on a Linux host. If the driver refuses one, that one's line is the one to change. The driver never
/// gets the staging surface's, as that is in the guest's pages.
const AMD: Choices = Choices {
    shared_primary: Data::Vendors,
    shadow: Data::Vendors,
    staging: Data::Vendors,
    gdi: Data::Vendors,
};

/// The same as on a Linux host, where the driver's data is known for a shared primary alone.
const NVIDIA: Choices =
    Choices { shared_primary: Data::Vendors, shadow: Data::Ours, staging: Data::Ours, gdi: Data::Ours };

const SHARED_PRIMARY: u32 = 1;
const SHADOW: u32 = 2;
const STAGING: u32 = 3;
const GDI: u32 = 4;

fn choice(vendor: Vendor, kind: u32) -> Data {
    let choices = match vendor {
        Vendor::Amd => AMD,
        Vendor::Nvidia => NVIDIA,
    };
    match kind {
        SHARED_PRIMARY => choices.shared_primary,
        SHADOW => choices.shadow,
        STAGING => choices.staging,
        GDI => choices.gdi,
        _ => Data::Refused,
    }
}

/// Whether there can be such a surface. The sizes are the guest's, and the driver's data is made from them.
fn is_possible(surface: &StandardSurface) -> bool {
    // A program's own memory has no format. It is as wide as it is long, and one row high.
    if surface.kind == GDI && surface.format == 0 {
        return surface.width > 0 && surface.height == 1;
    }
    let sides = 1..=LONGEST_SIDE;
    sides.contains(&surface.width) && sides.contains(&surface.height)
}

/// The private data for a surface of the guest's kernel, or `None` for one that it can't have.
pub fn describe(vendor: Vendor, surface: &StandardSurface) -> Option<Vec<u8>> {
    if is_possible(surface) { data_by(choice(vendor, surface.kind), vendor, surface) } else { None }
}

fn data_by(choice: Data, vendor: Vendor, surface: &StandardSurface) -> Option<Vec<u8>> {
    let vendors = match (choice, vendor) {
        (Data::Refused, _) => return None,
        (Data::Ours, _) => None,
        (Data::Vendors, Vendor::Amd) => Some(amd::standard::data(surface)),
        (Data::Programs, Vendor::Amd) => Some(amd::standard::data_as_a_program(surface)),
        (Data::Vendors | Data::Programs, Vendor::Nvidia) => {
            nvidia::standard::data(&nvidia::ALLOCATION_617, surface)
        }
    };
    Some(vendors.unwrap_or_else(|| surface.record_data()))
}

/// What a surface is, by its private data: a program's own, whose driver wrote that, or one of the kernel's.
/// `None` for a buffer, and for data that is neither.
pub fn described(vendor: Vendor, private_data: &[u8]) -> Option<Surface> {
    if let Some(record) = StandardRecord::parse(private_data) {
        let refresh = if record.refresh == (0, 0) {
            (REFRESH_NOT_SPECIFIED, REFRESH_NOT_SPECIFIED)
        } else {
            record.refresh
        };
        return Some(Surface {
            width: record.width,
            height: record.height,
            format: 0,
            samples: (1, 0),
            refresh,
        });
    }
    match vendor {
        Vendor::Amd => amd::allocation::described(private_data),
        Vendor::Nvidia => nvidia::allocation::described(private_data),
    }
}

/// How a program's surface lies in its memory by its private data, for the log.
pub fn layout_in_words(vendor: Vendor, private_data: &[u8]) -> Option<String> {
    if vendor == Vendor::Nvidia {
        return nvidias_layout_in_words(private_data);
    }
    let read = amd::allocation::parse(private_data).ok()?;
    let first = read.surfaces.first()?;
    let written = amd::allocation::written_tile_swizzle(private_data)?;
    let is_right = written == u32::from(first.tile_swizzle);
    Some(format!(
        "{}x{}, rows {} apart, tiling {}, tile offset {written:#x}{}, {:#x} bytes at multiples of {:#x}",
        first.width,
        first.height,
        first.pitch,
        first.swizzle_mode,
        if is_right { "" } else { " (TOO LARGE to be one)" },
        read.size,
        read.alignment
    ))
}

/// `None` if the data isn't in the known form, as a newer driver's may not be.
fn nvidias_layout_in_words(private_data: &[u8]) -> Option<String> {
    let surface = nvidia::allocation::described(private_data)?;
    let rows = nvidia::allocation::rows(private_data)?;
    let lies = match rows.blocks {
        None => "one after the other".into(),
        Some(Blocks { high, across, down }) => format!("in {across} by {down} blocks of height {high}"),
    };
    let bytes = rows.bytes(0).map_or_else(|why| why, |bytes| format!("{bytes:#x} bytes"));
    let (width, height, pitch) = (surface.width, surface.height, rows.pitch);
    Some(format!("{width}x{height}, rows {pitch} apart, {lies}, {bytes} by its data"))
}

/// How many bytes there are from one row to the next, for a surface that the guest's kernel had described. Its
/// processor goes by the same number, which it got with the answer.
pub fn row_length(vendor: Vendor, private_data: &[u8]) -> Option<u32> {
    if let Some(record) = StandardRecord::parse(private_data) {
        return Some(record.pitch);
    }
    match vendor {
        Vendor::Amd => Some(amd::allocation::parse(private_data).ok()?.surfaces.first()?.pitch),
        // A staging surface has our own record there.
        Vendor::Nvidia => None,
    }
}

/// A picture whose rows lie in memory one after the other, with four bytes a pixel and blue first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InRows {
    pub size: Size,
    /// How far they are apart, in bytes.
    pub pitch: u32,
}

/// The same for one with our own record. The guest has had that in its hands, so it's looked at like anything else of the
/// guest's.
pub fn rows_of_record(private_data: &[u8]) -> Option<InRows> {
    let StandardRecord { width, height, pitch, .. } = StandardRecord::parse(private_data)?;
    let has_sides = [width, height].iter().all(|side| (1..=LONGEST_SIDE).contains(side));
    let has_pixels = has_sides && pitch >= width * 4 && pitch.is_multiple_of(4);
    // No row of ours is longer than the longest one's.
    (has_pixels && pitch <= LONGEST_SIDE * 4).then_some(InRows { size: (width, height), pitch })
}

/// `None` for a surface that lies in another way, or where its driver's data doesn't say. With NVIDIA's this is not yet
/// tested on a card. Its data doesn't say how much memory there is, so that is for the copier to find out, which it does
/// before Direct3D gets a surface.
pub fn in_rows(vendor: Vendor, private_data: &[u8]) -> Option<InRows> {
    // AMD's numbers for such pixels. In the second the fourth byte means nothing.
    const FORMATS: [u32; 2] = [21, 22];
    if vendor == Vendor::Nvidia {
        return nvidias_in_rows(private_data);
    }
    let read = amd::allocation::parse(private_data).ok()?;
    let &[surface] = read.surfaces.as_slice() else { return None };
    let (width, height, pitch) = (surface.width, surface.height, surface.pitch);
    let is_plain = surface.swizzle_mode == 0 && surface.dimensions == 2 && FORMATS.contains(&surface.format);
    let has_sides = [width, height].iter().all(|side| (1..=LONGEST_SIDE).contains(side));
    let has_pixels = u64::from(pitch) >= u64::from(width) * 4 && pitch.is_multiple_of(4);
    let has_room = u64::from(pitch) * u64::from(height) <= read.size;
    (is_plain && has_sides && has_pixels && has_room).then_some(InRows { size: (width, height), pitch })
}

/// The size of a picture that lies in blocks which only the card's driver reads. AMD's are left to whoever made them.
pub fn in_blocks(vendor: Vendor, private_data: &[u8]) -> Option<Size> {
    if vendor != Vendor::Nvidia || !nvidia::allocation::has_blue_first(private_data) {
        return None;
    }
    let surface = nvidia::allocation::described(private_data)?;
    nvidia::allocation::rows(private_data)?.blocks?;
    let size = (surface.width, surface.height);
    [size.0, size.1].iter().all(|side| (1..=LONGEST_SIDE).contains(side)).then_some(size)
}

fn nvidias_in_rows(private_data: &[u8]) -> Option<InRows> {
    let surface = nvidia::allocation::described(private_data)?;
    let rows = nvidia::allocation::rows(private_data)?;
    let (width, height, pitch) = (surface.width, surface.height, rows.pitch);
    let is_plain = rows.blocks.is_none() && nvidia::allocation::has_blue_first(private_data);
    let has_sides = [width, height].iter().all(|side| (1..=LONGEST_SIDE).contains(side));
    let has_pixels = u64::from(pitch) >= u64::from(width) * 4 && pitch.is_multiple_of(4);
    (is_plain && has_sides && has_pixels).then_some(InRows { size: (width, height), pitch })
}

#[cfg(test)]
mod tests {
    use amd::allocation::sample::{self, Builder};

    use super::*;

    const VENDORS: [Vendor; 2] = [Vendor::Amd, Vendor::Nvidia];

    fn surface(kind: u32, width: u32, height: u32) -> StandardSurface {
        // As the message's reader does it, where a row that is far too long wraps.
        let pitch = (u64::from(width) * 4).next_multiple_of(256) as u32;
        StandardSurface { kind, width, height, format: 21, pitch, refresh: (60, 1), source: 0 }
    }

    #[test]
    fn what_a_surface_is_made_from_says_what_it_is() {
        for vendor in VENDORS {
            for kind in [SHARED_PRIMARY, SHADOW, STAGING, GDI] {
                let data = describe(vendor, &surface(kind, 1920, 1080)).unwrap();
                let read = described(vendor, &data).unwrap();
                assert_eq!((read.width, read.height), (1920, 1080), "{vendor:?} {kind}");
                if kind == STAGING {
                    assert_eq!(row_length(vendor, &data), Some(7680), "{vendor:?}");
                }
            }
        }
    }

    #[test]
    fn only_a_surface_with_its_rows_in_order_is_one() {
        let kernels = describe(Vendor::Amd, &surface(STAGING, 800, 600)).unwrap();
        let rows = InRows { size: (800, 600), pitch: 3328 };
        assert_eq!(in_rows(Vendor::Amd, &kernels), Some(rows));
        assert_eq!(in_rows(Vendor::Nvidia, &kernels), None);
        // As a program's driver describes one, with more memory than its rows need.
        let good = amd::allocation::Surface { pitch: 3328, format: 21, ..sample::surface(800, 600, 0) };
        let of =
            |surfaces, size| in_rows(Vendor::Amd, &Builder { surfaces, size, ..Default::default() }.build());
        assert_eq!(of(vec![good], 0x20_0000), Some(rows));
        assert_eq!(of(vec![good], 3328 * 600), Some(rows));
        assert_eq!(of(vec![good], 3328 * 600 - 1), None);
        assert_eq!(of(vec![good, good], 0x40_0000), None);
        for wrong in [
            amd::allocation::Surface { swizzle_mode: 27, ..good },
            amd::allocation::Surface { format: 28, ..good },
            amd::allocation::Surface { pitch: 3199, ..good },
            amd::allocation::Surface { pitch: 3330, ..good },
            amd::allocation::Surface { width: LONGEST_SIDE + 1, pitch: 0x2_0000, ..good },
        ] {
            assert_eq!(of(vec![wrong], 1 << 30), None, "{wrong:?}");
        }
    }

    #[test]
    fn the_log_says_how_nvidias_surfaces_lie() {
        let mut data = describe(Vendor::Nvidia, &surface(SHARED_PRIMARY, 1920, 1080)).unwrap();
        let said = layout_in_words(Vendor::Nvidia, &data).unwrap();
        assert_eq!(
            said,
            "1920x1080, rows 7680 apart, in 120 by 9 blocks of height 4, 0x870000 bytes by its data"
        );
        data[nvidia::ALLOCATION_617.columns..][..4].fill(0);
        assert_eq!(layout_in_words(Vendor::Nvidia, &data), None, "tiled, and without blocks");
        data[nvidia::ALLOCATION_617.depth_bits..][..4].copy_from_slice(&4u32.to_le_bytes());
        let said = layout_in_words(Vendor::Nvidia, &data).unwrap();
        assert!(said.contains("one after the other, 0x7e9000 bytes"), "{said}");
        data.push(0);
        assert_eq!(layout_in_words(Vendor::Nvidia, &data), None);
    }

    #[test]
    fn nvidias_surfaces_can_have_their_rows_in_order_too() {
        let at = &nvidia::ALLOCATION_617;
        let tiled = describe(Vendor::Nvidia, &surface(SHARED_PRIMARY, 1920, 1080)).unwrap();
        assert_eq!(in_rows(Vendor::Nvidia, &tiled), None, "it's tiled");
        assert!(in_blocks(Vendor::Nvidia, &tiled).is_some());
        assert_eq!(in_blocks(Vendor::Amd, &tiled), None);
        assert_eq!(in_blocks(Vendor::Nvidia, &tiled[1..]), None);
        let with = |changes: &[(usize, u32)]| {
            let mut data = tiled.clone();
            changes.iter().for_each(|&(at, value)| data[at..at + 4].copy_from_slice(&value.to_le_bytes()));
            in_rows(Vendor::Nvidia, &data)
        };
        let (no_blocks, not_tiled) = ((at.columns, 0), (at.depth_bits, 4));
        assert_eq!(with(&[no_blocks]), None, "it says that it's tiled");
        assert_eq!(with(&[no_blocks, not_tiled]), Some(InRows { size: (1920, 1080), pitch: 7680 }));
        assert_eq!(
            with(&[no_blocks, not_tiled, (at.pitch, 8192)]),
            Some(InRows { size: (1920, 1080), pitch: 8192 })
        );
        for wrong in [
            (at.pitch, 7676),
            (at.pitch, 7682),
            (at.pitch, 0),
            (at.width, 0),
            (at.height, LONGEST_SIDE + 1),
            // Colours that nobody has looked into.
            (at.colour, 0),
            (at.colour, 0x0A),
            // Another form of the data.
            (at.own_length, 1),
        ] {
            assert_eq!(with(&[no_blocks, not_tiled, wrong]), None, "{wrong:?}");
        }
    }

    /// The guest may have changed our record.
    #[test]
    fn a_record_of_ours_is_looked_at_before_it_counts() {
        let of = |width, height, pitch| {
            rows_of_record(&StandardSurface { pitch, ..surface(STAGING, width, height) }.record_data())
        };
        assert_eq!(of(800, 600, 3328), Some(InRows { size: (800, 600), pitch: 3328 }));
        assert_eq!(of(LONGEST_SIDE, LONGEST_SIDE, LONGEST_SIDE * 4).unwrap().pitch, 65536);
        for (width, height, pitch) in [
            (0, 600, 3328),
            (800, 0, 3328),
            (800, 600, 3196),
            (800, 600, 3330),
            (800, 600, LONGEST_SIDE * 4 + 4),
            (LONGEST_SIDE + 1, 1, LONGEST_SIDE * 4),
            (0x4000_0000, 1, 0),
        ] {
            assert_eq!(of(width, height, pitch), None, "{width}x{height} in {pitch}");
        }
        assert_eq!(rows_of_record(&[]), None);
    }

    #[test]
    fn amds_driver_would_take_all_of_ours() {
        for kind in [SHARED_PRIMARY, SHADOW, STAGING, GDI] {
            let data = describe(Vendor::Amd, &surface(kind, 1024, 768)).unwrap();
            assert_eq!(amd::allocation::parse(&data).unwrap().size, 4096 * 768, "{kind}");
        }
    }

    /// Whichever is chosen, the rest here reads the same of it.
    #[test]
    fn every_choice_says_what_the_surface_is() {
        for vendor in VENDORS {
            for choice in [Data::Vendors, Data::Programs, Data::Ours] {
                let data = data_by(choice, vendor, &surface(SHARED_PRIMARY, 1280, 720)).unwrap();
                let read = described(vendor, &data).unwrap();
                assert_eq!((read.width, read.height), (1280, 720), "{vendor:?} {choice:?}");
            }
            assert_eq!(data_by(Data::Refused, vendor, &surface(SHARED_PRIMARY, 1280, 720)), None);
        }
    }

    #[test]
    fn a_primary_of_nvidias_in_a_format_not_known_gets_our_own_record() {
        let primary = StandardSurface { format: 113, ..surface(SHARED_PRIMARY, 800, 600) };
        let data = describe(Vendor::Nvidia, &primary).unwrap();
        assert!(StandardRecord::parse(&data).is_some());
        let known = describe(Vendor::Nvidia, &surface(SHARED_PRIMARY, 800, 600)).unwrap();
        assert!(StandardRecord::parse(&known).is_none());
    }

    #[test]
    fn a_surface_that_can_not_be_is_refused() {
        for vendor in VENDORS {
            for (kind, width, height) in [
                (SHARED_PRIMARY, 0, 1080),
                (SHARED_PRIMARY, 1920, 0),
                (STAGING, LONGEST_SIDE + 1, 1),
                (SHADOW, u32::MAX, u32::MAX),
                (0, 1920, 1080),
                (5, 1920, 1080),
                (u32::MAX, 1920, 1080),
            ] {
                assert_eq!(describe(vendor, &surface(kind, width, height)), None, "{kind} {width} {height}");
            }
            assert!(describe(vendor, &surface(STAGING, LONGEST_SIDE, LONGEST_SIDE)).is_some());
        }
    }

    #[test]
    fn a_programs_own_memory_may_be_long_but_is_one_row() {
        let memory =
            |width, height| StandardSurface { format: 0, pitch: width, ..surface(GDI, width, height) };
        for vendor in VENDORS {
            assert!(describe(vendor, &memory(1 << 28, 1)).is_some());
            assert!(describe(vendor, &memory(u32::MAX, 1)).is_some());
            assert_eq!(describe(vendor, &memory(1 << 28, 2)), None);
            assert_eq!(describe(vendor, &memory(0, 1)), None);
        }
    }

    #[test]
    fn a_buffer_and_nonsense_are_no_surface() {
        for vendor in VENDORS {
            for data in [&[][..], b"GPVS", &[0; 0x24A], &[0xFF; 0x1E4]] {
                assert_eq!(described(vendor, data), None, "{vendor:?}");
            }
        }
    }
}
