//! A Windows guest's HDR desktop, read down to SDR for a screenshot.
//!
//! The picture is 10-bit BT.2020 with the PQ transfer (SMPTE ST 2084), where each number stands for
//! a brightness in nits. The guest draws its SDR desktop at its own SDR white, so that white becomes
//! the picture's white: an SDR desktop comes out as it looks with HDR off, and what is brighter than
//! SDR white is cut off there. Boxes of pixels are averaged in linear light.

use crate::encode::linear_to_srgb8;
use std::ops::Range;

/// The SDR white taken for a frame that came without one, as the library's thumbnail takes it.
const DEFAULT_SDR_WHITE_NITS: u32 = 240;
/// A guest's number outside these is not believed.
const SDR_WHITE_RANGE: (u32, u32) = (80, 1000);
const CODES: usize = 1 << 10;
/// BT.2020 to BT.709 primaries in linear light (ITU-R BT.2087).
const TO_BT709: [[f32; 3]; 3] = [
    [1.660_491, -0.587_641, -0.072_850],
    [-0.124_550, 1.132_9, -0.008_349],
    [-0.018_151, -0.100_579, 1.118_73],
];

/// Tight sRGB of `dst_w` by `dst_h` from `XB30` rows: red in the low ten bits, then green, then blue.
/// `sdr_white_nits` is 0 if the guest's is not known.
pub(crate) fn scaled_rgb(
    pixels: &[u8],
    (src_w, src_h): (u32, u32),
    stride: usize,
    sdr_white_nits: u32,
    (dst_w, dst_h): (u32, u32),
) -> Vec<u8> {
    let light = light_of_codes(sdr_white_nits);
    let mut out = Vec::with_capacity(dst_w as usize * dst_h as usize * 3);
    for dy in 0..dst_h {
        let rows = span(dy, src_h, dst_h);
        for dx in 0..dst_w {
            let (mut sum, mut count) = ([0.0f32; 3], 0u32);
            for sy in rows.clone() {
                let row = &pixels[sy * stride..];
                for sx in span(dx, src_w, dst_w) {
                    let at = sx * 4;
                    let px = u32::from_le_bytes([row[at], row[at + 1], row[at + 2], row[at + 3]]);
                    for (channel, sum) in sum.iter_mut().enumerate() {
                        *sum += light[(px >> (10 * channel)) as usize % CODES];
                    }
                    count += 1;
                }
            }
            let each = 1.0 / count.max(1) as f32;
            for row in TO_BT709 {
                out.push(linear_to_srgb8((row[0] * sum[0] + row[1] * sum[1] + row[2] * sum[2]) * each));
            }
        }
    }
    out
}

/// The source pixels along one axis that fall in output pixel `at`: at least one.
fn span(at: u32, src: u32, dst: u32) -> Range<usize> {
    let start = (u64::from(at) * u64::from(src) / u64::from(dst)) as usize;
    let end = ((u64::from(at) + 1) * u64::from(src)).div_ceil(u64::from(dst)) as usize;
    start..end.max(start + 1).min(src as usize)
}

/// The light each 10-bit PQ code stands for, where 1.0 is the guest's SDR white.
fn light_of_codes(sdr_white_nits: u32) -> [f32; CODES] {
    const M1: f64 = 2610.0 / 16384.0;
    const M2: f64 = 2523.0 / 4096.0 * 128.0;
    const C1: f64 = 3424.0 / 4096.0;
    const C2: f64 = 2413.0 / 4096.0 * 32.0;
    const C3: f64 = 2392.0 / 4096.0 * 32.0;
    let known = if sdr_white_nits == 0 { DEFAULT_SDR_WHITE_NITS } else { sdr_white_nits };
    let white = f64::from(known.clamp(SDR_WHITE_RANGE.0, SDR_WHITE_RANGE.1));
    std::array::from_fn(|code| {
        let power = (code as f64 / (CODES - 1) as f64).powf(1.0 / M2);
        let nits = ((power - C1).max(0.0) / (C2 - C3 * power)).powf(1.0 / M1) * 10_000.0;
        (nits / white) as f32
    })
}

