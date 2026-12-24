// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;

fn part(index: u8, is_coloured: bool, width: u32, height: u32, data: &[u8]) -> ShapePart<'_> {
    ShapePart { index, is_coloured, width, height, hot_x: 1, hot_y: 200, data }
}

#[test]
fn a_shape_in_pieces_is_put_together_from_the_lowest_row_up() {
    let data: Vec<u8> = (0..96 * 96 * 4).map(|n| (n % 251) as u8).collect();
    let mut pieces = Pieces::default();
    let chunks: Vec<&[u8]> = data.chunks(8192).collect();
    let (last, first) = chunks.split_last().unwrap();
    for (index, chunk) in first.iter().enumerate() {
        assert_eq!(pieces.add(&part(index as u8, true, 96, 96, chunk)), None);
    }
    let shape = pieces.add(&part(ShapePart::LAST, true, 96, 96, last)).unwrap();
    assert_eq!((shape.width, shape.height, shape.hot_x, shape.hot_y), (96, 96, 1, 95));
    let rows: Vec<&[u8]> = data.chunks(96 * 4).collect();
    assert_ne!(rows[0], rows[95]);
    assert!(shape.pixels.chunks(96 * 4).eq(rows.into_iter().rev()));
    // Nothing is left over of it.
    assert_eq!(pieces.add(&part(ShapePart::LAST, true, 96, 96, last)), None);
}

#[test]
fn a_shape_in_one_piece_ends_what_was_begun() {
    let mut pieces = Pieces::default();
    assert_eq!(pieces.add(&part(0, true, 2, 1, &[1; 4])), None);
    // Linux ends what may have been begun with one of a single pixel.
    let shape = pieces.add(&part(ShapePart::LAST, true, 1, 1, &[0, 1, 1, 1])).unwrap();
    assert_eq!(shape.pixels, [0, 1, 1, 1]);
    assert_eq!(pieces.add(&part(0, true, 2, 1, &[1; 4])), None);
    let shape = pieces.add(&part(ShapePart::LAST, true, 2, 1, &[2; 8])).unwrap();
    assert_eq!(shape.pixels, [2; 8]);
}

#[test]
fn pieces_that_do_not_belong_together_make_no_shape() {
    let last = ShapePart::LAST;
    for wrong in [
        // One is missing, another size, too little, too large, and nothing at all.
        vec![part(0, true, 2, 2, &[1; 4]), part(2, true, 2, 2, &[1; 4]), part(last, true, 2, 2, &[1; 8])],
        vec![part(0, true, 2, 2, &[1; 8]), part(last, true, 1, 4, &[1; 8])],
        vec![part(0, true, 2, 2, &[1; 4]), part(last, true, 2, 2, &[1; 4])],
        vec![part(1, true, 2, 2, &[1; 8]), part(last, true, 2, 2, &[1; 8])],
        vec![part(last, true, 97, 1, &[1; 388])],
        vec![part(last, true, 1, 97, &[1; 388])],
        vec![part(last, true, 0, 1, &[1; 8])],
        vec![part(last, true, u32::MAX, u32::MAX, &[1; 8])],
        vec![part(last, false, 9, 1, &[1; 3])],
    ] {
        let mut pieces = Pieces::default();
        for part in &wrong {
            assert_eq!(pieces.add(part), None, "{wrong:?}");
        }
    }
    // However many there are, no more is kept than a shape takes.
    let mut pieces = Pieces::default();
    for index in 0..last {
        assert_eq!(pieces.add(&part(index, true, 2, 2, &[1; 8192])), None);
        assert!(pieces.data.len() <= 16);
    }
}

#[test]
fn black_white_and_what_turns_colours_around() {
    // Black, white, clear, clear, clear, and one that turns the colours around.
    let shape = Pieces::default().add(&part(ShapePart::LAST, false, 6, 1, &[0b0011_1100, 0b0100_0100]));
    let expected = [BLACK, WHITE, CLEAR, CLEAR, WHITE, BLACK];
    assert_eq!(shape.unwrap().pixels, expected.concat());
}
