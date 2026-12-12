//! On-demand screenshot downscaling and PNG/JPEG encoding for headless MCP screen handlers.

use crate::hdr10;
use base64::Engine;
use jpeg_encoder::{ColorType as JpegColor, Encoder as JpegEncoder};
use png::{BitDepth, ColorType as PngColor, Encoder as PngEncoder};

/// Pixel layout of a captured frame buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 8-bit BGRA (DXGI `B8G8R8A8_UNORM`, Linux `AR24`, macOS `BGRA`).
    Bgra8,
    /// 8-bit BGRX (DXGI `B8G8R8X8_UNORM`, Linux `XR24`, alpha ignored).
    Bgrx8,
    /// 8-bit RGBA (DXGI `R8G8B8A8_UNORM`, Linux `AB24`, PPM/PNG RGB expanded).
    Rgba8,
    /// 16-bit half-float scRGB (`DXGI_FORMAT_R16G16B16A16_FLOAT`, macOS `'RGhA'`).
    Rgba16F,
    /// 10-bit BT.2020 with the PQ transfer, red in the low bits (Linux `XB30`), as the HDR desktop of
    /// a Windows guest is. `sdr_white_nits` is how bright the guest draws SDR white, or 0 if that is
    /// not known. That white becomes the picture's.
    Xbgr2101010Pq { sdr_white_nits: u32 },
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Bgra8 | Self::Bgrx8 | Self::Rgba8 | Self::Xbgr2101010Pq { .. } => 4,
            Self::Rgba16F => 8,
        }
    }
}

/// Encoded screenshot ready to send over JSON-RPC or write to `out_path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub base64: String,
    pub format: String,
    pub width: u32,
    pub height: u32,
}

/// Borrowed frame buffer passed to [`encode_screenshot`].
#[derive(Debug, Clone, Copy)]
pub struct FrameView<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: PixelFormat,
}

/// Output format, JPEG quality, and optional max width for [`encode_screenshot`].
#[derive(Debug, Clone, Copy)]
pub struct EncodeOptions<'a> {
    pub format: &'a str,
    pub quality: u8,
    pub max_width: Option<u32>,
}

/// Converts `frame` to tight RGB (3 bytes/px), optionally downscaling to `max_width`,
/// and encodes as PNG or JPEG. `"webp"` falls back cleanly to `"png"` (which `format` reflects).
pub fn encode_screenshot(frame: FrameView<'_>, opts: EncodeOptions<'_>) -> Result<EncodedImage, String> {
    let FrameView { pixels, width, height, stride, format: fmt } = frame;
    if width == 0 || height == 0 {
        return Err("cannot encode a 0x0 frame".into());
    }
    let min_stride = (width as usize)
        .checked_mul(fmt.bytes_per_pixel())
        .ok_or_else(|| "frame dimensions overflow".to_owned())?;
    if stride < min_stride {
        return Err(format!("stride {stride} smaller than row size {min_stride}"));
    }
    let needed = stride
        .checked_mul(height as usize - 1)
        .and_then(|s| s.checked_add(min_stride))
        .ok_or_else(|| "buffer size overflow".to_owned())?;
    if pixels.len() < needed {
        return Err(format!("frame buffer too small: got {}, need {needed}", pixels.len()));
    }

    let (out_w, out_h) = target_dimensions(width, height, opts.max_width);
    let rgb = extract_and_scale_rgb(pixels, width, height, stride, fmt, out_w, out_h);

    let use_jpeg = opts.format.eq_ignore_ascii_case("jpeg") || opts.format.eq_ignore_ascii_case("jpg");
    let (bytes, out_fmt) = if use_jpeg {
        (encode_jpeg(&rgb, out_w, out_h, opts.quality.clamp(1, 100))?, "jpeg".to_owned())
    } else {
        (encode_png(&rgb, out_w, out_h)?, "png".to_owned())
    };
    let base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(EncodedImage { bytes, base64, format: out_fmt, width: out_w, height: out_h })
}

