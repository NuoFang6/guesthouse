// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Cursor visibility, aspect-fit picture rectangle, and guest hardware cursor glyph metadata.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestCursorGlyph {
    pub width: i32,
    pub height: i32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub bgra: Vec<u8>,
}

/// What a pixel's brightness has to differ by for a pointer to be seen on any ground by itself.
const OWN_CONTRAST: u8 = 64;
/// The outline is this part of the pointer's shorter side, and at least a pixel.
const OUTLINE_PART: usize = 32;

impl GuestCursorGlyph {
    /// Windows' text pointer turns what is under it to its opposite, which a picture cannot do. The
    /// driver sends it all white, or all black, and it is gone on a page of that colour. A pointer of
    /// one shade gets an outline of the other.
    pub fn legible(self) -> Self {
        let (w, h) = (self.width.max(0) as usize, self.height.max(0) as usize);
        let Some(pixels) = w.checked_mul(h).and_then(|n| n.checked_mul(4)).and_then(|n| self.bgra.get(..n))
        else {
            return self;
        };
        let shade = |p: &[u8; 4]| (u32::from(p[0]) + 6 * u32::from(p[1]) + 3 * u32::from(p[2])) / 10;
        let solid = || pixels.as_chunks::<4>().0.iter().filter(|p| p[3] >= 128);
        let (Some(low), Some(high)) = (solid().map(shade).min(), solid().map(shade).max()) else {
            return self;
        };
        if high - low >= u32::from(OWN_CONTRAST) {
            return self;
        }
        let outline = if low + high >= 255 { [0, 0, 0, 255] } else { [255; 4] };
        let t = (w.min(h) / OUTLINE_PART).max(1);
        let (nw, nh) = (w + 2 * t, h + 2 * t);
        let mut bgra = vec![0; nw * nh * 4];
        for (i, _) in pixels.as_chunks::<4>().0.iter().enumerate().filter(|(_, p)| p[3] >= 128) {
            // The square around this pixel, whose middle is t further in.
            for y in i / w..=i / w + 2 * t {
                let row = (y * nw + i % w) * 4;
                for p in bgra[row..row + (2 * t + 1) * 4].as_chunks_mut::<4>().0 {
                    *p = outline;
                }
            }
        }
        for (i, p) in pixels.as_chunks::<4>().0.iter().enumerate().filter(|(_, p)| p[3] != 0) {
            let at = ((i / w + t) * nw + i % w + t) * 4;
            // Premultiplied, so a soft edge lets the outline through.
            for (under, over) in bgra[at..at + 4].iter_mut().zip(p) {
                *under = over.saturating_add((u32::from(*under) * u32::from(255 - p[3]) / 255) as u8);
            }
        }
        let t = t as i32;
        Self {
            width: self.width + 2 * t,
            height: self.height + 2 * t,
            hot_x: self.hot_x + t,
            hot_y: self.hot_y + t,
            bgra,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorAppearance {
    SystemDefault = 0,
    Hidden = 1,
    GuestHardware = 2,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };

    pub fn contains(self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }
}

pub const RESIZE_EDGE_MARGIN: f64 = 4.0;

pub fn picture_rect(view_w: f64, view_h: f64, pic_w: i32, pic_h: i32) -> Rect {
    if view_w <= 0.0 || view_h <= 0.0 || pic_w <= 0 || pic_h <= 0 {
        return Rect::ZERO;
    }
    let pw = f64::from(pic_w);
    let ph = f64::from(pic_h);
    let scale = (view_w / pw).min(view_h / ph);
    let width = pw * scale;
    let height = ph * scale;
    Rect { x: (view_w - width) * 0.5, y: (view_h - height) * 0.5, width, height }
}

#[allow(clippy::too_many_arguments)]
pub fn is_pointer_on_guest_picture(
    showing: bool,
    key_window: bool,
    live_resizing: bool,
    pointer_inside: bool,
    full_screen: bool,
    px: f64,
    py: f64,
    view_w: f64,
    view_h: f64,
    picture_size: Option<(i32, i32)>,
) -> bool {
    let Some((pw, ph)) = picture_size else {
        return false;
    };
    if !showing || !key_window || live_resizing || !pointer_inside {
        return false;
    }
    let rect = picture_rect(view_w, view_h, pw, ph);
    if !rect.contains(px, py) {
        return false;
    }
    if !full_screen
        && (px < RESIZE_EDGE_MARGIN || px > view_w - RESIZE_EDGE_MARGIN || py > view_h - RESIZE_EDGE_MARGIN)
    {
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub fn appearance(
    has_hardware_cursor: bool,
    hardware_cursor_shown: bool,
    guest_draws_cursor: bool,
    showing: bool,
    key_window: bool,
    live_resizing: bool,
    pointer_inside: bool,
    full_screen: bool,
    px: f64,
    py: f64,
    view_w: f64,
    view_h: f64,
    picture_size: Option<(i32, i32)>,
) -> CursorAppearance {
    if !is_pointer_on_guest_picture(
        showing,
        key_window,
        live_resizing,
        pointer_inside,
        full_screen,
        px,
        py,
        view_w,
        view_h,
        picture_size,
    ) {
        return CursorAppearance::SystemDefault;
    }
    if has_hardware_cursor {
        return if hardware_cursor_shown {
            CursorAppearance::GuestHardware
        } else {
            CursorAppearance::Hidden
        };
    }
    if guest_draws_cursor { CursorAppearance::Hidden } else { CursorAppearance::SystemDefault }
}

/// Cursor appearance over an Osmose cell window. Unlike the full screen view, Osmose leaves
/// the Mac arrow visible until the guest supplies a hardware cursor glyph.
pub fn apps_appearance(
    has_hardware_cursor: bool,
    hardware_cursor_shown: bool,
    showing: bool,
    key_window: bool,
    live_resizing: bool,
    pointer_inside: bool,
) -> CursorAppearance {
    if !showing || !key_window || live_resizing || !pointer_inside || !has_hardware_cursor {
        return CursorAppearance::SystemDefault;
    }
    if hardware_cursor_shown { CursorAppearance::GuestHardware } else { CursorAppearance::Hidden }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn should_hide_host_cursor(
    guest_draws_cursor: bool,
    showing: bool,
    key_window: bool,
    live_resizing: bool,
    pointer_inside: bool,
    full_screen: bool,
    px: f64,
    py: f64,
    view_w: f64,
    view_h: f64,
    picture_size: Option<(i32, i32)>,
) -> bool {
    appearance(
        false,
        false,
        guest_draws_cursor,
        showing,
        key_window,
        live_resizing,
        pointer_inside,
        full_screen,
        px,
        py,
        view_w,
        view_h,
        picture_size,
    ) == CursorAppearance::Hidden
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stroke three pixels high in the middle of a five by five picture.
    fn stroke(ink: [u8; 4], tip: [u8; 4]) -> GuestCursorGlyph {
        let mut bgra = vec![0; 5 * 5 * 4];
        for (y, px) in [(1, tip), (2, ink), (3, ink)] {
            bgra[(y * 5 + 2) * 4..][..4].copy_from_slice(&px);
        }
        GuestCursorGlyph { width: 5, height: 5, hot_x: 2, hot_y: 2, bgra }
    }

    #[test]
    fn a_text_pointer_of_one_shade_is_seen_on_white_and_on_black() {
        const WHITE: [u8; 4] = [255; 4];
        const BLACK: [u8; 4] = [0, 0, 0, 255];
        for (ink, other) in [(WHITE, BLACK), (BLACK, WHITE)] {
            let g = stroke(ink, ink).legible();
            assert_eq!((g.width, g.height, g.hot_x, g.hot_y, g.bgra.len()), (7, 7, 3, 3, 7 * 7 * 4));
            let at = |x: usize, y: usize| &g.bgra[(y * 7 + x) * 4..][..4];
            assert_eq!(at(3, 3), ink, "the stroke stays under the hot spot");
            for (x, y) in [(2, 3), (4, 3), (3, 1), (3, 5), (2, 1), (4, 5)] {
                assert_eq!(at(x, y), other, "outline at {x},{y}");
            }
            assert_eq!(at(1, 3), [0; 4]);
            assert_eq!(at(3, 6), [0; 4]);
        }
    }

    #[test]
    fn a_pointer_with_a_border_of_its_own_and_an_odd_one_stay_as_they_are() {
        for g in [
            stroke([255; 4], [0, 0, 0, 255]),
            GuestCursorGlyph { width: 5, height: 5, hot_x: 0, hot_y: 0, bgra: vec![0; 5 * 5 * 4] },
            GuestCursorGlyph { width: 5, height: 5, hot_x: 0, hot_y: 0, bgra: vec![255; 7] },
        ] {
            let before = (g.width, g.hot_x, g.bgra.clone());
            let after = g.legible();
            assert_eq!((after.width, after.hot_x, after.bgra), before);
        }
    }

    #[test]
    fn picture_rect_fits_with_letterboxing_and_zero_checks() {
        assert_eq!(picture_rect(0.0, 0.0, 1280, 800), Rect::ZERO);
        assert_eq!(picture_rect(800.0, 600.0, 0, 800), Rect::ZERO);
        assert_eq!(
            picture_rect(1280.0, 800.0, 1280, 800),
            Rect { x: 0.0, y: 0.0, width: 1280.0, height: 800.0 }
        );
        assert_eq!(
            picture_rect(1600.0, 800.0, 1280, 800),
            Rect { x: 160.0, y: 0.0, width: 1280.0, height: 800.0 }
        );
        assert_eq!(
            picture_rect(640.0, 640.0, 1280, 800),
            Rect { x: 0.0, y: 120.0, width: 640.0, height: 400.0 }
        );
    }

    #[test]
    fn hides_host_cursor_only_over_active_windows_picture() {
        let pic = Some((1280, 800));
        assert!(should_hide_host_cursor(
            true, true, true, false, true, false, 500.0, 300.0, 1000.0, 600.0, pic
        ));
        assert!(!should_hide_host_cursor(
            false, true, true, false, true, false, 500.0, 300.0, 1000.0, 600.0, pic
        ));
        assert!(!should_hide_host_cursor(
            true, true, true, false, true, false, 10.0, 300.0, 1000.0, 600.0, pic
        ));

        let full = Some((1000, 600));
        assert!(!should_hide_host_cursor(
            true, true, true, false, true, false, 2.0, 300.0, 1000.0, 600.0, full
        ));
        assert!(should_hide_host_cursor(
            true, true, true, false, true, true, 2.0, 300.0, 1000.0, 600.0, full
        ));
        assert!(!should_hide_host_cursor(
            true, true, true, false, true, false, 500.0, 598.0, 1000.0, 600.0, full
        ));

        assert!(!should_hide_host_cursor(
            true, false, true, false, true, false, 500.0, 300.0, 1000.0, 600.0, pic
        ));
        assert!(!should_hide_host_cursor(
            true, true, false, false, true, false, 500.0, 300.0, 1000.0, 600.0, pic
        ));
        assert!(!should_hide_host_cursor(
            true, true, true, true, true, false, 500.0, 300.0, 1000.0, 600.0, pic
        ));
        assert!(!should_hide_host_cursor(
            true, true, true, false, false, false, 500.0, 300.0, 1000.0, 600.0, pic
        ));
    }

    #[test]
    fn hardware_cursor_overrides_software_hide() {
        let pic = Some((2560, 1440));
        assert_eq!(
            appearance(true, true, true, true, true, false, true, false, 640.0, 360.0, 1280.0, 720.0, pic),
            CursorAppearance::GuestHardware
        );
        assert_eq!(
            appearance(true, false, false, true, true, false, true, false, 640.0, 360.0, 1280.0, 720.0, pic),
            CursorAppearance::Hidden
        );
        assert_eq!(
            appearance(true, true, true, true, true, false, true, false, 1.0, 360.0, 1280.0, 720.0, pic),
            CursorAppearance::SystemDefault
        );
    }

    #[test]
    fn osmose_cursor_uses_hardware_glyph_or_hides_and_restores_arrow_outside() {
        assert_eq!(apps_appearance(true, true, true, true, false, true), CursorAppearance::GuestHardware);
        assert_eq!(apps_appearance(true, false, true, true, false, true), CursorAppearance::Hidden);
        // Without a hardware glyph Osmose keeps the Mac arrow instead of hiding it.
        assert_eq!(apps_appearance(false, true, true, true, false, true), CursorAppearance::SystemDefault);
        assert_eq!(apps_appearance(true, true, true, true, false, false), CursorAppearance::SystemDefault);
        assert_eq!(apps_appearance(true, true, true, false, false, true), CursorAppearance::SystemDefault);
        assert_eq!(apps_appearance(true, true, true, true, true, true), CursorAppearance::SystemDefault);
        assert_eq!(apps_appearance(true, true, false, true, false, true), CursorAppearance::SystemDefault);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_cursor_builder_scales_and_clamps_hotspot() {
        unsafe extern "C" {
            fn gh_screen_test_cursor_builder() -> libc::c_int;
        }
        assert_eq!(unsafe { gh_screen_test_cursor_builder() }, 0);
    }
}
