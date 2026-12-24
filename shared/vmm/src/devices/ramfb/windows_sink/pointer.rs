// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's pointer on its way to the viewer, which draws it itself, where the person's own pointer is.

use guesthouse_frames_core::wire::{CursorImage, Packet};
use guesthouse_frames_core::{CursorMove, CursorShape, Message};

use super::super::{Pointer, PointerShape};
use super::viewer::Viewer;

/// The pointer as the guest last had it.
#[derive(Default)]
pub(super) struct Newest {
    pointer: Pointer,
    /// The number of its shape. The first one is 1.
    number: u32,
}

/// What a viewer knows of it.
#[derive(Default)]
pub(super) struct Told {
    /// Whether it has asked for it.
    pub(super) is_wanted: bool,
    /// The last thing it was told was the pointer, so the next is a picture's turn: a pointer that changes all the
    /// time must not keep the pictures back.
    pub(super) had_its_turn: bool,
    /// The number of the shape that it has, or 0.
    shape: u32,
    /// Whether it shows one. It does from the start.
    is_hidden: bool,
}

impl Newest {
    pub(super) fn take(&mut self, pointer: Pointer) {
        let is_other = match (&self.pointer.shape, &pointer.shape) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(old), Some(new)) => old != new,
        };
        if is_other {
            self.number = self.number.wrapping_add(1).max(1);
        }
        self.pointer = pointer;
    }

    /// What the viewer has yet to hear. Where the pointer is doesn't count, as every viewer has it where the
    /// person has theirs.
    fn news(&self, told: &mut Told) -> Vec<Packet> {
        let mut news = Vec::new();
        if !told.is_wanted || told.had_its_turn {
            return news;
        }
        let Pointer { shape, x, y, visible } = &self.pointer;
        if let Some(shape) = shape
            && told.shape != self.number
        {
            told.shape = self.number;
            let PointerShape { width, height, hot_x, hot_y, ref pixels } = **shape;
            let (number, size) = (self.number, pixels.len() as u32);
            let shape = CursorShape { shape: number, width, height, pitch: width * 4, hot_x, hot_y, size };
            news.push(Packet::Message(Message::CursorShape(shape)));
            news.push(Packet::CursorImage(CursorImage { shape: number, pixels: pixels.clone() }));
        }
        // A viewer that has no shape shows none. One that has keeps it, so it hears when the guest has none.
        let is_shown = *visible && shape.is_some();
        if told.shape != 0 && told.is_hidden == is_shown {
            told.is_hidden = !is_shown;
            let place = CursorMove { x: *x, y: *y, visible: is_shown, sdr_white_nits: 0 };
            news.push(Packet::Message(Message::CursorMove(place)));
        }
        told.had_its_turn = !news.is_empty();
        news
    }

    /// Tell the viewer, if it has read all else.
    pub(super) fn tell(&self, viewer: &mut Viewer) {
        if viewer.is_up_to_date() {
            for packet in self.news(&mut viewer.pointer) {
                viewer.say(&packet);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn pointer(colour: u8, visible: bool) -> Pointer {
        let shape = PointerShape { width: 2, height: 1, hot_x: 1, hot_y: 0, pixels: vec![colour; 8] };
        Pointer { shape: Some(Arc::new(shape)), x: -3, y: 4, visible }
    }

    fn wanted() -> Told {
        Told { is_wanted: true, ..Told::default() }
    }

    fn seen(visible: bool) -> Packet {
        Packet::Message(Message::CursorMove(CursorMove { x: -3, y: 4, visible, sdr_white_nits: 0 }))
    }

    fn shape_and_image(number: u32, colour: u8) -> [Packet; 2] {
        let shape = CursorShape { shape: number, width: 2, height: 1, pitch: 8, hot_x: 1, hot_y: 0, size: 8 };
        assert!(shape.fits());
        [
            Packet::Message(Message::CursorShape(shape)),
            Packet::CursorImage(CursorImage { shape: number, pixels: vec![colour; 8] }),
        ]
    }

    #[test]
    fn a_viewer_hears_of_a_shape_once_and_only_if_it_asked() {
        let mut newest = Newest::default();
        assert_eq!(newest.news(&mut wanted()), []);
        newest.take(pointer(7, true));
        assert_eq!(newest.news(&mut Told::default()), []);
        let mut told = wanted();
        assert_eq!(newest.news(&mut told), shape_and_image(1, 7));
        told.had_its_turn = false;
        // The same one again, at another place.
        newest.take(Pointer { x: 90, ..pointer(7, true) });
        assert_eq!(newest.news(&mut told), []);
        newest.take(pointer(8, true));
        assert_eq!(newest.news(&mut told), shape_and_image(2, 8));
        // The next viewer begins anew.
        assert_eq!(newest.news(&mut wanted()), shape_and_image(2, 8));
    }

    #[test]
    fn a_pointer_that_the_guest_hides_is_hidden_and_comes_back() {
        let mut newest = Newest::default();
        let mut told = wanted();
        newest.take(pointer(7, true));
        assert_eq!(newest.news(&mut told), shape_and_image(1, 7));
        told.had_its_turn = false;
        for visible in [false, true, false] {
            newest.take(pointer(7, visible));
            assert_eq!(newest.news(&mut told), [seen(visible)]);
            told.had_its_turn = false;
            assert_eq!(newest.news(&mut told), []);
        }
    }

    #[test]
    fn a_shape_goes_with_the_driver_that_had_it() {
        let mut newest = Newest::default();
        let mut told = wanted();
        newest.take(pointer(7, true));
        assert_eq!(newest.news(&mut told), shape_and_image(1, 7));
        told.had_its_turn = false;
        newest.take(Pointer { shape: None, ..pointer(7, true) });
        assert_eq!(newest.news(&mut told), [seen(false)]);
        // One that comes now has none to hide.
        assert_eq!(newest.news(&mut wanted()), []);
        told.had_its_turn = false;
        newest.take(pointer(7, true));
        let [shape, image] = shape_and_image(2, 7);
        assert_eq!(newest.news(&mut told), [shape, image, seen(true)]);
    }

    #[test]
    fn after_the_pointer_it_is_a_pictures_turn() {
        let mut newest = Newest::default();
        let mut told = wanted();
        newest.take(pointer(1, true));
        assert_eq!(newest.news(&mut told).len(), 2);
        newest.take(pointer(2, true));
        assert_eq!(newest.news(&mut told), []);
        told.had_its_turn = false;
        assert_eq!(newest.news(&mut told), shape_and_image(2, 2));
    }
}
