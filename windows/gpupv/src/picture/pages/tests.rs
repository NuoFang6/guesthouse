//! What a surface in the guest's pages has to be, and where a picture lands in them.

use std::sync::Arc;

use super::super::Surface;
use super::super::standin::*;
use super::*;
use crate::Vendor;

const SIZE: Size = (300, 40);

fn target_of(guest: &Guest, surface: Surface, size: Size) -> Result<Target, String> {
    Target::new(&*guest.device, &Held::new(surface, Arc::new(())), size)
}

fn with_pages(change: impl FnOnce(&mut Vec<u64>)) -> Surface {
    let surface = staging(Vendor::Amd, SIZE);
    let Backing::Guest { pages } = &surface.backing else { unreachable!() };
    let mut pages = pages.to_vec();
    change(&mut pages);
    Surface { backing: Backing::Guest { pages: pages.into() }, ..surface }
}

fn all_of(view: &View) -> Vec<u8> {
    let mut all = vec![0; MEMORY as usize];
    // SAFETY: the view is as long as the guest's memory, and so are the bytes.
    unsafe { copy_nonoverlapping(view.at(0, all.len()).unwrap(), all.as_mut_ptr(), all.len()) };
    all
}

#[test]
fn a_surface_that_does_not_fit_its_pages_is_refused() {
    let guest = Guest::new();
    let good = staging(Vendor::Amd, SIZE);
    let target = target_of(&guest, good.clone(), SIZE).unwrap();
    assert_eq!((target.size, target.pitch, target.pages.len()), (SIZE, 1280, 13));
    let why = |surface, size| target_of(&guest, surface, size).unwrap_err();
    // Not all of its pages were named, and one is past the end of the guest's memory, or only its end is.
    assert_eq!(why(with_pages(|pages| pages.truncate(12)), SIZE), "12 pages of 13");
    assert_eq!(why(with_pages(|pages| pages.clear()), SIZE), "0 pages of 13");
    for page in [MEMORY, MEMORY - 1, u64::MAX, u64::MAX - 0xFFF] {
        let surface = with_pages(|pages| pages[5] = page);
        assert_eq!(why(surface, SIZE), "one of its pages isn't the guest's memory", "{page:#x}");
    }
    // The guest says how long it is, and its data how large.
    assert!(why(Surface { bytes: 1280 * 40 - 1, ..good.clone() }, SIZE).contains("too many"));
    assert!(why(good.clone(), (SIZE.0, SIZE.1 + 1)).contains("too many"));
    assert!(why(Surface { bytes: u64::MAX, ..good.clone() }, (300, u32::MAX)).contains("too many"));
    assert!(why(good.clone(), (321, SIZE.1)).contains("don't fit in rows of 1280"));
    assert!(why(Surface { backing: primary(Vendor::Amd, 1, SIZE).backing, ..good }, SIZE).contains("card"));
}

#[test]
fn a_part_lands_where_it_belongs_and_nowhere_else() {
    let guest = Guest::new();
    let target = target_of(&guest, staging(Vendor::Amd, SIZE), SIZE).unwrap();
    let view = View::of(guest.device.guest_memory().unwrap()).unwrap();
    assert_eq!(view.bytes, MEMORY);
    assert!(view.at(MEMORY - 1, 1).is_some() && view.at(MEMORY - 1, 2).is_none());
    assert!(view.at(u64::MAX, 2).is_none());
    // Rows of 100 pixels with 28 more bytes behind each, to row 7 and pixel 199 up to the last one but one.
    let part = Rectangle { left: 50, top: 3, right: 150, bottom: 33 };
    let rows: Vec<u8> = (0..30 * 428u32).map(|at| (at % 251) as u8 + 1).collect();
    for has_red_first in [false, true] {
        let mut wanted = all_of(&view);
        for (at, pixel) in rows.chunks(428).flat_map(|row| row[..400].as_chunks::<4>().0).enumerate() {
            let place = (7 + at / 100) * 1280 + (199 + at % 100) * 4;
            let [a, b, c, d] = *pixel;
            let pixel = if has_red_first { [c, b, a, d] } else { *pixel };
            let page = MEMORY as usize - 2 * (place / PAGE + 1) * PAGE;
            wanted[page + place % PAGE..][..4].copy_from_slice(&pixel);
        }
        let rows = Rows { first: rows.as_ptr(), pitch: 428, has_red_first, format: 0 };
        // SAFETY: 30 rows of 100 pixels, which are ours.
        unsafe { target.write(&view, &rows, &part, (199, 7)) }.unwrap();
        assert!(all_of(&view) == wanted, "red first: {has_red_first}");
    }
}

/// So that it can be compared with what others make of the same picture.
#[test]
fn the_number_for_pixels_is_the_known_one() {
    // FNV-1a of "foobar", by its authors' own list. The fourth bytes don't count, nor does what is behind.
    let bytes = *b"foo1bar2not";
    let rows = Rows { first: bytes.as_ptr(), pitch: 8, has_red_first: false, format: 0 };
    // SAFETY: a row of two pixels.
    assert_eq!(unsafe { number_of(&rows, (2, 1)) }, 0x8594_4171_f739_67e8);
    // The same picture as two rows with something between them, and with red first.
    let bytes = *b"oof1xxxxrab2";
    let rows = Rows { first: bytes.as_ptr(), pitch: 8, has_red_first: true, format: 0 };
    // SAFETY: two rows of a pixel, the second eight bytes on.
    assert_eq!(unsafe { number_of(&rows, (1, 2)) }, 0x8594_4171_f739_67e8);
}

