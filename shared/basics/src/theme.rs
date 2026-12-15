//! Shared theme palette tokens and RGBA color computation, with no toolkit dependency.
//!
//! Both the GPUI management apps (`shared/ui`) and standalone screen viewers (`linux/screen`) read
//! the same user theme preferences and compute identical colors from this module.

use serde::{Deserialize, Serialize};

/// Base theme preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeFlavor {
    /// Follow the operating system's light or dark appearance.
    #[default]
    System,
    /// Deep OLED dark palette.
    Dark,
    /// Clean light palette.
    Light,
    /// User-defined hex color palette.
    Custom,
}

impl ThemeFlavor {
    /// Short human label shown in Settings and theme pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Custom => "Custom",
        }
    }

    /// Parses a flavor id used by actions or persisted preferences (including legacy names).
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "system" => Some(Self::System),
            "dark" | "espresso" | "mocha" | "macchiato" => Some(Self::Dark),
            "light" | "latte" => Some(Self::Light),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// User-defined custom theme hex colors persisted in preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomThemeColors {
    pub bg: String,
    pub surface: String,
    pub text: String,
    pub accent: String,
}

impl CustomThemeColors {
    /// Default obsidian dark starter hex palette.
    pub fn dark_preset() -> Self {
        Self {
            bg: "#06060b".into(),
            surface: "#0a0b12".into(),
            text: "#f3f5fc".into(),
            accent: "#89b4fa".into(),
        }
    }

    /// Light starter hex palette.
    pub fn light_preset() -> Self {
        Self {
            bg: "#eff1f5".into(),
            surface: "#ffffff".into(),
            text: "#181a28".into(),
            accent: "#1e66f5".into(),
        }
    }
}

impl Default for CustomThemeColors {
    fn default() -> Self {
        Self::dark_preset()
    }
}

/// Primary accent color for built-in Dark/Light palettes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccentColor {
    #[default]
    Blue,
    Mauve,
    Lavender,
}

impl AccentColor {
    /// Short human label shown in theme pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Mauve => "Mauve",
            Self::Lavender => "Lavender",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "blue" => Some(Self::Blue),
            "mauve" => Some(Self::Mauve),
            "lavender" => Some(Self::Lavender),
            _ => None,
        }
    }
}

/// Window backdrop translucency level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackdropMode {
    /// Blurred frosted glass backdrop over desktop wallpaper.
    #[default]
    FrostedGlass,
    /// Blurred backdrop with higher surface opacity.
    Subtle,
    /// Opaque obsidian or light surface without blur.
    Solid,
}

impl BackdropMode {
    /// Short human label shown in theme pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::FrostedGlass => "Frosted Glass",
            Self::Subtle => "Subtle",
            Self::Solid => "Solid",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "frosted-glass" => Some(Self::FrostedGlass),
            "subtle" => Some(Self::Subtle),
            "solid" => Some(Self::Solid),
            _ => None,
        }
    }
}

/// Parses `#RRGGBB` or `RRGGBB` into a 24-bit RGB integer.
pub fn parse_hex_rgb(input: &str) -> Option<u32> {
    let trimmed = input.trim().strip_prefix('#').unwrap_or(input.trim());
    if trimmed.len() != 6 || !trimmed.is_ascii() {
        return None;
    }
    u32::from_str_radix(trimmed, 16).ok()
}

/// Straight-alpha RGBA color packed as `0xRRGGBBAA` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn from_rgb_alpha(rgb: u32, alpha: f32) -> Self {
        let clamped = if alpha < 0.0 {
            0.0
        } else if alpha > 1.0 {
            1.0
        } else {
            alpha
        };
        let a = (clamped * 255.0 + 0.5) as u8;
        Self { r: ((rgb >> 16) & 0xff) as u8, g: ((rgb >> 8) & 0xff) as u8, b: (rgb & 0xff) as u8, a }
    }

    pub const fn to_rgba_u32(self) -> u32 {
        ((self.r as u32) << 24) | ((self.g as u32) << 16) | ((self.b as u32) << 8) | (self.a as u32)
    }

    pub const fn with_alpha_u8(self, a: u8) -> Self {
        Self { a, ..self }
    }
}

