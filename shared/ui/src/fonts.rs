//! The window's fonts: the system's own for words, and JetBrains Mono (SIL OFL 1.1), which comes with
//! the app, for commands and logs.

use std::borrow::Cow;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;

/// GPUI's name for the system's own font.
const SYSTEM: &str = ".SystemUIFont";

const JETBRAINS_MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono.ttf");

/// Its family.
#[cfg(any(target_os = "linux", test))]
const BUNDLED: &str = "JetBrains Mono";

/// The fonts Linux desktops come with, the ones made for a screen first. GPUI has no way to ask a
/// Linux desktop for its font.
#[cfg(any(target_os = "linux", test))]
const DESKTOPS: [&str; 8] =
    ["Adwaita Sans", "Cantarell", "Ubuntu Sans", "Ubuntu", "Inter", "Noto Sans", "Open Sans", "DejaVu Sans"];

#[cfg(target_os = "linux")]
static CHOSEN: OnceLock<&str> = OnceLock::new();

/// Registers the font that comes with the app, and on Linux finds the one the window uses.
pub fn register(cx: &mut gpui::App) {
    let _ = cx.text_system().add_fonts(vec![Cow::Borrowed(JETBRAINS_MONO)]);
    #[cfg(target_os = "linux")]
    {
        let text = cx.text_system().clone();
        CHOSEN.get_or_init(|| {
            let installed = text.all_font_names();
            let face = |name, weight| text.resolve_font(&gpui::Font { weight, ..gpui::font(name) });
            choose(|name| {
                installed
                    .iter()
                    .any(|each| each == name)
                    .then(|| face(name, gpui::FontWeight::SEMIBOLD) != face(name, gpui::FontWeight::NORMAL))
            })
        });
    }
}

/// The window's font family.
pub fn ui_family() -> &'static str {
    #[cfg(target_os = "linux")]
    if let Some(name) = CHOSEN.get() {
        return name;
    }
    SYSTEM
}

/// The first of [`DESKTOPS`] that is installed with a face of its own for bold words, as GPUI draws
/// a variable font at one weight only; else the first installed. `bold` is `None` for one that isn't
/// installed. With none of them it is the font that comes with the app: on Linux [`SYSTEM`] is one
/// more name that may not be there, and GPUI panics at the first text when none it knows is.
#[cfg(any(target_os = "linux", test))]
fn choose(bold: impl Fn(&'static str) -> Option<bool>) -> &'static str {
    let installed: Vec<_> = DESKTOPS.into_iter().filter_map(|name| Some((name, bold(name)?))).collect();
    let best = installed.iter().find(|(_, bold)| *bold).or(installed.first());
    best.map_or(BUNDLED, |(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_font_with_bold_faces_goes_before_one_without() {
        let one_weight = |name| match name {
            "Adwaita Sans" => Some(false),
            "Noto Sans" | "DejaVu Sans" => Some(true),
            _ => None,
        };
        assert_eq!(choose(one_weight), "Noto Sans");
        assert_eq!(choose(|name| (name == "Adwaita Sans").then_some(false)), "Adwaita Sans");
        assert_eq!(choose(|_| None), BUNDLED);
    }
}
