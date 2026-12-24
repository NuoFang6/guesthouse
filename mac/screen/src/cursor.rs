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