/// Encodes already-encoded PNG bytes (e.g. QMP screendump) into `EncodedImage`, re-encoding if
/// downscaling or JPEG output is requested.
pub fn transcode_png(
    png_bytes: &[u8],
    req_format: &str,
    quality: u8,
    max_width: Option<u32>,
) -> Result<EncodedImage, String> {
    let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    let mut reader = decoder.read_info().map_err(|e| format!("decode png: {e}"))?;
    let buf_size = reader.output_buffer_size().ok_or("decode png: the picture is too large for memory")?;
    let mut buf = vec![0u8; buf_size];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("read png frame: {e}"))?;
    let width = info.width;
    let height = info.height;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        PngColor::Rgba => raw.to_vec(),
        PngColor::Rgb => {
            let mut out = Vec::with_capacity((width * height * 4) as usize);
            for px in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        other => return Err(format!("unsupported png color type: {other:?}")),
    };
    encode_screenshot(
        FrameView { pixels: &rgba, width, height, stride: width as usize * 4, format: PixelFormat::Rgba8 },
        EncodeOptions { format: req_format, quality, max_width },
    )
}

fn target_dimensions(width: u32, height: u32, max_width: Option<u32>) -> (u32, u32) {
    match max_width.filter(|&mw| mw > 0 && mw < width) {
        Some(mw) => {
            let scaled_h = ((height as u64 * mw as u64) / width as u64).max(1) as u32;
            (mw, scaled_h)
        }
        None => (width, height),
    }
}

fn extract_and_scale_rgb(
    pixels: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    fmt: PixelFormat,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    if fmt == PixelFormat::Rgba16F {
        return extract_and_scale_hdr(pixels, src_w, src_h, stride, dst_w, dst_h);
    }
    if let PixelFormat::Xbgr2101010Pq { sdr_white_nits } = fmt {
        return hdr10::scaled_rgb(pixels, (src_w, src_h), stride, sdr_white_nits, (dst_w, dst_h));
    }
    let mut out = Vec::with_capacity(dst_w as usize * dst_h as usize * 3);
    let bpp = fmt.bytes_per_pixel();
    for dy in 0..dst_h {
        let sy0 = ((dy as u64 * src_h as u64) / dst_h as u64) as usize;
        let sy1 = ((((dy as u64 + 1) * src_h as u64).div_ceil(dst_h as u64)) as usize)
            .max(sy0 + 1)
            .min(src_h as usize);
        for dx in 0..dst_w {
            let sx0 = ((dx as u64 * src_w as u64) / dst_w as u64) as usize;
            let sx1 = ((((dx as u64 + 1) * src_w as u64).div_ceil(dst_w as u64)) as usize)
                .max(sx0 + 1)
                .min(src_w as usize);
            let (mut r_sum, mut g_sum, mut b_sum, mut count) = (0u32, 0u32, 0u32, 0u32);
            for sy in sy0..sy1 {
                let row = &pixels[sy * stride..];
                for sx in sx0..sx1 {
                    let px = &row[sx * bpp..sx * bpp + bpp];
                    let [r, g, b] = sample_8bit_rgb(px, fmt);
                    r_sum += r as u32;
                    g_sum += g as u32;
                    b_sum += b as u32;
                    count += 1;
                }
            }
            let c = count.max(1);
            out.push((r_sum / c) as u8);
            out.push((g_sum / c) as u8);
            out.push((b_sum / c) as u8);
        }
    }
    out
}

