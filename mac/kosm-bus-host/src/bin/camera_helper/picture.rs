// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Makes the picture that the guest's camera has out of one of the PC's camera, whatever size that has.

use kosm_bus_host::camera::{HEIGHT, PICTURE_BYTES, WIDTH};

/// No camera has more points than this each way, and nothing that is worked out from them can overflow.
const LONGEST_SIDE: usize = 16_384;
/// A black point's brightness, and the colour of all grey ones.
const BLACK: [u8; 4] = [16, 128, 16, 128];

/// How the bytes of a picture are laid out. Every camera that gives pictures as they are has one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Two points in four bytes: brightness, blue, brightness, red.
    Yuy2,
    /// The brightness of all points, and then the colours of each four.
    Nv12,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub layout: Layout,
    pub width: usize,
    pub height: usize,
    /// From one line to the next, in bytes.
    pub stride: usize,
}

impl Format {
    /// Nothing for one that no picture can have.
    pub fn new(layout: Layout, width: usize, height: usize, stride: Option<usize>) -> Option<Self> {
        let line = if layout == Layout::Yuy2 { width * 2 } else { width };
        let stride = stride.unwrap_or(line);
        let is_side = |side: usize| (2..=LONGEST_SIDE).contains(&side) && side.is_multiple_of(2);
        let is_one = is_side(width) && is_side(height) && (line..=4 * LONGEST_SIDE).contains(&stride);
        is_one.then_some(Self { layout, width, height, stride })
    }

    fn bytes(&self) -> usize {
        match self.layout {
            Layout::Yuy2 => self.stride * self.height,
            Layout::Nv12 => self.stride * self.height / 2 * 3,
        }
    }
}

