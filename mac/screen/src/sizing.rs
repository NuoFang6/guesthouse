// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Display size calculation, UserDefaults preference keys, and live-resize window jump helpers.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantedScreen {
    pub points_width: i32,
    pub points_height: i32,
    pub pixels_width: i32,
    pub pixels_height: i32,
    pub scaling_percent: i32,
    pub refresh_hz: i32,
}

impl WantedScreen {
    pub const LEAST_WIDTH: i32 = 640;
    pub const LEAST_HEIGHT: i32 = 400;
    pub const MOST_WIDTH: i32 = 7680;
    pub const MOST_HEIGHT: i32 = 4320;
    pub const DEFAULT_REFRESH_HZ: i32 = 60;
    pub const MIN_REFRESH_HZ: i32 = 30;
    pub const MAX_REFRESH_HZ: i32 = 240;
    pub const DEFAULT_RESOLUTION: &str = "1920x1080";

    pub fn clamped_refresh_hz(hz: i32) -> i32 {
        if hz <= 0 { Self::DEFAULT_REFRESH_HZ } else { hz.clamp(1, Self::MAX_REFRESH_HZ) }
    }

    pub fn clamped_fixed_refresh_hz(hz: i32) -> i32 {
        if hz <= 0 { Self::DEFAULT_REFRESH_HZ } else { hz.clamp(Self::MIN_REFRESH_HZ, Self::MAX_REFRESH_HZ) }
    }

    pub fn fixed(resolution: &str, refresh_hz: i32, sharp: bool) -> Option<Self> {
        let (w_str, h_str) = resolution.split_once('x')?;
        let raw_w: i32 = w_str.parse().ok()?;
        let raw_h: i32 = h_str.parse().ok()?;
        if raw_w <= 0 || raw_h <= 0 {
            return None;
        }
        let factor = if sharp { 2 } else { 1 };
        let width = (raw_w & !1).clamp(Self::LEAST_WIDTH, Self::MOST_WIDTH);
        let height = (raw_h & !1).clamp(Self::LEAST_HEIGHT, Self::MOST_HEIGHT);
        Some(Self {
            points_width: width / factor,
            points_height: height / factor,
            pixels_width: width,
            pixels_height: height,
            scaling_percent: if sharp { 200 } else { 100 },
            refresh_hz: Self::clamped_fixed_refresh_hz(refresh_hz),
        })
    }

    pub fn wanted(points_w: f64, points_h: f64, sharp: bool, refresh_hz: i32) -> Self {
        let factor = if sharp { 2 } else { 1 };
        let pixels = |v: f64| (v.floor() as i32).saturating_mul(factor) & !1;
        let width = pixels(points_w).clamp(Self::LEAST_WIDTH, Self::MOST_WIDTH);
        let height = pixels(points_h).clamp(Self::LEAST_HEIGHT, Self::MOST_HEIGHT);
        Self {
            points_width: width / factor,
            points_height: height / factor,
            pixels_width: width,
            pixels_height: height,
            scaling_percent: if sharp { 200 } else { 100 },
            refresh_hz: Self::clamped_refresh_hz(refresh_hz),
        }
    }
}

pub struct ScreenPrefs;

impl ScreenPrefs {
    pub const SHOW_STATISTICS_KEY: &str = "showScreenStatistics";
    pub const FULLSCREEN_MONITOR_KEY: &str = "fullscreenMonitor";
    pub const SHORTCUTS_ON_FOCUS_KEY: &str = "shortcutsOnFocus";

