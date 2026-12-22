//! Buttons: small and large pills, and the round one that holds an icon.

use super::DivWhenExt;
use crate::icons::{self, Icon};
use crate::theme::Palette;
use gpui::{
    App, ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, ParentElement, Rgba, Role,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, img, px,
};

/// How a button looks, which is how much it matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnKind {
    /// The one thing to do here.
    Primary,
    Secondary,
    /// It takes something away for good.
    Danger,
    /// No fill until the pointer is on it.
    Ghost,
}

/// A button's height, its padding and its words' size.
#[derive(Clone, Copy)]
struct Size {
    height: f32,
    pad: f32,
    text: f32,
}

const SMALL: Size = Size { height: 28.0, pad: 13.0, text: 13.0 };
const LARGE: Size = Size { height: 34.0, pad: 16.0, text: 13.5 };

/// How dim a control that can't be used is.
pub(crate) const DISABLED: f32 = 0.5;

/// The button of a row or a card.
pub fn clickable_btn(
    id: impl Into<SharedString>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let danger = (p.surface0, p.red);
    pill(id.into(), label, SMALL, colors(kind, danger, p), enabled, p, on_click)
}

/// The button of a page's head and of a sheet's foot.
pub fn large_btn(
    id: impl Into<SharedString>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    // Where the answer itself destroys something the button is filled, as the main one is.
    pill(id.into(), label, LARGE, colors(kind, (p.red, on_red(p)), p), enabled, p, on_click)
}

/// The words and signs on a red fill. The red is the dark or the light theme's own in a custom theme
/// too, so they don't follow the accent, as `on_accent` does.
pub(crate) fn on_red(p: &Palette) -> Rgba {
    gpui::rgba(if p.is_dark { 0x08090dff } else { 0xffffffff })
}

/// [`large_btn`] with a chevron: it opens a menu.
pub(crate) fn menu_btn(
    id: impl Into<SharedString>,
    label: &str,
    open: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let rest = if open { p.surface1 } else { p.surface0 };
    pill(id.into(), label, LARGE, (rest, p.text), true, p, on_click)
        .aria_expanded(open)
        .child(img(icons::line(Icon::ChevronDown, 10.0, p.text)).size(px(10.0)).flex_shrink_0())
}

fn colors(kind: BtnKind, danger: (Rgba, Rgba), p: &Palette) -> (Rgba, Rgba) {
    match kind {
        BtnKind::Primary => (p.accent, p.on_accent),
        BtnKind::Secondary => (p.surface0, p.text),
        BtnKind::Danger => danger,
        BtnKind::Ghost => (gpui::rgba(0x00000000), p.subtext),
    }
}

fn pill(
    id: SharedString,
    label: &str,
    size: Size,
    (bg, fg): (Rgba, Rgba),
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    // A filled button brightens under the pointer; one on the thin fill takes the thicker one.
    let filled = bg == p.accent || bg == p.red;
    let hover = p.surface1;
    let btn = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_owned())
        .flex_shrink_0()
        .h(px(size.height))
        .px(px(size.pad))
        .rounded_full()
        .bg(if enabled { bg } else { p.surface0 })
        .flex()
        .items_center()
        .justify_center()
        .gap(px(7.0))
        .whitespace_nowrap()
        .text_size(px(size.text))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if enabled { fg } else { p.muted })
        .child(label.to_owned());
    if !enabled {
        return btn.opacity(0.75);
    }
    btn.cursor(CursorStyle::PointingHand)
        .hover(move |s| if filled { s.opacity(0.9) } else { s.bg(hover) })
        .on_click(on_click)
}

/// A round button that holds only an icon. `label` is what a screen reader says for it.
#[allow(clippy::too_many_arguments, reason = "a button's, and its icon's size")]
pub(crate) fn icon_btn(
    id: impl Into<SharedString>,
    icon: Icon,
    label: &str,
    size: f32,
    open: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = p.surface1;
    div()
        .id(id.into())
        .role(Role::Button)
        .aria_label(label.to_owned())
        .size(px(size))
        .flex_shrink_0()
        .rounded_full()
        .bg(if open { p.surface1 } else { p.surface0 })
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover))
        .on_click(on_click)
        .child(img(icons::line(icon, 16.0, p.text)).size(px(16.0)))
}

/// A few choices side by side in one pill, the chosen one raised. `pick` makes the handler of the
/// choice at an index; the chosen one and a control that can't be used have none.
pub fn segmented<C: Fn(&ClickEvent, &mut Window, &mut App) + 'static>(
    id: &str,
    labels: &[impl AsRef<str>],
    chosen: Option<usize>,
    enabled: bool,
    p: &Palette,
    pick: impl Fn(usize) -> C,
) -> Div {
    let mut track = div()
        .min_w_0()
        .max_w_full()
        .p(px(3.0))
        // Half the height of one line, so it is a pill, and still round when the choices wrap.
        .rounded(px(16.0))
        .bg(p.surface0)
        .flex()
        .flex_wrap()
        .items_center()
        .when(!enabled, |d| d.opacity(DISABLED));
    for (n, label) in labels.iter().enumerate() {
        let on = chosen == Some(n);
        let choice = segment(SharedString::from(format!("{id}-{n}")), label.as_ref(), on, 13.0, 13.0, p);
        track = track.child(if enabled && !on {
            let text = p.text;
            choice.cursor(CursorStyle::PointingHand).hover(move |s| s.text_color(text)).on_click(pick(n))
        } else {
            choice
        });
    }
    track
}

/// One choice of [`segmented`], and one tab of the title bar's strip.
pub(crate) fn segment(
    id: SharedString,
    label: &str,
    on: bool,
    pad: f32,
    text: f32,
    p: &Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_owned())
        .aria_selected(on)
        .flex_shrink_0()
        .h(px(26.0))
        .px(px(pad))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .text_size(px(text))
        .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .text_color(if on { p.text } else { p.subtext })
        .when(on, |d| d.bg(p.selected).shadow(super::raised()))
        .child(label.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor, contrast};
    use gpui::WindowAppearance;

    #[test]
    fn the_words_on_red_can_be_read_whatever_the_accent_is() {
        let rgb = |color: Rgba| u32::from(color) >> 8;
        for preset in [CustomThemeColors::dark_preset(), CustomThemeColors::light_preset()] {
            for accent in ["#1e66f5", "#ffb000"] {
                let colors = CustomThemeColors { accent: accent.to_owned(), ..preset.clone() };
                let p = Palette::build(
                    ThemeFlavor::Custom,
                    AccentColor::Blue,
                    BackdropMode::Solid,
                    &colors,
                    WindowAppearance::Light,
                );
                let seen = contrast(rgb(on_red(&p)), rgb(p.red));
                assert!(seen >= 4.5, "{accent} on {}: {seen:.2}", preset.bg);
            }
        }
    }
}
