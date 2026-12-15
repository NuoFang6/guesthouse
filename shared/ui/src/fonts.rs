//! Bundled Space Grotesk and JetBrains Mono variable fonts (SIL OFL 1.1).
//!
//! Decompressed from `site/public/fonts/` so the desktop app matches `ruxn.com`'s typography
//! across Windows, Linux, and macOS without requiring system font installs.

use std::borrow::Cow;

const SPACE_GROTESK: &[u8] = include_bytes!("../assets/fonts/SpaceGrotesk.ttf");
const JETBRAINS_MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono.ttf");

/// Registers the bundled UI and monospace fonts with GPUI's text system.
pub fn register(cx: &mut gpui::App) {
    let _ = cx.text_system().add_fonts(vec![Cow::Borrowed(SPACE_GROTESK), Cow::Borrowed(JETBRAINS_MONO)]);
}
