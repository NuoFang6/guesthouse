//! Overview's 1px hairline Resources strip: what a running machine takes of this PC now
//! (processor, memory, storage, and graphics card). Calm single-accent bars: a guest holding its
//! allotted memory is normal, not a fault.

use crate::components::{DivWhenExt, eyebrow, monolith, monolith_cell};
use crate::model::UseRowVm;
use crate::theme::{Palette, monospace_family};
use gpui::{Div, FontWeight, ParentElement, Styled, div, px, relative};

const BAR_HEIGHT: f32 = 4.0;

fn bar(percent: u8, p: &Palette) -> Div {
    let full = percent.min(100);
    div()
        .w_full()
        .h(px(BAR_HEIGHT))
        .rounded_full()
        .bg(p.rule)
        .overflow_hidden()
        .child(div().h_full().w(relative(f32::from(full) / 100.0)).rounded_full().bg(p.accent))
}

pub fn render_use(rows: &[UseRowVm], p: &Palette) -> Div {
    let mut strip = monolith(p).flex_wrap();
    for (idx, row) in rows.iter().enumerate() {
        let mut cell = monolith_cell(p)
            .flex_1()
            .min_w(px(170.0))
            .when(idx > 0, |d| d.border_l_1().border_color(p.rule))
            .gap(px(6.0))
            .child(eyebrow(&row.label, p.muted))
            .child(
                div()
                    .font_family(monospace_family())
                    .text_size(px(14.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.text)
                    .child(row.value.clone()),
            );
        if let Some(percent) = row.percent {
            cell = cell.child(bar(percent, p));
        }
        if !row.note.is_empty() {
            cell = cell.child(div().text_size(px(11.0)).text_color(p.muted).child(row.note.clone()));
        }
        strip = strip.child(cell);
    }
    strip
}