    pub fn shared_suite() -> Option<&'static str> {
        if guesthouse_core::environment::development("GUESTHOUSE_SUPPORT_DIR").is_some() {
            Some("com.ruxn.guesthouse.test")
        } else {
            Some("com.ruxn.guesthouse")
        }
    }

    pub fn follows_key(machine: &str) -> String {
        format!("screenFollowsWindow.{machine}")
    }
    pub fn sharp_key(machine: &str) -> String {
        format!("screenSharp.{machine}")
    }
    pub fn opens_fullscreen_key(machine: &str) -> String {
        format!("screenOpensFullscreen.{machine}")
    }
    pub fn fixed_resolution_key(machine: &str) -> String {
        format!("screenFixedResolution.{machine}")
    }
    pub fn fixed_refresh_hz_key(machine: &str) -> String {
        format!("screenFixedRefreshHz.{machine}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_screen_parses_and_clamps_refresh_rate() {
        let sdr = WantedScreen::fixed("2560x1440", 144, false);
        assert_eq!(
            sdr,
            Some(WantedScreen {
                points_width: 2560,
                points_height: 1440,
                pixels_width: 2560,
                pixels_height: 1440,
                scaling_percent: 100,
                refresh_hz: 144,
            })
        );

        let sharp = WantedScreen::fixed("3840x2160", 500, true);
        assert_eq!(
            sharp,
            Some(WantedScreen {
                points_width: 1920,
                points_height: 1080,
                pixels_width: 3840,
                pixels_height: 2160,
                scaling_percent: 200,
                refresh_hz: 240,
            })
        );

        assert_eq!(WantedScreen::fixed("1920x1080", 10, false).unwrap().refresh_hz, 30);
        assert_eq!(WantedScreen::fixed("invalid", 60, false), None);
    }

    #[test]
    fn wanted_clamps_and_keeps_even_dimensions() {
        let w = WantedScreen::wanted(1281.8, 761.4, true, 120);
        assert_eq!(w.points_width, 1281);
        assert_eq!(w.points_height, 761);
        assert_eq!(w.pixels_width, 2562);
        assert_eq!(w.pixels_height, 1522);
        assert_eq!(w.scaling_percent, 200);
        assert_eq!(w.refresh_hz, 120);

        let small = WantedScreen::wanted(100.0, 100.0, true, 60);
        assert_eq!(small.pixels_width, WantedScreen::LEAST_WIDTH);
        assert_eq!(small.pixels_height, WantedScreen::LEAST_HEIGHT);
        assert_eq!(small.points_width, WantedScreen::LEAST_WIDTH / 2);
        assert_eq!(small.points_height, WantedScreen::LEAST_HEIGHT / 2);

        let large = WantedScreen::wanted(5000.0, 3000.0, true, 60);
        assert_eq!(large.pixels_width, WantedScreen::MOST_WIDTH);
        assert_eq!(large.pixels_height, WantedScreen::MOST_HEIGHT);
    }

    #[test]
    fn wanted_preserves_odd_retina_points_and_rounds_sdr_odd_points() {
        // M6 14" MBP below notch (1512x950 pt -> 3024x1900 px)
        let below_notch = WantedScreen::wanted(1512.0, 950.0, true, 120);
        assert_eq!(below_notch.points_width, 1512);
        assert_eq!(below_notch.points_height, 950);
        assert_eq!(below_notch.pixels_width, 3024);
        assert_eq!(below_notch.pixels_height, 1900);
        assert_eq!(below_notch.scaling_percent, 200);

        // Odd point height with 37pt notch (1512x945 pt -> 3024x1890 px)
        let notch_37 = WantedScreen::wanted(1512.0, 945.0, true, 120);
        assert_eq!(notch_37.points_width, 1512);
        assert_eq!(notch_37.points_height, 945);
        assert_eq!(notch_37.pixels_width, 3024);
        assert_eq!(notch_37.pixels_height, 1890);

        // M6 14" MBP visibleFrame (1512x859 pt -> 3024x1718 px)
        let visible = WantedScreen::wanted(1512.0, 859.0, true, 120);
        assert_eq!(visible.points_width, 1512);
        assert_eq!(visible.points_height, 859);
        assert_eq!(visible.pixels_width, 3024);
        assert_eq!(visible.pixels_height, 1718);

        // Non-Retina (sharp = false) still rounds odd points down to even pixels.
        let sdr_odd = WantedScreen::wanted(1513.9, 945.7, false, 60);
        assert_eq!(sdr_odd.points_width, 1512);
        assert_eq!(sdr_odd.points_height, 944);
        assert_eq!(sdr_odd.pixels_width, 1512);
        assert_eq!(sdr_odd.pixels_height, 944);
        assert_eq!(sdr_odd.scaling_percent, 100);
    }

    #[test]
    fn screen_prefs_keys_match_app_contract() {
        assert_eq!(ScreenPrefs::follows_key("m1"), "screenFollowsWindow.m1");
        assert_eq!(ScreenPrefs::sharp_key("m1"), "screenSharp.m1");
        assert_eq!(ScreenPrefs::opens_fullscreen_key("m1"), "screenOpensFullscreen.m1");
        assert_eq!(ScreenPrefs::fixed_resolution_key("m1"), "screenFixedResolution.m1");
        assert_eq!(ScreenPrefs::fixed_refresh_hz_key("m1"), "screenFixedRefreshHz.m1");
    }
}
