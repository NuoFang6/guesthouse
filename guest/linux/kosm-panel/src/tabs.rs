//! The pages' names in a strip, as the app's window has its tabs: the same in the Linux and the
//! Windows panel.

use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use guesthouse_ui::Palette;

/// The strip of `names`, each with whether it is the page shown; `on_pick` makes what a press on
/// the name at a place does.
pub fn strip<F>(
    about: &'static str,
    names: &[(&'static str, bool)],
    p: &Palette,
    mut on_pick: impl FnMut(usize) -> F,
) -> AnyElement
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    let mut strip = div()
        .id("panel-tabs")
        .role(gpui::Role::TabList)
        .aria_label(about)
        .h(px(30.0))
        .p(px(3.0))
        .rounded(px(8.0))
        .bg(p.surface0)
        .border_1()
        .border_color(p.border)
        .flex()
        .items_center()
        .gap(px(2.0));
    for (at, (label, active)) in names.iter().copied().enumerate() {
        let (hover_bg, hover_text) = (p.hover_bg, p.text);
        let name = div()
            .id(SharedString::from(format!("tab-{label}")))
            .role(gpui::Role::Tab)
            .aria_label(label)
            .aria_selected(active)
            .flex_shrink_0()
            .h(px(22.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .cursor(CursorStyle::PointingHand)
            .text_size(px(12.0))
            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .on_click(on_pick(at))
            .child(label);
        strip = strip.child(if active {
            name.bg(p.card_bg).text_color(p.text)
        } else {
            name.text_color(p.subtext).hover(move |s| s.bg(hover_bg).text_color(hover_text))
        });
    }
    div().flex().px(px(28.0)).pt(px(12.0)).pb(px(6.0)).child(strip).into_any_element()
}
