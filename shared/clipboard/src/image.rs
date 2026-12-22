// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest's image, decoded and written anew before a host's programs see it.
//!
//! A PNG from a guest is bytes the guest chose, and what a host does with an image on its
//! clipboard is run a decoder over it: the system's, in the window's process and in every program
//! that pastes it, with the colour profile, the metadata and the extra chunks a PNG may carry.
//! `png_from_guest` decodes the pixels here, in a decoder written in safe Rust, and writes a new
//! PNG that holds nothing but those pixels at 8 bits a channel. The system's decoders then read a
//! file this end made; the guest chooses its pixels and nothing else.

use crate::wire::{MOST_DATA, is_png};
use std::io::Cursor;

/// The most pixels an image may have: about 122 MiB as decoded RGBA.
pub const MOST_PIXELS: u64 = 32_000_000;

/// The pixels of the guest's PNG as a new PNG: its first picture, 8 bits a channel, no profile,
/// no metadata, no animation. `None` when it is no PNG that decodes whole, has more than
/// `MOST_PIXELS`, or does not fit `MOST_DATA` written anew.
pub fn png_from_guest(png: &[u8]) -> Option<Vec<u8>> {
    if !is_png(png) || png.len() as u64 > MOST_DATA {
        return None;
    }
    let mut decoder = png::Decoder::new(Cursor::new(png));
    // Palettes and low depths become 8 bits a channel, 16 bits are cut to 8.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = reader.info().size();
    // Before a byte of pixels is allocated.
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MOST_PIXELS {
        return None;
    }
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut pixels).ok()?;
    if (frame.width, frame.height) != (width, height) || frame.bit_depth != png::BitDepth::Eight {
        return None;
    }
    pixels.truncate(frame.buffer_size());
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(frame.color_type);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&pixels).ok()?;
    writer.finish().ok()?;
    (out.len() as u64 <= MOST_DATA).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG of `pixels` as the encoder writes it once `set` had its say.
    fn png_of(
        width: u32,
        height: u32,
        color: png::ColorType,
        depth: png::BitDepth,
        pixels: &[u8],
        set: impl FnOnce(&mut png::Encoder<&mut Vec<u8>>),
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        set(&mut encoder);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        out
    }

    /// The names of a PNG's chunks, in order.
    fn chunks(png: &[u8]) -> Vec<String> {
        let (mut at, mut names) = (8, Vec::new());
        while at + 8 <= png.len() {
            let length = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            names.push(String::from_utf8_lossy(&png[at + 4..at + 8]).into_owned());
            at += 12 + length;
        }
        names
    }

    fn decoded(png: &[u8]) -> (png::ColorType, png::BitDepth, Vec<u8>) {
        let mut reader = png::Decoder::new(Cursor::new(png)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut pixels).unwrap();
        pixels.truncate(frame.buffer_size());
        (frame.color_type, frame.bit_depth, pixels)
    }

    #[test]
    fn the_pixels_stay_and_everything_else_a_png_may_carry_is_gone() {
        let pixels: Vec<u8> = (0..4 * 3 * 4).map(|n| (n * 5) as u8).collect();
        let carried = png_of(4, 3, png::ColorType::Rgba, png::BitDepth::Eight, &pixels, |encoder| {
            encoder.add_text_chunk("Comment".into(), "from the guest".into()).unwrap();
            encoder.set_source_gamma(png::ScaledFloat::new(0.5));
        });
        assert!(chunks(&carried).iter().any(|name| name == "tEXt"));
        let anew = png_from_guest(&carried).unwrap();
        assert_eq!(chunks(&anew), ["IHDR", "IDAT", "IEND"]);
        assert_eq!(decoded(&anew), (png::ColorType::Rgba, png::BitDepth::Eight, pixels));
    }

    #[test]
    fn palettes_and_sixteen_bits_become_eight_bits_a_channel() {
        let indexed = png_of(2, 1, png::ColorType::Indexed, png::BitDepth::Eight, &[1, 0], |encoder| {
            encoder.set_palette(vec![10, 20, 30, 40, 50, 60]);
            encoder.set_trns(vec![255, 128]);
        });
        let anew = png_from_guest(&indexed).unwrap();
        assert_eq!(chunks(&anew), ["IHDR", "IDAT", "IEND"]);
        assert_eq!(
            decoded(&anew),
            (png::ColorType::Rgba, png::BitDepth::Eight, vec![40, 50, 60, 128, 10, 20, 30, 255])
        );
        let deep = png_of(1, 1, png::ColorType::Rgb, png::BitDepth::Sixteen, &[1, 2, 3, 4, 5, 6], |_| {});
        assert_eq!(
            decoded(&png_from_guest(&deep).unwrap()),
            (png::ColorType::Rgb, png::BitDepth::Eight, vec![1, 3, 5])
        );
    }

    #[test]
    fn an_animation_gives_its_first_picture_alone() {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, 1, 1);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[7]).unwrap();
        writer.write_image_data(&[9]).unwrap();
        writer.finish().unwrap();
        assert!(chunks(&out).iter().any(|name| name == "acTL"));
        let anew = png_from_guest(&out).unwrap();
        assert_eq!(chunks(&anew), ["IHDR", "IDAT", "IEND"]);
        assert_eq!(decoded(&anew).2, [7]);
    }

    #[test]
    fn what_is_no_whole_png_or_too_large_is_refused_before_its_pixels_are_held() {
        let good = png_of(2, 2, png::ColorType::Grayscale, png::BitDepth::Eight, &[1, 2, 3, 4], |_| {});
        assert!(png_from_guest(&good).is_some());
        assert!(png_from_guest(&good[..good.len() - 13]).is_none(), "the end is missing");
        assert!(png_from_guest(&good[..30]).is_none());
        assert!(png_from_guest(b"\x89PNG\r\n\x1a\n").is_none());
        assert!(png_from_guest(b"GIF89a").is_none());
        let mut flipped = good.clone();
        let middle = flipped.len() - 16;
        flipped[middle] ^= 0xff;
        assert!(png_from_guest(&flipped).is_none(), "a checksum is wrong");
        // A header that names 8000 x 4001 pixels and holds none: refused by the count.
        let mut huge = good.clone();
        huge[16..20].copy_from_slice(&8000u32.to_be_bytes());
        huge[20..24].copy_from_slice(&4001u32.to_be_bytes());
        assert!(png_from_guest(&huge).is_none());
    }
}