#[cfg(test)]
mod tests {
    use crate::encode::{EncodeOptions, FrameView, PixelFormat, encode_screenshot};

    /// The 10-bit PQ code of a brightness, by the transfer's other direction.
    fn pq_code(nits: f64) -> u32 {
        let power = (nits / 10_000.0).powf(2610.0 / 16384.0);
        let signal = ((0.8359375 + 18.8515625 * power) / (1.0 + 18.6875 * power)).powf(78.84375);
        (signal * 1023.0).round() as u32
    }

    fn xb30(red: u32, green: u32, blue: u32) -> [u8; 4] {
        (red | green << 10 | blue << 20 | 3 << 30).to_le_bytes()
    }

    /// An sRGB colour as Windows puts it on an HDR desktop whose SDR white is `white` nits.
    fn on_hdr_desktop(srgb: [u8; 3], white: f64) -> [u8; 4] {
        let linear = srgb.map(|c| {
            let c = f64::from(c) / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        });
        let to_bt2020 = [[0.6274, 0.3293, 0.0433], [0.0691, 0.9195, 0.0114], [0.0164, 0.0880, 0.8956]];
        let [r, g, b] = to_bt2020
            .map(|row| pq_code((row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2]) * white));
        xb30(r, g, b)
    }

    fn shot(pixels: &[u8], width: u32, sdr_white_nits: u32, max_width: Option<u32>) -> Vec<u8> {
        let format = PixelFormat::Xbgr2101010Pq { sdr_white_nits };
        let img = encode_screenshot(
            FrameView { pixels, width, height: 1, stride: pixels.len(), format },
            EncodeOptions { format: "png", quality: 80, max_width },
        )
        .unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(&img.bytes)).read_info().unwrap();
        let mut rgb = vec![0u8; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut rgb).unwrap();
        rgb
    }

    #[test]
    fn an_hdr_desktop_comes_out_in_the_colours_it_has_with_hdr_off() {
        let colours =
            [[255, 255, 255], [0, 0, 0], [128, 128, 128], [255, 0, 0], [0, 120, 215], [16, 124, 16]];
        for white in [240, 203] {
            let pixels: Vec<u8> = colours.iter().flat_map(|c| on_hdr_desktop(*c, f64::from(white))).collect();
            let rgb = shot(&pixels, colours.len() as u32, white, None);
            for (got, want) in rgb.as_chunks::<3>().0.iter().zip(colours) {
                let off = (0..3).map(|i| got[i].abs_diff(want[i])).max().unwrap();
                assert!(off <= 2, "{want:?} at {white} nits came out as {got:?}");
            }
        }
    }

    #[test]
    fn pq_codes_are_read_as_light_and_not_as_they_are() {
        // ST 2084's own points: code 520 is 100 nits, code 1023 is 10000, code 0 is none.
        let pixels = [xb30(520, 520, 520), xb30(1023, 1023, 1023), xb30(0, 0, 0)].concat();
        assert_eq!(shot(&pixels, 3, 100, None), [255, 255, 255, 255, 255, 255, 0, 0, 0]);
        // A white the guest did not give is taken to be 240 nits: 100 nits is then a mid grey.
        let grey = shot(&pixels[..4], 1, 0, None);
        assert_eq!(grey, shot(&pixels[..4], 1, super::DEFAULT_SDR_WHITE_NITS, None));
        assert!((165..=175).contains(&grey[0]), "100 of 240 nits came out as {grey:?}");
    }

    #[test]
    fn a_smaller_picture_averages_light() {
        let pixels = [on_hdr_desktop([255; 3], 240.0), on_hdr_desktop([0; 3], 240.0)].concat();
        let rgb = shot(&pixels, 2, 240, Some(1));
        assert!(rgb.iter().all(|c| (186..=190).contains(c)), "half of white came out as {rgb:?}");
    }
}