/// A surface whose rows are longer than its pixels need, with something else right behind it.
#[test]
fn a_part_lands_in_a_surface_in_one_piece_and_not_a_byte_next_to_it() {
    const GUARD: u8 = 0xA5;
    for (size, pitch) in [((300, 40), 1280), ((64, 7), 256), ((65, 33), 512)] {
        let surface = InRows { size, pitch };
        let (wide, high, pitch) = (size.0 as usize, size.1 as usize, pitch as usize);
        let picture: Vec<u8> = (0..wide * high * PIXEL).map(|at| (at % 249) as u8).collect();
        for has_red_first in [false, true] {
            let rows = Rows { first: picture.as_ptr(), pitch: wide * PIXEL, has_red_first, format: 0 };
            // The whole of it, and a part that ends in the last corner.
            for (width, height) in [(wide, high), (wide / 3, high / 2)] {
                let (left, top) = (wide - width, high - height);
                let mut memory = vec![GUARD; pitch * high + 4096];
                let mut wanted = memory.clone();
                for (y, x) in (0..height).flat_map(|y| (0..width).map(move |x| (y, x))) {
                    let from = (y * wide + x) * PIXEL;
                    let [a, b, c, d] = *picture[from..].first_chunk().unwrap();
                    let pixel = if has_red_first { [c, b, a, d] } else { [a, b, c, d] };
                    wanted[(top + y) * pitch + (left + x) * PIXEL..][..PIXEL].copy_from_slice(&pixel);
                }
                let part = Rectangle { left: 0, top: 0, right: width as i32, bottom: height as i32 };
                let to = (left as i32, top as i32);
                // What is there ends with the last pixel, which is before the end of the last row.
                let there = (pitch * (high - 1) + wide * PIXEL) as u64;
                let first = memory.as_mut_ptr();
                // SAFETY: the memory is longer than that, and the picture has all of these rows.
                unsafe { write_in_one_piece((first, there), &surface, &rows, &part, to) }.unwrap();
                assert!(memory == wanted, "{size:?} {width}x{height}, red first: {has_red_first}");
            }
        }
    }
}

#[test]
fn what_would_end_outside_of_the_surface_isnt_begun() {
    let surface = InRows { size: (64, 8), pitch: 256 };
    let whole = Rectangle { left: 0, top: 0, right: 64, bottom: 8 };
    let of = |right, bottom| Rectangle { right, bottom, ..whole };
    let there = 256 * 8;
    assert_eq!(place_of(&surface, there, &whole, (0, 0)), Some((0, 256, 8)));
    assert_eq!(place_of(&surface, there, &of(4, 2), (60, 6)), Some((6 * 256 + 240, 16, 2)));
    for (surface, there, part, to) in [
        // The lock ends a byte too soon, or there is none.
        (surface, there - 1, whole, (0, 0)),
        (surface, 0, whole, (0, 0)),
        (surface, there, whole, (1, 0)),
        (surface, there, whole, (0, 1)),
        (surface, there, of(4, 2), (61, 0)),
        (surface, there, of(4, 2), (-1, 0)),
        (surface, there, of(4, 2), (0, i32::MIN)),
        (surface, there, of(4, 2), (i32::MAX, i32::MAX)),
        (surface, there, of(0, 2), (0, 0)),
        (surface, there, of(-4, 2), (0, 0)),
        (surface, u64::MAX, Rectangle { left: i32::MIN, right: i32::MAX, ..whole }, (0, 0)),
        // Rows that are too short for the pixels.
        (InRows { size: (64, 8), pitch: 252 }, u64::MAX, whole, (0, 0)),
        // So large that the last byte's place is no number.
        (
            InRows { size: (u32::MAX, u32::MAX), pitch: u32::MAX },
            u64::MAX,
            of(i32::MAX, i32::MAX),
            (i32::MAX, i32::MAX),
        ),
    ] {
        assert_eq!(place_of(&surface, there, &part, to), None, "{surface:?} {there} {part:?} {to:?}");
    }
}

/// How long the processor takes for a picture, from the buffer to a surface and with the copy before it. It's only
/// said, as it depends on the PC.
#[test]
fn what_the_processors_copies_take_is_said() {
    for size @ (width, height) in [(1920u32, 1080u32), (3840, 2160)] {
        let (line, pitch) = (width as usize * PIXEL, (width * 4).next_multiple_of(256));
        let from = vec![7u8; pitch as usize * height as usize];
        let (mut buffer, mut to) = (vec![1u8; line * height as usize], vec![2u8; from.len()]);
        let part = Rectangle { left: 0, top: 0, right: width as i32, bottom: height as i32 };
        let mut took = [std::time::Duration::MAX; 2];
        for _ in 0..10 {
            let begun = std::time::Instant::now();
            for (from, to) in from.chunks(pitch as usize).zip(buffer.chunks_mut(line)) {
                to.copy_from_slice(&from[..line]);
            }
            took[0] = took[0].min(begun.elapsed());
            let begun = std::time::Instant::now();
            let rows = Rows { first: buffer.as_ptr(), pitch: line, has_red_first: false, format: 0 };
            let there = (to.as_mut_ptr(), to.len() as u64);
            // SAFETY: both are ours, and as long as these rows.
            unsafe { write_in_one_piece(there, &InRows { size, pitch }, &rows, &part, (0, 0)) }.unwrap();
            took[1] = took[1].min(begun.elapsed());
        }
        assert!(to.chunks(pitch as usize).all(|row| row[..line].iter().all(|&byte| byte == 7)));
        eprintln!("{width}x{height}: {:?} to the buffer and {:?} from there, at best", took[0], took[1]);
    }
}
