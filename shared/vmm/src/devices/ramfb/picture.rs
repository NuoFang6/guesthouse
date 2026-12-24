// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One picture of the guest's screen as a file, for whoever follows a machine without a window. It is copied
//! out of the guest's RAM by the processor, so it needs no graphics card, and only when somebody asks.

use std::io::{self, Write};

use super::{DRM_FORMAT_ABGR8888, DRM_FORMAT_XBGR8888, RamFb};

/// The rows from the top down, without gaps. Each pixel is blue, green, red and a byte that says nothing.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RamFb {
    /// What the guest shows now, or `None` if it shows nothing. It may be drawing meanwhile.
    pub fn picture(&self) -> Option<Picture> {
        let (mem, fb) = self.shown()?;
        let cfg = fb.to_config();
        let row = cfg.width as usize * 4;
        let mut pixels = vec![0; row * cfg.height as usize];
        for (y, line) in pixels.chunks_exact_mut(row).enumerate() {
            mem.read_bytes(cfg.addr + y as u64 * u64::from(cfg.stride), line)?;
        }
        if matches!(cfg.fourcc, DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888) {
            pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel.swap(0, 2));
        }
        Some(Picture { width: cfg.width, height: cfg.height, pixels })
    }
}

impl Picture {
    /// As a BMP file of 32 bits a pixel, the kind that every program on Windows opens.
    pub fn write_bmp(&self, out: &mut impl Write) -> io::Result<()> {
        const HEADERS: u32 = 14 + 40;
        let size = self.pixels.len() as u32;
        out.write_all(b"BM")?;
        for number in [HEADERS + size, 0, HEADERS] {
            out.write_all(&number.to_le_bytes())?;
        }
        // A negative height has the first row at the top. Then one plane of 32 bits, not compressed.
        for number in [40, self.width, self.height.wrapping_neg(), 32 << 16 | 1, 0, size, 0, 0, 0, 0] {
            out.write_all(&number.to_le_bytes())?;
        }
        out.write_all(&self.pixels)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::{RamFbConfig, RamFbFrameSink};
    use super::*;
    use crate::devices::fw_cfg::FwCfg;
    use crate::layout::RAM_BASE;
    use crate::mem::GuestMemory;

    struct Nobody;

    impl RamFbFrameSink for Nobody {
        fn publish_frame(&self, _: u32, _: u32, _: u32, _: u32, _: &[u8]) {
            panic!("nobody looks");
        }
    }

    #[test]
    fn a_picture_has_the_guests_rows_without_gaps_in_one_order_of_colours() {
        const AT: u64 = RAM_BASE + 0x1_0000;
        let mem = Arc::new(GuestMemory::new(1 << 20).unwrap());
        let ramfb = RamFb::install(&FwCfg::new(1, Arc::clone(&mem)), Arc::clone(&mem), Arc::new(Nobody));
        assert!(ramfb.picture().is_none());
        // Two rows of two pixels, and four bytes behind each that aren't part of it.
        let rows = [1, 2, 3, 0, 4, 5, 6, 0, 99, 99, 99, 99, 7, 8, 9, 0, 10, 11, 12, 0, 99, 99, 99, 99];
        mem.write_bytes(AT, &rows).unwrap();
        for (fourcc, expected) in [
            (*b"XR24", [1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0]),
            (*b"XB24", [3, 2, 1, 0, 6, 5, 4, 0, 9, 8, 7, 0, 12, 11, 10, 0]),
        ] {
            let fourcc = u32::from_le_bytes(fourcc);
            let cfg = RamFbConfig { addr: AT, fourcc, flags: 0, width: 2, height: 2, stride: 12 };
            ramfb.apply_wire_config(&cfg.encode());
            let picture = ramfb.picture().unwrap();
            assert_eq!((picture.width, picture.height, &picture.pixels[..]), (2, 2, &expected[..]));
        }
    }

    #[test]
    fn a_picture_is_a_bmp_file_from_the_top_down() {
        let picture = Picture { width: 1, height: 2, pixels: vec![1, 2, 3, 0, 4, 5, 6, 0] };
        let mut file = Vec::new();
        picture.write_bmp(&mut file).unwrap();
        let number = |at: usize| i32::from_le_bytes(file[at..at + 4].try_into().unwrap());
        assert_eq!((&file[..2], number(2), number(10)), (&b"BM"[..], 62, 54));
        assert_eq!((number(14), number(18), number(22)), (40, 1, -2));
        assert_eq!((number(26), number(30), number(34)), (32 << 16 | 1, 0, 8));
        assert_eq!(file[54..], picture.pixels);
    }
}