fn extract_and_scale_hdr(
    pixels: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let total = dst_w as usize * dst_h as usize;
    let mut linear = Vec::with_capacity(total);
    let mut peak_samples = Vec::new();
    let sample_step = (total / 16_384).max(1);

    for dy in 0..dst_h {
        let sy0 = ((dy as u64 * src_h as u64) / dst_h as u64) as usize;
        let sy1 = ((((dy as u64 + 1) * src_h as u64).div_ceil(dst_h as u64)) as usize)
            .max(sy0 + 1)
            .min(src_h as usize);
        for dx in 0..dst_w {
            let sx0 = ((dx as u64 * src_w as u64) / dst_w as u64) as usize;
            let sx1 = ((((dx as u64 + 1) * src_w as u64).div_ceil(dst_w as u64)) as usize)
                .max(sx0 + 1)
                .min(src_w as usize);
            let (mut r_sum, mut g_sum, mut b_sum, mut count) = (0.0f32, 0.0f32, 0.0f32, 0u32);
            for sy in sy0..sy1 {
                let row = &pixels[sy * stride..];
                for sx in sx0..sx1 {
                    let px = &row[sx * 8..sx * 8 + 8];
                    let r = f16_to_f32(u16::from_le_bytes([px[0], px[1]]));
                    let g = f16_to_f32(u16::from_le_bytes([px[2], px[3]]));
                    let b = f16_to_f32(u16::from_le_bytes([px[4], px[5]]));
                    r_sum += if r.is_finite() { r.max(0.0) } else { 0.0 };
                    g_sum += if g.is_finite() { g.max(0.0) } else { 0.0 };
                    b_sum += if b.is_finite() { b.max(0.0) } else { 0.0 };
                    count += 1;
                }
            }
            let inv = 1.0 / (count.max(1) as f32);
            let rgb = [r_sum * inv, g_sum * inv, b_sum * inv];
            let idx = linear.len();
            if idx % sample_step == 0 {
                peak_samples.push(rgb[0].max(rgb[1]).max(rgb[2]));
            }
            linear.push(rgb);
        }
    }

    let white = if peak_samples.is_empty() {
        1.0
    } else {
        peak_samples.sort_by(f32::total_cmp);
        let p99_idx = ((peak_samples.len() - 1) * 99) / 100;
        let p99 = peak_samples[p99_idx];
        if p99 > 1.05 { p99.clamp(1.0, 12.0) } else { 1.0 }
    };

    let mut out = Vec::with_capacity(total * 3);
    for [r, g, b] in linear {
        out.push(linear_to_srgb8(r / white));
        out.push(linear_to_srgb8(g / white));
        out.push(linear_to_srgb8(b / white));
    }
    out
}

#[inline]
fn sample_8bit_rgb(px: &[u8], fmt: PixelFormat) -> [u8; 3] {
    match fmt {
        PixelFormat::Bgra8 | PixelFormat::Bgrx8 => [px[2], px[1], px[0]],
        PixelFormat::Rgba8 | PixelFormat::Rgba16F | PixelFormat::Xbgr2101010Pq { .. } => {
            [px[0], px[1], px[2]]
        }
    }
}

/// Converts normalized linear RGB component (`0.0..=1.0`) to 8-bit sRGB.
#[inline]
pub(crate) fn linear_to_srgb8(lin: f32) -> u8 {
    let clamped = lin.clamp(0.0, 1.0);
    let srgb = if clamped <= 0.003_130_8 { clamped * 12.92 } else { 1.055 * clamped.powf(1.0 / 2.4) - 0.055 };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) & 1) as u32;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let frac = (bits & 0x3ff) as u32;
    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign << 31
        } else {
            // Subnormal half-float
            let mut e = 127 - 14;
            let mut f = frac;
            while (f & 0x400) == 0 {
                f <<= 1;
                e -= 1;
            }
            (sign << 31) | (e << 23) | ((f & 0x3ff) << 13)
        }
    } else if exp == 31 {
        (sign << 31) | (0xff << 23) | (frac << 13)
    } else {
        (sign << 31) | ((exp + 127 - 15) << 23) | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

fn encode_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = PngEncoder::new(&mut out, width, height);
        enc.set_color(PngColor::Rgb);
        enc.set_depth(BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| format!("png header: {e}"))?;
        writer.write_image_data(rgb).map_err(|e| format!("png write: {e}"))?;
    }
    Ok(out)
}

