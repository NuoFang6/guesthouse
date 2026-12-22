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
    /// Near-black, neutral grey palette.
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
    /// The Dark theme's own colors, to start from.
    pub fn dark_preset() -> Self {
        Self {
            bg: "#0c0c0e".into(),
            surface: "#1c1c1f".into(),
            text: "#f4f4f6".into(),
            accent: "#89b4fa".into(),
        }
    }

    /// The Light theme's own colors, to start from.
    pub fn light_preset() -> Self {
        Self {
            bg: "#eff1f5".into(),
            surface: "#ffffff".into(),
            text: "#181a28".into(),
            accent: "#1e66f5".into(),
        }
    }
}

impl CustomThemeColors {
    /// These colors with each one that is no color yet, as while it is being typed, taken from
    /// `last`: the window keeps the last good color instead of jumping to a stand-in.
    pub fn or_last(&self, last: &Self) -> Self {
        let pick = |now: &String, last: &String| {
            if parse_hex_rgb(now).is_some() { now.clone() } else { last.clone() }
        };
        Self {
            bg: pick(&self.bg, &last.bg),
            surface: pick(&self.surface, &last.surface),
            text: pick(&self.text, &last.text),
            accent: pick(&self.accent, &last.accent),
        }
    }

    /// Whether the text is hard to read on the background, for the two colors as they stand.
    pub fn hard_to_read(&self) -> bool {
        match (parse_hex_rgb(&self.text), parse_hex_rgb(&self.bg)) {
            (Some(text), Some(bg)) => contrast(text, bg) < READABLE,
            _ => false,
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
    /// Opaque surfaces without blur.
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

/// The least contrast text is comfortable to read at (WCAG AA).
const READABLE: f32 = 4.5;

/// The contrast between two colors as WCAG counts it: 1 is none, 21 is black on white.
pub fn contrast(a: u32, b: u32) -> f32 {
    let linear = |rgb: u32, shift: u32| {
        let c = ((rgb >> shift) & 0xff) as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let light =
        |rgb: u32| 0.2126 * linear(rgb, 16) + 0.7152 * linear(rgb, 8) + 0.0722 * linear(rgb, 0) + 0.05;
    let (a, b) = (light(a), light(b));
    if a > b { a / b } else { b / a }
}

/// The words of a filled button in the light theme, and in the dark one.
const WHITE: u32 = 0xffffff;
const NEAR_BLACK: u32 = 0x08090d;

/// White or near-black, whichever is easier to read on `fill`.
fn words_on(fill: u32) -> u32 {
    if contrast(WHITE, fill) >= contrast(NEAR_BLACK, fill) { WHITE } else { NEAR_BLACK }
}

/// A theme's own colors, before the backdrop's see-through is applied.
struct FlavorTokens {
    is_dark: bool,
    page: u32,
    bar: u32,
    card: u32,
    sheet: u32,
    float: u32,
    text: u32,
    body: u32,
    muted: u32,
    blue: u32,
    mauve: u32,
    lavender: u32,
    on_accent: u32,
    green: u32,
    live: u32,
    amber: u32,
    red: u32,
    share_host: u32,
    share_other: u32,
}

const DARK: FlavorTokens = FlavorTokens {
    is_dark: true,
    page: 0x0c0c0e,
    bar: 0x070709,
    card: 0x1d1d20,
    sheet: 0x1c1c1f,
    float: 0x29292d,
    text: 0xf4f4f6,
    body: 0xd2d2d7,
    muted: 0xa3a3ab,
    blue: 0x89b4fa,
    mauve: 0xcba6f7,
    lavender: 0xb4befe,
    on_accent: NEAR_BLACK,
    green: 0xa6e3a1,
    live: 0x7fd08a,
    amber: 0xf9e2af,
    red: 0xf58fab,
    share_host: 0x4a4a51,
    share_other: 0x74747d,
};

const LIGHT: FlavorTokens = FlavorTokens {
    is_dark: false,
    page: 0xf3f4f8,
    bar: 0xeaecf2,
    card: 0xffffff,
    sheet: 0xfbfbfd,
    float: 0xe2e4eb,
    text: 0x181a28,
    body: 0x40435a,
    muted: 0x53576e,
    blue: 0x1e66f5,
    mauve: 0x7d33e0,
    lavender: 0x5566dd,
    on_accent: WHITE,
    green: 0x17652a,
    live: 0x2fa84f,
    amber: 0x8a5200,
    red: 0xb30b2f,
    share_host: 0xc9cedb,
    share_other: 0x9aa6c4,
};

impl FlavorTokens {
    /// The palette the four custom colors make; a color that can't be read is the Dark or Light one.
    fn custom(colors: &CustomThemeColors) -> Self {
        let page = parse_hex_rgb(&colors.bg).unwrap_or(DARK.page);
        let is_dark = luma(page) < 0.5;
        let base = if is_dark { &DARK } else { &LIGHT };
        let card = parse_hex_rgb(&colors.surface).unwrap_or(base.card);
        let text = parse_hex_rgb(&colors.text).unwrap_or(base.text);
        let accent = parse_hex_rgb(&colors.accent).unwrap_or(base.blue);
        Self {
            is_dark,
            page,
            bar: blend_rgb(page, if is_dark { 0x000000 } else { 0xd0d4de }, 0.25),
            card,
            sheet: card,
            float: blend_rgb(card, text, if is_dark { 0.07 } else { 0.11 }),
            text,
            body: blend_rgb(text, page, 0.16),
            muted: blend_rgb(text, page, 0.32),
            blue: accent,
            mauve: accent,
            lavender: accent,
            on_accent: words_on(accent),
            green: base.green,
            live: base.live,
            amber: base.amber,
            red: base.red,
            share_host: blend_rgb(card, text, 0.22),
            share_other: blend_rgb(card, text, 0.42),
        }
    }
}

/// Toolkit-free concrete RGBA palette shared by GPUI and raw viewers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    pub is_dark: bool,
    /// The title bar.
    pub bar_bg: Color,
    /// The page under the cards.
    pub main_bg: Color,
    pub card_bg: Color,
    /// Sheets, menus and toasts.
    pub modal_bg: Color,
    /// What floats over a page, as the machine bar. Opaque: nothing blurs inside the window.
    pub float: Color,
    /// The fill of a control at rest, see-through, for any surface.
    pub surface0: Color,
    /// The fill of a control under the pointer, and of a track.
    pub surface1: Color,
    /// The chosen one of several, on a control's fill.
    pub selected: Color,
    /// A surface's 1px edge.
    pub border: Color,
    /// The edge of a control that needs one, as a text field.
    pub border_strong: Color,
    /// The 1px line between the rows of a card.
    pub rule: Color,
    pub text: Color,
    pub subtext: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_bg: Color,
    pub on_accent: Color,
    pub green: Color,
    pub green_bg: Color,
    /// The dot of what is running.
    pub live: Color,
    pub amber: Color,
    pub amber_bg: Color,
    pub red: Color,
    pub red_bg: Color,
    /// In a bar that shows shares: the host's own, and the other machines'.
    pub share_host: Color,
    pub share_other: Color,
    pub modal_scrim: Color,
    pub hover_bg: Color,
    /// An inset box in a card, as one of commands or a log.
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
        let made;
        let t = match flavor {
            ThemeFlavor::Light => &LIGHT,
            ThemeFlavor::Dark => &DARK,
            ThemeFlavor::System if os_is_dark => &DARK,
            ThemeFlavor::System => &LIGHT,
            ThemeFlavor::Custom => {
                made = FlavorTokens::custom(custom);
                &made
            }
        };
        let accent = match accent {
            AccentColor::Blue => t.blue,
            AccentColor::Mauve => t.mauve,
            AccentColor::Lavender => t.lavender,
        };
        // How opaque the title bar, the page, a card and a sheet are.
        let (bar_a, page_a, card_a, sheet_a) = match (backdrop, t.is_dark) {
            (BackdropMode::FrostedGlass, true) => (0.86, 0.92, 0.84, 0.90),
            (BackdropMode::FrostedGlass, false) => (0.82, 0.88, 0.90, 0.90),
            (BackdropMode::Subtle, true) => (0.93, 0.965, 0.90, 0.96),
            (BackdropMode::Subtle, false) => (0.92, 0.95, 0.94, 0.96),
            (BackdropMode::Solid, _) => (1.0, 1.0, 1.0, 1.0),
        };
        let ink = |dark: f32, light: f32| {
            // The text's own color, thinned: it sits right on every surface, custom ones too.
            Color::from_rgb_alpha(
                if t.is_dark { 0xffffff } else { t.text },
                if t.is_dark { dark } else { light },
            )
        };
        let tint = |rgb: u32| Color::from_rgb_alpha(rgb, if t.is_dark { 0.16 } else { 0.11 });
        let full = |rgb: u32| Color::from_rgb_alpha(rgb, 1.0);

        Self {
            is_dark: t.is_dark,
            bar_bg: Color::from_rgb_alpha(t.bar, bar_a),
            main_bg: Color::from_rgb_alpha(t.page, page_a),
            card_bg: Color::from_rgb_alpha(t.card, card_a),
            modal_bg: Color::from_rgb_alpha(t.sheet, if opaque_modals { 1.0 } else { sheet_a }),
            float: full(t.float),
            surface0: ink(0.08, 0.065),
            surface1: ink(0.15, 0.12),
            selected: if t.is_dark { ink(0.17, 0.0) } else { full(t.card) },
            border: ink(0.10, 0.09),
            border_strong: ink(0.18, 0.17),
            rule: ink(0.08, 0.08),
            text: full(t.text),
            subtext: full(t.body),
            muted: full(t.muted),
            accent: full(accent),
            accent_bg: tint(accent),
            on_accent: full(t.on_accent),
            green: full(t.green),
            green_bg: tint(t.green),
            live: full(t.live),
            amber: full(t.amber),
            amber_bg: tint(t.amber),
            red: full(t.red),
            red_bg: tint(t.red),
            share_host: full(t.share_host),
            share_other: full(t.share_other),
            modal_scrim: if t.is_dark {
                Color::from_rgb_alpha(0x000000, 0.55)
            } else {
                Color::from_rgb_alpha(0x1e2130, 0.30)
            },
            hover_bg: ink(0.08, 0.065),
            well_bg: ink(0.06, 0.05),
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
        assert_eq!(light.accent, Color::from_rgb_alpha(0x7d33e0, 1.0));
    }

    /// The dark theme is grey: no surface leans to blue.
    #[test]
    fn dark_surfaces_are_neutral() {
        for rgb in [DARK.page, DARK.bar, DARK.card, DARK.sheet, DARK.float] {
            let [r, g, b] = [16, 8, 0].map(|shift| ((rgb >> shift) & 0xff) as i32);
            assert!(r == g && b - r <= 4, "{rgb:06x} is tinted");
        }
    }

    #[test]
    fn words_can_be_read_on_every_surface() {
        for t in [&DARK, &LIGHT] {
            for surface in [t.page, t.bar, t.card, t.sheet, t.float] {
                for (name, words) in [
                    ("text", t.text),
                    ("body", t.body),
                    ("muted", t.muted),
                    ("green", t.green),
                    ("amber", t.amber),
                    ("red", t.red),
                ] {
                    let seen = contrast(words, surface);
                    assert!(seen >= READABLE, "{name} on {surface:06x}: {seen:.2}");
                }
            }
            for accent in [t.blue, t.mauve, t.lavender] {
                assert!(contrast(t.on_accent, accent) >= READABLE, "a button's words on {accent:06x}");
            }
        }
        assert_eq!(contrast(0x000000, 0xffffff).round(), 21.0);
    }

    #[test]
    fn words_on_a_custom_accent_are_the_easier_ones_to_read() {
        for (accent, words) in [(0xff6a00, NEAR_BLACK), (0x20b050, NEAR_BLACK), (0x3a3a8c, WHITE)] {
            let colors =
                CustomThemeColors { accent: format!("#{accent:06x}"), ..CustomThemeColors::default() };
            assert_eq!(FlavorTokens::custom(&colors).on_accent, words, "on {accent:06x}");
            assert!(contrast(words, accent) >= READABLE, "on {accent:06x}");
        }
        // The rule gives the built-in themes the words they have.
        for t in [&DARK, &LIGHT] {
            for accent in [t.blue, t.mauve, t.lavender] {
                assert_eq!(words_on(accent), t.on_accent, "on {accent:06x}");
            }
        }
    }

    #[test]
    fn a_half_typed_color_keeps_the_last_good_one() {
        let last = CustomThemeColors::dark_preset();
        let typing = CustomThemeColors { bg: "#12".into(), accent: "#ff5500".into(), ..last.clone() };
        let shown = typing.or_last(&last);
        assert_eq!((shown.bg.as_str(), shown.accent.as_str()), (last.bg.as_str(), "#ff5500"));
        assert!(!last.hard_to_read());
        assert!(CustomThemeColors { text: "#333333".into(), ..last }.hard_to_read());
    }
}
