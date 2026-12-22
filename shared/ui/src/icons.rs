//! The window's small line icons, drawn from path data in a 16-unit box as pictures of the size and
//! colour asked for, and kept: a page asks for them at every frame it draws.

use gpui::{Image, ImageFormat, Rgba};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

/// What an icon shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Icon {
    Search,
    More,
    Machines,
    ChevronDown,
    ChevronRight,
    Plus,
    Minus,
    Check,
    Close,
    Graphics,
    Processor,
    Memory,
    Disk,
    Network,
}

impl Icon {
    /// Its lines, and how thick they are.
    fn drawing(self) -> (&'static str, f32) {
        match self {
            Self::Search => ("M7 2.5a4.5 4.5 0 1 1 0 9 4.5 4.5 0 0 1 0-9zM10.4 10.4l3.2 3.2", 1.5),
            // A line of no length with round ends is a dot.
            Self::More => ("M3.2 8h.01M8 8h.01M12.8 8h.01", 2.5),
            Self::Machines => (
                "M3 2h2.6a1.2 1.2 0 0 1 1.2 1.2v2.6A1.2 1.2 0 0 1 5.6 7H3a1.2 1.2 0 0 1-1.2-1.2V3.2A1.2 1.2 0 0 1 3 2z\
                 M10.4 2H13a1.2 1.2 0 0 1 1.2 1.2v2.6A1.2 1.2 0 0 1 13 7h-2.6a1.2 1.2 0 0 1-1.2-1.2V3.2A1.2 1.2 0 0 1 10.4 2z\
                 M3 9h2.6a1.2 1.2 0 0 1 1.2 1.2v2.6A1.2 1.2 0 0 1 5.6 14H3a1.2 1.2 0 0 1-1.2-1.2v-2.6A1.2 1.2 0 0 1 3 9z\
                 M10.4 9H13a1.2 1.2 0 0 1 1.2 1.2v2.6A1.2 1.2 0 0 1 13 14h-2.6a1.2 1.2 0 0 1-1.2-1.2v-2.6A1.2 1.2 0 0 1 10.4 9z",
                1.4,
            ),
            Self::ChevronDown => ("M3 5.5l5 5 5-5", 2.2),
            Self::ChevronRight => ("M5.5 3l5 5-5 5", 2.0),
            Self::Plus => ("M8 3v10M3 8h10", 1.7),
            Self::Minus => ("M3 8h10", 1.7),
            Self::Check => ("M3 8.5l3.3 3.3L13 4.8", 2.4),
            Self::Close => ("M4 4l8 8M12 4l-8 8", 1.6),
            Self::Graphics => (
                "M2.5 2.5h11a1 1 0 0 1 1 1V10a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1V3.5a1 1 0 0 1 1-1zM5.5 13.7h5M8 11v2.7",
                1.3,
            ),
            Self::Processor => (
                "M5 3.5h6a1.5 1.5 0 0 1 1.5 1.5v6a1.5 1.5 0 0 1-1.5 1.5H5A1.5 1.5 0 0 1 3.5 11V5A1.5 1.5 0 0 1 5 3.5z\
                 M6.3 1.5v2M9.7 1.5v2M6.3 12.5v2M9.7 12.5v2M1.5 6.3h2M1.5 9.7h2M12.5 6.3h2M12.5 9.7h2",
                1.3,
            ),
            Self::Memory => (
                "M2.5 4.5h11a1 1 0 0 1 1 1v5h-13v-5a1 1 0 0 1 1-1zM4.5 7v1.5M8 7v1.5M11.5 7v1.5M4 10.5V12M8 10.5V12M12 10.5V12",
                1.3,
            ),
            Self::Disk => {
                ("M4 2.5h8l2.5 6v4a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-4zM1.5 8.7h13M11.6 11.2h.01", 1.3)
            }
            Self::Network => (
                "M8 1.5a6.5 6.5 0 1 1 0 13 6.5 6.5 0 0 1 0-13zM1.5 8h13M8 1.5c1.8 1.8 2.7 4 2.7 6.5S9.8 12.7 8 14.5M8 1.5C6.2 3.3 5.3 5.5 5.3 8s.9 4.7 2.7 6.5",
                1.3,
            ),
        }
    }
}

/// An SVG as an image GPUI draws.
pub(crate) fn svg(text: String) -> Arc<Image> {
    Arc::new(Image::from_bytes(ImageFormat::Svg, text.into_bytes()))
}

/// A colour's red, green and blue; its opacity is the caller's to draw.
pub(crate) fn rgb_of(color: Rgba) -> u32 {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    (channel(color.r) << 16) | (channel(color.g) << 8) | channel(color.b)
}

/// `icon` at `size` points. GPUI draws an SVG at twice its own size, so at its true size it is one
/// to one on a dense screen and halved, which stays sharp, on a plain one.
pub(crate) fn line(icon: Icon, size: f32, color: Rgba) -> Arc<Image> {
    type Key = (Icon, u32, u32);
    thread_local! {
        static DRAWN: RefCell<HashMap<Key, Arc<Image>>> = RefCell::new(HashMap::new());
    }
    let rgb = rgb_of(color);
    DRAWN.with(|drawn| {
        let mut drawn = drawn.borrow_mut();
        let image = drawn.entry((icon, size.to_bits(), rgb)).or_insert_with(|| {
            let (path, stroke) = icon.drawing();
            svg(format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{size}' height='{size}' viewBox='0 0 16 16'>\
                 <path d='{path}' fill='none' stroke='#{rgb:06x}' stroke-width='{stroke}' \
                 stroke-linecap='round' stroke-linejoin='round'/></svg>"
            ))
        });
        Arc::clone(image)
    })
}

/// The triangle of a play button, filled.
pub(crate) fn play(size: f32, color: Rgba) -> Arc<Image> {
    thread_local! {
        static DRAWN: RefCell<HashMap<(u32, u32), Arc<Image>>> = RefCell::new(HashMap::new());
    }
    let rgb = rgb_of(color);
    DRAWN.with(|drawn| {
        let mut drawn = drawn.borrow_mut();
        let image = drawn.entry((size.to_bits(), rgb)).or_insert_with(|| {
            svg(format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{size}' height='{size}' viewBox='0 0 26 26'>\
                 <path d='M8 4.6v16.8a1 1 0 0 0 1.5.86l14-8.4a1 1 0 0 0 0-1.72l-14-8.4A1 1 0 0 0 8 4.6z' \
                 fill='#{rgb:06x}'/></svg>"
            ))
        });
        Arc::clone(image)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_theme_colour_as_the_svg_writes_it() {
        assert_eq!(rgb_of(gpui::rgb(0x4c4f69)), 0x4c4f69);
        assert_eq!(rgb_of(gpui::rgba(0xf2f4f8ff)), 0xf2f4f8);
    }

    #[test]
    fn an_icon_is_drawn_once_for_each_size_and_colour() {
        let ink = gpui::rgb(0x181a28);
        let first = line(Icon::Plus, 12.0, ink);
        assert_eq!(first.id(), line(Icon::Plus, 12.0, ink).id());
        assert_ne!(first.id(), line(Icon::Plus, 16.0, ink).id());
        assert_ne!(first.id(), line(Icon::Plus, 12.0, gpui::rgb(0xffffff)).id());
    }
}