fn encode_jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, String> {
    let width_u16 = u16::try_from(width).map_err(|_| "image too wide for jpeg".to_owned())?;
    let height_u16 = u16::try_from(height).map_err(|_| "image too tall for jpeg".to_owned())?;
    let mut out = Vec::new();
    JpegEncoder::new(&mut out, quality)
        .encode(rgb, width_u16, height_u16, JpegColor::Rgb)
        .map_err(|e| format!("jpeg encode: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_bgra8_png_and_jpeg_and_downscales() {
        // 4x2 solid red in BGRA: [B=0, G=0, R=255, A=255]
        let mut buf = Vec::new();
        for _ in 0..8 {
            buf.extend_from_slice(&[0, 0, 255, 255]);
        }
        let png_img = encode_screenshot(
            FrameView { pixels: &buf, width: 4, height: 2, stride: 16, format: PixelFormat::Bgra8 },
            EncodeOptions { format: "png", quality: 80, max_width: Some(2) },
        )
        .unwrap();
        assert_eq!((png_img.width, png_img.height), (2, 1));
        assert_eq!(png_img.format, "png");
        assert!(png_img.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let jpg_img = encode_screenshot(
            FrameView { pixels: &buf, width: 4, height: 2, stride: 16, format: PixelFormat::Bgra8 },
            EncodeOptions { format: "jpeg", quality: 85, max_width: None },
        )
        .unwrap();
        assert_eq!((jpg_img.width, jpg_img.height), (4, 2));
        assert_eq!(jpg_img.format, "jpeg");
        assert!(jpg_img.bytes.starts_with(&[0xff, 0xd8, 0xff]));
    }

    #[test]
    fn encodes_rgba16f_scrgb_to_valid_png() {
        // 1x1 white: 1.0 in f16 = 0x3c00
        let one = 0x3c00u16.to_le_bytes();
        let zero = 0x0000u16.to_le_bytes();
        let px = [one[0], one[1], zero[0], zero[1], zero[0], zero[1], one[0], one[1]];
        let img = encode_screenshot(
            FrameView { pixels: &px, width: 1, height: 1, stride: 8, format: PixelFormat::Rgba16F },
            EncodeOptions { format: "png", quality: 80, max_width: None },
        )
        .unwrap();
        assert_eq!((img.width, img.height), (1, 1));
        let transcoded = transcode_png(&img.bytes, "jpeg", 90, None).unwrap();
        assert_eq!(transcoded.format, "jpeg");
    }

    #[test]
    fn hdr_scrgb_white_above_one_normalizes_without_clipping() {
        // Windows HDR SDR white at 240 nits -> 3.0 in scRGB (0x4200), mid-tone 1.5 (0x3e00).
        let white = 0x4200u16.to_le_bytes();
        let mid = 0x3e00u16.to_le_bytes();
        let zero = 0x0000u16.to_le_bytes();
        let mut px = Vec::new();
        for i in 0..200 {
            let c = if i % 2 == 0 { mid } else { white };
            px.extend_from_slice(&[c[0], c[1], c[0], c[1], zero[0], zero[1], white[0], white[1]]);
        }
        let img = encode_screenshot(
            FrameView { pixels: &px, width: 200, height: 1, stride: 1600, format: PixelFormat::Rgba16F },
            EncodeOptions { format: "png", quality: 85, max_width: None },
        )
        .unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&img.bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut decoded = vec![0u8; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut decoded).unwrap();
        let mid_r = decoded[0];
        let white_r = decoded[3];
        assert!(mid_r < 210 && mid_r > 150, "expected mid-tone around 187, got {mid_r}");
        assert_eq!(white_r, 255);
    }
}
