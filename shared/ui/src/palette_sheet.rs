//! The command palette: one field, and under it the machines, pages and commands that match.

use crate::areas::PageCx;
use crate::components::DivWhenExt;
use crate::model::{PaletteEntryVm, UiAction};
use crate::sheet::frame;
use crate::text_input::TextFieldId;
use gpui::{
    CursorStyle, Div, FontWeight, InteractiveElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, px,
};

const ROW: f32 = 38.0;

pub(crate) fn render_palette(cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let palette = &cx.model.palette;
    let mut rows = div()
        .id("pal-rows")
        .role(Role::ListBox)
        .min_h_0()
        // One height whatever is listed, so that the sheet doesn't jump as the list is narrowed.
        .h(px(336.0))
        .overflow_y_scroll()
        .track_scroll(cx.palette_scroll)
        .p(px(7.0))
        .flex()
        .flex_col();
    for (n, entry) in palette.entries.iter().enumerate() {
        rows = rows.child(row(n, entry, n == palette.selected, cx));
    }
    // The host's list comes a frame after the palette opens: "no match" is only for a search.
    if palette.entries.is_empty() && !palette.query.is_empty() {
        rows = rows.child(div().px(px(15.0)).py(px(12.0)).text_color(p.muted).child("No matching actions."));
    }
    frame("modal-palette", 540.0, cx)
        .child(div().flex_shrink_0().p(px(10.0)).border_b_1().border_color(p.rule).child(cx.text_field(
            "pal-query",
            TextFieldId::PaletteSearch,
            &palette.query,
            "Type a command or machine name",
        )))
        .child(rows)
}

fn row(n: usize, entry: &PaletteEntryVm, selected: bool, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let hover = p.surface0;
    // What it is about, and its keys where it has them.
    let about = [&entry.group, &entry.subtitle, &entry.shortcut]
        .into_iter()
        .filter(|words| !words.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ");
    div()
        .id(SharedString::from(format!("pal-item-{n}")))
        .role(Role::ListBoxOption)
        .aria_selected(selected)
        .aria_label(entry.title.clone())
        .w_full()
        .flex_shrink_0()
        .h(px(ROW))
        .px(px(15.0))
        .rounded_full()
        .flex()
        .items_center()
        .gap(px(12.0))
        .when(selected, |d| d.bg(p.surface0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if entry.enabled { p.text } else { p.muted })
                .child(entry.title.clone()),
        )
        .child(div().max_w(px(260.0)).truncate().text_size(px(12.5)).text_color(p.muted).child(about))
        .when(entry.enabled, |d| {
            d.cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(hover))
                .on_click(cx.on(UiAction::PaletteRunKey(entry.key.clone())))
        })
}