fn blend_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        (ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32
    };
    (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

fn luma(rgb: u32) -> f32 {
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

struct FlavorTokens {
    is_dark: bool,
    mantle: u32,
    base: u32,
    card: u32,
    surface0: u32,
    surface1: u32,
    text: u32,
    subtext: u32,
    muted: u32,
    blue: u32,
    mauve: u32,
    lavender: u32,
    green: u32,
    amber: u32,
    red: u32,
    on_accent: u32,
}

const DARK: FlavorTokens = FlavorTokens {
    is_dark: true,
    mantle: 0x040407,
    base: 0x06060b,
    card: 0x0a0b12,
    surface0: 0x11131f,
    surface1: 0x1a1d2d,
    text: 0xf3f5fc,
    subtext: 0xc4c9d8,
    muted: 0x888ea3,
    blue: 0x89b4fa,
    mauve: 0xcba6f7,
    lavender: 0xb4befe,
    green: 0xa6e3a1,
    amber: 0xf9e2af,
    red: 0xf38ba8,
    on_accent: 0x040508,
};

const LIGHT: FlavorTokens = FlavorTokens {
    is_dark: false,
    mantle: 0xe6e9ef,
    base: 0xeff1f5,
    card: 0xffffff,
    surface0: 0xe4e7ef,
    surface1: 0xd4d9e4,
    text: 0x181a28,
    subtext: 0x464962,
    muted: 0x676b82,
    blue: 0x1e66f5,
    mauve: 0x8839ef,
    lavender: 0x7287fd,
    green: 0x268018,
    amber: 0xb36b00,
    red: 0xd20f39,
    on_accent: 0xffffff,
};

/// Toolkit-free concrete RGBA palette shared by GPUI and raw viewers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub sidebar_bg: Color,
    pub main_bg: Color,
    pub card_bg: Color,
    pub modal_bg: Color,
    pub surface0: Color,
    pub surface1: Color,
    pub border: Color,
    pub border_strong: Color,
    /// Crisp 1px hairline divider used in monolith grids and stage seams (`ruxn.com` `--rule`).
    pub rule: Color,
    /// Focused accent rim for the live monitor bezel and active blade (`ruxn.com` `--hot`).
    pub hot: Color,
    pub text: Color,
    pub subtext: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_bg: Color,
    pub on_accent: Color,
    pub green: Color,
    pub green_bg: Color,
    pub amber: Color,
    pub amber_bg: Color,
    pub red: Color,
    pub red_bg: Color,
    pub modal_scrim: Color,
    pub hover_bg: Color,
    pub well_bg: Color,
}

impl ThemePalette {
    /// Builds the palette for the selected flavor, accent, backdrop, custom colors, and OS dark flag.
    pub fn build(
        flavor: ThemeFlavor,
        accent: AccentColor,
        backdrop: BackdropMode,
        custom: &CustomThemeColors,
        os_is_dark: bool,
        opaque_modals: bool,
    ) -> Self {
        let resolved = match flavor {
            ThemeFlavor::System => {
                if os_is_dark {
                    ThemeFlavor::Dark
                } else {
                    ThemeFlavor::Light
                }
            }
            explicit => explicit,
        };
        let custom_tokens;
        let (t, accent_rgb): (&FlavorTokens, u32) = match resolved {
            ThemeFlavor::Light => (
                &LIGHT,
                match accent {
                    AccentColor::Blue => LIGHT.blue,
                    AccentColor::Mauve => LIGHT.mauve,
                    AccentColor::Lavender => LIGHT.lavender,
                },
            ),
            ThemeFlavor::Dark | ThemeFlavor::System => (
                &DARK,
                match accent {
                    AccentColor::Blue => DARK.blue,
                    AccentColor::Mauve => DARK.mauve,
                    AccentColor::Lavender => DARK.lavender,
                },
            ),
            ThemeFlavor::Custom => {
                let base = parse_hex_rgb(&custom.bg).unwrap_or(DARK.mantle);
                let is_dark = luma(base) < 0.5;
                let ref_tok = if is_dark { &DARK } else { &LIGHT };
                let card = parse_hex_rgb(&custom.surface).unwrap_or(ref_tok.card);
                let text = parse_hex_rgb(&custom.text).unwrap_or(ref_tok.text);
                let custom_accent = parse_hex_rgb(&custom.accent).unwrap_or(ref_tok.blue);
                let mantle = blend_rgb(base, if is_dark { 0x000000 } else { 0xd0d4de }, 0.25);
                custom_tokens = FlavorTokens {
                    is_dark,
                    mantle,
                    base,
                    card,
                    surface0: blend_rgb(card, text, 0.08),
                    surface1: blend_rgb(card, text, 0.16),
                    text,
                    subtext: blend_rgb(text, base, 0.28),
                    muted: blend_rgb(text, base, 0.50),
                    blue: custom_accent,
                    mauve: custom_accent,
                    lavender: custom_accent,
                    green: ref_tok.green,
                    amber: ref_tok.amber,
                    red: ref_tok.red,
                    on_accent: if luma(custom_accent) < 0.55 { 0xffffff } else { 0x050507 },
                };
                (&custom_tokens, custom_accent)
            }
        };

        let (sidebar_a, main_a, card_a, surf0_a, modal_a) = match (backdrop, t.is_dark) {
            (BackdropMode::FrostedGlass, true) => (0.78, 0.82, 0.76, 0.80, 0.90),
            (BackdropMode::FrostedGlass, false) => (0.74, 0.80, 0.76, 0.78, 0.90),
            (BackdropMode::Subtle, true) => (0.86, 0.89, 0.86, 0.87, 0.96),
            (BackdropMode::Subtle, false) => (0.86, 0.90, 0.88, 0.88, 0.96),
            (BackdropMode::Solid, _) => (1.0, 1.0, 1.0, 1.0, 1.0),
        };
        let modal_a = if opaque_modals { 1.0 } else { modal_a };
        let (border_rgb, border_a, border_strong_a, hover_rgb, hover_a, rule_rgb) = if t.is_dark {
            (0xffffff, 0.09, 0.17, 0xffffff, 0.06, 0x181a26)
        } else {
            (0x141724, 0.10, 0.18, 0x141724, 0.055, 0xd5d9e3)
        };
        let hot_rgb = if t.is_dark {
            blend_rgb(accent_rgb, 0x06060b, 0.45)
        } else {
            blend_rgb(accent_rgb, 0xffffff, 0.30)
        };

        Self {
            is_dark: t.is_dark,
            sidebar_bg: Color::from_rgb_alpha(t.mantle, sidebar_a),
            main_bg: Color::from_rgb_alpha(t.base, main_a),
            card_bg: Color::from_rgb_alpha(t.card, card_a),
            modal_bg: Color::from_rgb_alpha(t.card, modal_a),
            surface0: Color::from_rgb_alpha(t.surface0, surf0_a),
            surface1: Color::from_rgb_alpha(t.surface1, surf0_a),
            border: Color::from_rgb_alpha(border_rgb, border_a),
            border_strong: Color::from_rgb_alpha(border_rgb, border_strong_a),
            rule: Color::from_rgb_alpha(rule_rgb, 1.0),
            hot: Color::from_rgb_alpha(hot_rgb, 1.0),
            well_bg: Color::from_rgb_alpha(t.mantle, if t.is_dark { 0.96 } else { 0.85 }),
            text: Color::from_rgb_alpha(t.text, 1.0),
            subtext: Color::from_rgb_alpha(t.subtext, 1.0),
            muted: Color::from_rgb_alpha(t.muted, 1.0),
            accent: Color::from_rgb_alpha(accent_rgb, 1.0),
            accent_bg: Color::from_rgb_alpha(accent_rgb, if t.is_dark { 0.14 } else { 0.12 }),
            on_accent: Color::from_rgb_alpha(t.on_accent, 1.0),
            green: Color::from_rgb_alpha(t.green, 1.0),
            green_bg: Color::from_rgb_alpha(t.green, if t.is_dark { 0.14 } else { 0.12 }),
            amber: Color::from_rgb_alpha(t.amber, 1.0),
            amber_bg: Color::from_rgb_alpha(t.amber, if t.is_dark { 0.15 } else { 0.13 }),
            red: Color::from_rgb_alpha(t.red, 1.0),
            red_bg: Color::from_rgb_alpha(t.red, if t.is_dark { 0.16 } else { 0.13 }),
            modal_scrim: Color::from_rgb_alpha(
                if t.is_dark { 0x030306 } else { 0x181a28 },
                if t.is_dark { 0.70 } else { 0.36 },
            ),
            hover_bg: Color::from_rgb_alpha(hover_rgb, hover_a),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_and_light_palettes_resolve_expected_tokens() {
        let dark = ThemePalette::build(
            ThemeFlavor::Dark,
            AccentColor::Blue,
            BackdropMode::FrostedGlass,
            &CustomThemeColors::default(),
            true,
            true,
        );
        assert!(dark.is_dark);
        assert_eq!(dark.modal_bg.a, 255);
        assert_eq!(dark.accent, Color::from_rgb_alpha(0x89b4fa, 1.0));

        let light = ThemePalette::build(
            ThemeFlavor::System,
            AccentColor::Mauve,
            BackdropMode::Solid,
            &CustomThemeColors::default(),
            false,
            true,
        );
        assert!(!light.is_dark);
        assert_eq!(light.main_bg.a, 255);
        assert_eq!(light.accent, Color::from_rgb_alpha(0x8839ef, 1.0));
    }
}
