//! Color themes, user-customizable palettes, and backdrop modes for the shared GPUI interface.

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use gpui::{Rgba, WindowAppearance, WindowBackgroundAppearance, rgba};
pub use guesthouse_basics::theme::{
    AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor, ThemePalette, contrast, parse_hex_rgb,
};

/// Maps the backdrop choice to GPUI's native window background mode.
///
/// On Linux GPUI 0.3 asks the compositor for the blur itself (`ext-background-effect-v1`, or
/// KDE's older protocol), clipped to the frame's rounded rectangle, which `client_frame.rs` tells
/// it with the inset and the corner radii.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn window_background(mode: BackdropMode) -> WindowBackgroundAppearance {
    match mode {
        BackdropMode::FrostedGlass | BackdropMode::Subtle => WindowBackgroundAppearance::Blurred,
        BackdropMode::Solid => WindowBackgroundAppearance::Opaque,
    }
}

/// Extension trait matching the existing `BackdropMode::window_background` method on GPUI targets.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub trait BackdropWindow {
    fn window_background(self) -> WindowBackgroundAppearance;
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl BackdropWindow for BackdropMode {
    fn window_background(self) -> WindowBackgroundAppearance {
        window_background(self)
    }
}

/// Resolves `ThemeFlavor::System` into `Dark` or `Light` using OS appearance.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn resolve_flavor(flavor: ThemeFlavor, os: WindowAppearance) -> ThemeFlavor {
    match flavor {
        ThemeFlavor::System => match os {
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeFlavor::Light,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeFlavor::Dark,
        },
        explicit => explicit,
    }
}

/// [`ThemePalette`] in GPUI's colors; what each is for is said there.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub is_dark: bool,
    pub bar_bg: Rgba,
    pub main_bg: Rgba,
    pub card_bg: Rgba,
    pub modal_bg: Rgba,
    pub float: Rgba,
    pub surface0: Rgba,
    pub surface1: Rgba,
    pub selected: Rgba,
    pub border: Rgba,
    pub border_strong: Rgba,
    pub rule: Rgba,
    pub text: Rgba,
    pub subtext: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub accent_bg: Rgba,
    pub on_accent: Rgba,
    pub green: Rgba,
    pub green_bg: Rgba,
    pub live: Rgba,
    pub amber: Rgba,
    pub amber_bg: Rgba,
    pub red: Rgba,
    pub red_bg: Rgba,
    pub share_host: Rgba,
    pub share_other: Rgba,
    pub modal_scrim: Rgba,
    pub hover_bg: Rgba,
    pub well_bg: Rgba,
}

