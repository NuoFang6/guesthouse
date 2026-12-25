//! Whether a copy stays inside what it names. The guest's numbers aren't tied to each other by anything else.

use guesthouse_messages::queue::Rectangle;

/// Width and height in pixels.
pub type Size = (u32, u32);

/// From `at` on for `length`, as long as that is something and ends before `end`.
fn is_inside(at: i64, length: i64, end: u32) -> bool {
    at >= 0 && length > 0 && at + length <= i64::from(end)
}

/// Whether the rectangle is a part of the source, and lands in the target with its corner at `to`.
pub fn is_inside_both(from: &Rectangle, to: (i32, i32), source: Size, target: Size) -> bool {
    let Rectangle { left, top, right, bottom } = *from;
    let (left, top) = (i64::from(left), i64::from(top));
    let (width, height) = (i64::from(right) - left, i64::from(bottom) - top);
    is_inside(left, width, source.0)
        && is_inside(top, height, source.1)
        && is_inside(to.0.into(), width, target.0)
        && is_inside(to.1.into(), height, target.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_inside(rectangle: [i32; 4], [x, y]: [i32; 2], size: Size) -> bool {
        let [left, top, right, bottom] = rectangle;
        is_inside_both(&Rectangle { left, top, right, bottom }, (x, y), size, size)
    }

    #[test]
    fn a_copy_has_to_stay_inside_both() {
        let screen = (800, 600);
        for (rectangle, target) in [([0, 0, 800, 600], [0, 0]), ([799, 599, 800, 600], [799, 599])] {
            assert!(is_inside(rectangle, target, screen), "{rectangle:?} {target:?}");
        }
        for (rectangle, target) in [
            ([0, 0, 801, 600], [0, 0]),
            ([0, 0, 800, 601], [0, 0]),
            ([-1, 0, 799, 600], [0, 0]),
            ([0, 0, 800, 600], [1, 0]),
            ([0, 0, 800, 600], [0, -1]),
            ([10, 10, 10, 20], [0, 0]),
            ([20, 10, 10, 20], [0, 0]),
            ([i32::MIN, i32::MIN, i32::MAX, i32::MAX], [0, 0]),
            ([0, 0, i32::MAX, i32::MAX], [i32::MAX, i32::MAX]),
        ] {
            assert!(!is_inside(rectangle, target, screen), "{rectangle:?} {target:?}");
        }
    }
}