/// The whole of `picture`, as large as it fits, with black beside it or above and below. Nothing if it's shorter than
/// its format says.
pub fn for_guest(format: &Format, picture: &[u8]) -> Option<Vec<u8>> {
    let picture = picture.get(..format.bytes())?;
    let Format { layout, width, height, stride } = *format;
    // The side that fills the guest's picture, and the other one in the same measure.
    let (wide, high) = if width * HEIGHT >= height * WIDTH {
        (WIDTH, (height * WIDTH / width).max(1))
    } else {
        ((width * HEIGHT / height).max(2) & !1, HEIGHT)
    };
    let (left, top) = (((WIDTH - wide) / 2) & !1, (HEIGHT - high) / 2);
    let mut made = BLACK.repeat(PICTURE_BYTES / 4);
    let columns: Vec<[usize; 2]> =
        (0..wide / 2).map(|pair| [2 * pair, 2 * pair + 1].map(|x| x * width / wide)).collect();
    for y in 0..high {
        let from = y * height / high;
        let line = &picture[from * stride..][..stride];
        let to = &mut made[((top + y) * WIDTH + left) * 2..][..wide * 2];
        let pairs = to.as_chunks_mut::<4>().0.iter_mut().zip(&columns);
        match layout {
            Layout::Yuy2 => {
                for (to, &[first, second]) in pairs {
                    let colours = first / 2 * 4;
                    *to = [line[first * 2], line[colours + 1], line[second * 2], line[colours + 3]];
                }
            }
            Layout::Nv12 => {
                let colours = &picture[(height + from / 2) * stride..][..stride];
                for (to, &[first, second]) in pairs {
                    let at = first & !1;
                    *to = [line[first], colours[at], line[second], colours[at + 1]];
                }
            }
        }
    }
    Some(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(layout: Layout, width: usize, height: usize, stride: Option<usize>) -> Format {
        Format::new(layout, width, height, stride).unwrap()
    }

    /// The point at `x` and `y`: its brightness, and the colours of its pair.
    fn point(picture: &[u8], x: usize, y: usize) -> [u8; 3] {
        let pair = &picture[(y * WIDTH + x / 2 * 2) * 2..][..4];
        [pair[x % 2 * 2], pair[1], pair[3]]
    }

    #[test]
    fn a_picture_of_the_guests_size_stays_as_it_is() {
        let picture: Vec<u8> = (0..PICTURE_BYTES).map(|n| (n * 7 / 5) as u8).collect();
        let same = format(Layout::Yuy2, WIDTH, HEIGHT, None);
        assert!(for_guest(&same, &picture).unwrap() == picture);
        // With room after each line, which isn't part of the picture.
        let padded: Vec<u8> =
            picture.chunks(WIDTH * 2).flat_map(|line| line.iter().copied().chain([0xee; 64])).collect();
        let padded_format = format(Layout::Yuy2, WIDTH, HEIGHT, Some(WIDTH * 2 + 64));
        assert!(for_guest(&padded_format, &padded).unwrap() == picture);
    }

    #[test]
    fn a_wide_picture_has_black_above_and_below_and_a_high_one_at_its_sides() {
        for layout in [Layout::Yuy2, Layout::Nv12] {
            for (width, height, black, seen) in [
                (1280, 720, [(0, 0), (639, 59), (0, 420), (639, 479)], [(0, 60), (639, 419)]),
                (1920, 1080, [(0, 0), (639, 59), (0, 420), (639, 479)], [(0, 60), (639, 419)]),
                (480, 640, [(0, 0), (139, 479), (500, 0), (639, 479)], [(140, 0), (499, 479)]),
            ] {
                let format = format(layout, width, height, None);
                let picture = match layout {
                    Layout::Yuy2 => [200, 90, 200, 160].repeat(width * height / 2),
                    Layout::Nv12 => {
                        [vec![200; width * height], [90, 160].repeat(width * height / 4)].concat()
                    }
                };
                let made = for_guest(&format, &picture).unwrap();
                assert_eq!(made.len(), PICTURE_BYTES);
                let _ =
                    black.map(|(x, y)| assert_eq!(point(&made, x, y), [16, 128, 128], "{format:?} {x} {y}"));
                let _ =
                    seen.map(|(x, y)| assert_eq!(point(&made, x, y), [200, 90, 160], "{format:?} {x} {y}"));
            }
        }
    }

    #[test]
    fn both_layouts_of_one_picture_come_out_the_same() {
        let (width, height) = (1280, 960);
        let bright = |x: usize, y: usize| (x / 5 + y / 3) as u8;
        let colours = |x: usize, y: usize| [(x / 64) as u8 * 9, (y / 64) as u8 * 11];
        let (mut packed, mut first, mut second) = (Vec::new(), Vec::new(), Vec::new());
        for y in 0..height {
            for x in (0..width).step_by(2) {
                let [blue, red] = colours(x, y);
                packed.extend([bright(x, y), blue, bright(x + 1, y), red]);
                first.extend([bright(x, y), bright(x + 1, y)]);
                if y % 2 == 0 {
                    second.extend([blue, red]);
                }
            }
        }
        let of = |layout, picture: &[u8]| for_guest(&format(layout, width, height, None), picture).unwrap();
        let made = of(Layout::Yuy2, &packed);
        assert!(made == of(Layout::Nv12, &[first, second].concat()));
        assert_eq!(point(&made, 100, 100)[0], bright(200, 200));
    }

    #[test]
    fn the_smallest_and_the_oddest_sizes_stay_inside_of_their_pictures() {
        for layout in [Layout::Yuy2, Layout::Nv12] {
            for (width, height) in [(2, 2), (2, 1080), (LONGEST_SIDE, 2), (160, 120), (642, 482)] {
                let format = format(layout, width, height, None);
                let picture = vec![1; format.bytes()];
                assert_eq!(for_guest(&format, &picture).unwrap().len(), PICTURE_BYTES);
                assert_eq!(for_guest(&format, &picture[1..]), None, "one byte is missing");
            }
        }
        for (width, height, stride) in [
            (0, 480, None),
            (640, 0, None),
            (641, 480, None),
            (640, LONGEST_SIDE + 2, None),
            (640, 480, Some(1278)),
            (640, 480, Some(usize::MAX)),
        ] {
            assert_eq!(Format::new(Layout::Yuy2, width, height, stride), None);
        }
    }
}
