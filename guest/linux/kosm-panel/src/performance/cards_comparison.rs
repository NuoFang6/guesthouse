//! GPUI rendering for the Performance page's Comparison card, horizontal bars and per-API Driver
//! history card.

use super::cards::{PickApi, section_head};
use super::chart::{Bar, BarKind, Comparison, DeltaTone, DriverHistoryRow};
use crate::monitor::model::Api;
use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Rgba, Role, SharedString,
    StatefulInteractiveElement, Styled, div, px, relative,
};
use guesthouse_ui::Palette;
use guesthouse_ui::components::segmented;
use guesthouse_ui::setup::{caption, card};

const BAR_HEIGHT: f32 = 12.0;
const FPS_COL_MIN_WIDTH: f32 = 74.0;
/// Share of the accent colour blended with the quiet reference fill for earlier-chip bars so they
/// sit visibly between "This Mac" and reference bars in both light and dark themes.
const EARLIER_ACCENT_SHARE: f32 = 0.55;

fn earlier_bar_color(p: &Palette) -> Rgba {
    let mix = |a: f32, b: f32| a * EARLIER_ACCENT_SHARE + b * (1.0 - EARLIER_ACCENT_SHARE);
    Rgba {
        r: mix(p.accent.r, p.share_other.r),
        g: mix(p.accent.g, p.share_other.g),
        b: mix(p.accent.b, p.share_other.b),
        a: 1.0,
    }
}

/// Comparison card: horizontal bars from 0, best first, with optional API selector when GravityMark
/// is not showing one, reference caption and Driver history card below.
pub(super) fn comparison_section(
    api: Api,
    cmp: &Comparison,
    selector: Option<(&[Api], PickApi)>,
    p: &Palette,
) -> AnyElement {
    let right = match selector {
        Some((apis, on_pick)) if apis.len() > 1 => {
            let labels: Vec<&'static str> = apis.iter().map(|a| a.label()).collect();
            let chosen = apis.iter().position(|&a| a == api);
            Some(segmented("cmp-api", &labels, chosen, true, p, |idx| on_pick(apis[idx])).into_any_element())
        }
        _ => Some(div().text_size(px(12.0)).text_color(p.muted).child(api.label()).into_any_element()),
    };

    let mut rows: Vec<Div> = Vec::new();
    if !cmp.bars.is_empty() {
        let mut list = div()
            .id("perf-cmp-bars")
            .role(Role::List)
            .aria_label(format!("{} comparison", api.label()))
            .w_full()
            .min_w_0()
            .px(px(14.0))
            .py(px(12.0))
            .flex()
            .flex_col()
            .gap(px(12.0));
        for (index, bar) in cmp.bars.iter().enumerate() {
            list = list.child(bar_item(index, bar, p));
        }
        rows.push(div().w_full().child(list));
    }
    if let Some(msg) = &cmp.message {
        rows.push(
            div()
                .min_w_0()
                .px(px(14.0))
                .py(px(11.0))
                .text_size(px(12.0))
                .text_color(p.subtext)
                .child(msg.clone()),
        );
    }

    let mut body = div().w_full().min_w_0().flex().flex_col().gap(px(6.0)).child(card(rows, p));
    if let Some(cap) = &cmp.caption {
        body = body.child(caption(cap, p));
    }
    if !cmp.driver_history.is_empty() {
        body = body.child(driver_history_section(&cmp.driver_history, p));
    }
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(section_head("perf-cmp-heading", "Comparison", right, p))
        .child(body)
        .into_any_element()
}

fn bar_item(index: usize, bar: &Bar, p: &Palette) -> impl IntoElement {
    let fill_color = match bar.kind {
        BarKind::ThisMac => p.accent,
        BarKind::Earlier => earlier_bar_color(p),
        BarKind::Reference => p.share_other,
    };
    let weight = match bar.kind {
        BarKind::ThisMac => FontWeight::SEMIBOLD,
        BarKind::Earlier | BarKind::Reference => FontWeight::MEDIUM,
    };
    let mut track = div()
        .flex_1()
        .min_w_0()
        .h(px(BAR_HEIGHT))
        .rounded(px(BAR_HEIGHT / 2.0))
        .bg(p.surface0)
        .overflow_hidden();
    if bar.share > 0.0 {
        track = track.child(
            div().h_full().min_w(px(3.0)).rounded(px(BAR_HEIGHT / 2.0)).bg(fill_color).w(relative(bar.share)),
        );
    }

    let mut item = div()
        .id(SharedString::from(format!("perf-bar-{index}")))
        .role(Role::ListItem)
        .aria_label(bar.accessible_text.clone())
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .min_w_0()
                .text_size(px(12.5))
                .font_weight(weight)
                .text_color(p.text)
                .child(bar.label.clone()),
        )
        .child(
            div().w_full().flex().items_center().gap(px(10.0)).child(track).child(
                div()
                    .min_w(px(FPS_COL_MIN_WIDTH))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_right()
                    .text_size(px(12.5))
                    .font_weight(weight)
                    .text_color(p.text)
                    .child(bar.fps_text.clone()),
            ),
        );
    if !bar.details.is_empty() {
        item = item.child(div().min_w_0().text_size(px(11.5)).text_color(p.muted).child(bar.details.clone()));
    }
    if let Some(note) = &bar.note {
        item = item.child(div().min_w_0().text_size(px(11.5)).text_color(p.subtext).child(note.clone()));
    }
    item
}

fn driver_history_section(rows: &[DriverHistoryRow], p: &Palette) -> Div {
    let row_divs: Vec<Div> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let delta = row.delta.as_ref().map(|change| {
                let (color, weight) = match change.tone {
                    DeltaTone::Green => (p.green, FontWeight::SEMIBOLD),
                    DeltaTone::Amber => (p.amber, FontWeight::SEMIBOLD),
                    DeltaTone::Grey => (p.subtext, FontWeight::NORMAL),
                };
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_size(px(12.0))
                    .font_weight(weight)
                    .text_color(color)
                    .child(change.text.clone())
            });
            let item = div()
                .id(SharedString::from(format!("perf-driver-history-{index}")))
                .role(Role::ListItem)
                .aria_label(row.accessible_text.clone())
                .w_full()
                .px(px(14.0))
                .py(px(9.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(12.0))
                .gap_y(px(2.0))
                .child(div().min_w_0().text_size(px(12.5)).text_color(p.text).child(row.text.clone()))
                .children(delta);
            div().w_full().child(item)
        })
        .collect();

    div()
        .w_full()
        .min_w_0()
        .pt(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(section_head("perf-driver-history-heading", "Driver history", None, p))
        .child(
            div()
                .id("perf-driver-history-list")
                .role(Role::List)
                .aria_label("Driver history")
                .child(card(row_divs, p)),
        )
}