/// Converts 24-bit RGB + 0..1 alpha into a GPUI [`Rgba`].
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn with_alpha(rgb: u32, alpha: f32) -> Rgba {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    rgba((rgb << 8) | a)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn to_gpui(color: guesthouse_basics::theme::Color) -> Rgba {
    rgba(color.to_rgba_u32())
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl Palette {
    /// `over`, which may be see-through, as it looks on the machine bar.
    pub(crate) fn on_float(&self, over: Rgba) -> Rgba {
        let mix = |top: f32, under: f32| top * over.a + under * (1.0 - over.a);
        Rgba {
            r: mix(over.r, self.float.r),
            g: mix(over.g, self.float.g),
            b: mix(over.b, self.float.b),
            a: 1.0,
        }
    }

    /// Builds a resolved palette for the selected flavor, accent, backdrop, custom colors, and OS appearance.
    pub fn build(
        flavor: ThemeFlavor,
        accent: AccentColor,
        backdrop: BackdropMode,
        custom: &CustomThemeColors,
        os: WindowAppearance,
    ) -> Self {
        let os_is_dark = !matches!(os, WindowAppearance::Light | WindowAppearance::VibrantLight);
        // Window backdrop blur applies behind the window, not behind in-window overlays, so
        // popups and sheets stay opaque on every OS to avoid unblurred text bleeding through.
        let p = ThemePalette::build(flavor, accent, backdrop, custom, os_is_dark, true);
        Self {
            is_dark: p.is_dark,
            bar_bg: to_gpui(p.bar_bg),
            main_bg: to_gpui(p.main_bg),
            card_bg: to_gpui(p.card_bg),
            modal_bg: to_gpui(p.modal_bg),
            float: to_gpui(p.float),
            surface0: to_gpui(p.surface0),
            surface1: to_gpui(p.surface1),
            selected: to_gpui(p.selected),
            border: to_gpui(p.border),
            border_strong: to_gpui(p.border_strong),
            rule: to_gpui(p.rule),
            text: to_gpui(p.text),
            subtext: to_gpui(p.subtext),
            muted: to_gpui(p.muted),
            accent: to_gpui(p.accent),
            accent_bg: to_gpui(p.accent_bg),
            on_accent: to_gpui(p.on_accent),
            green: to_gpui(p.green),
            green_bg: to_gpui(p.green_bg),
            live: to_gpui(p.live),
            amber: to_gpui(p.amber),
            amber_bg: to_gpui(p.amber_bg),
            red: to_gpui(p.red),
            red_bg: to_gpui(p.red_bg),
            share_host: to_gpui(p.share_host),
            share_other: to_gpui(p.share_other),
            modal_scrim: to_gpui(p.modal_scrim),
            hover_bg: to_gpui(p.hover_bg),
            well_bg: to_gpui(p.well_bg),
        }
    }
}

/// The window's font: the system's own.
pub fn ui_font_family() -> &'static str {
    crate::fonts::ui_family()
}

/// The fixed-width font family bundled with the app (`JetBrains Mono`), for commands and logs.
pub fn monospace_family() -> &'static str {
    "JetBrains Mono"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flavor_ids_and_hex_parse() {
        assert_eq!(ThemeFlavor::from_id("system"), Some(ThemeFlavor::System));
        assert_eq!(ThemeFlavor::from_id("dark"), Some(ThemeFlavor::Dark));
        assert_eq!(ThemeFlavor::from_id("espresso"), Some(ThemeFlavor::Dark));
        assert_eq!(ThemeFlavor::from_id("light"), Some(ThemeFlavor::Light));
        assert_eq!(ThemeFlavor::from_id("latte"), Some(ThemeFlavor::Light));
        assert_eq!(ThemeFlavor::from_id("custom"), Some(ThemeFlavor::Custom));
        assert_eq!(ThemeFlavor::from_id("unknown"), None);
        assert_eq!(AccentColor::Blue.label(), "Blue");
        assert_eq!(BackdropMode::FrostedGlass.label(), "Frosted Glass");
        assert_eq!(parse_hex_rgb("#89b4fa"), Some(0x89b4fa));
        assert_eq!(parse_hex_rgb("112233"), Some(0x112233));
        assert_eq!(parse_hex_rgb("#123"), None);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn system_flavor_follows_os_appearance() {
        assert_eq!(resolve_flavor(ThemeFlavor::System, WindowAppearance::Light), ThemeFlavor::Light);
        assert_eq!(resolve_flavor(ThemeFlavor::System, WindowAppearance::VibrantDark), ThemeFlavor::Dark);
        assert_eq!(resolve_flavor(ThemeFlavor::Custom, WindowAppearance::Light), ThemeFlavor::Custom);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn sheets_are_opaque_over_a_see_through_window() {
        for backdrop in [BackdropMode::FrostedGlass, BackdropMode::Subtle] {
            for flavor in [ThemeFlavor::Dark, ThemeFlavor::Light] {
                let p = Palette::build(
                    flavor,
                    AccentColor::Blue,
                    backdrop,
                    &CustomThemeColors::default(),
                    WindowAppearance::Dark,
                );
                assert_eq!(p.modal_bg.a, 1.0);
                assert!(p.card_bg.a < 1.0);
            }
        }
    }

    #[test]
    fn frosted_dark_maintains_legible_opacity() {
        let custom = CustomThemeColors::default();
        let p = Palette::build(
            ThemeFlavor::Dark,
            AccentColor::Blue,
            BackdropMode::FrostedGlass,
            &custom,
            WindowAppearance::Dark,
        );
        assert!(p.is_dark);
        assert!(p.bar_bg.a >= 0.75);
        assert!(p.main_bg.a >= 0.80);

        let solid = Palette::build(
            ThemeFlavor::Light,
            AccentColor::Mauve,
            BackdropMode::Solid,
            &custom,
            WindowAppearance::Light,
        );
        assert!(!solid.is_dark);
        assert_eq!(solid.main_bg.a, 1.0);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn custom_theme_parses_hex_and_infers_dark_or_light() {
        assert_eq!(parse_hex_rgb("#89b4fa"), Some(0x89b4fa));
        assert_eq!(parse_hex_rgb("112233"), Some(0x112233));
        assert_eq!(parse_hex_rgb("#123"), None);

        let light_custom = CustomThemeColors {
            bg: "#fafafa".into(),
            surface: "#ffffff".into(),
            text: "#111111".into(),
            accent: "#ff5500".into(),
        };
        let p = Palette::build(
            ThemeFlavor::Custom,
            AccentColor::Blue,
            BackdropMode::Solid,
            &light_custom,
            WindowAppearance::Dark,
        );
        assert!(!p.is_dark);
        assert_eq!(p.accent, with_alpha(0xff5500, 1.0));
    }
}
