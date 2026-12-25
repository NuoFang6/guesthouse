//! GPUI rendering for the Performance page's top sections and bottom actions: machine heading,
//! Graphics APIs card, GravityMark benchmark card (including "Run all" and the pause between runs),
//! and the Copy/Forget buttons. Comparison and Driver history live in `cards_comparison.rs`.

use super::format::{self, ApiRow, Heading, PillTone};
use super::model::{Guest, Preset};
use crate::monitor::model::Api;
use gpui::{
    AnyElement, App, ClickEvent, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Rgba, Role,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px, relative,
};
use guesthouse_ui::Palette;
use guesthouse_ui::components::{BtnKind, clickable_btn, pill_badge, segmented};
use guesthouse_ui::setup::{NoticeKind, card, notice_banner, plain_row};

/// Click handler signature used by buttons and segmented choices on the page.
pub(super) type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
/// Factory producing an API-selection click handler for `segmented`.
pub(super) type PickApi = Box<dyn Fn(Api) -> OnClick>;

/// Minimum row height in the Graphics APIs card so rows do not jump while probing finishes.
const API_ROW_MIN_HEIGHT: f32 = 58.0;
const PROGRESS_HEIGHT: f32 = 8.0;

/// What the GravityMark card renders right now.
pub(super) enum GravityMarkView<'a> {
    Searching,
    NotInstalled,
    Probing,
    NoRunnableApi { reason: String },
    Ready { apis: &'a [Api], chosen: Api, probing: bool },
    Starting { apis: &'a [Api], chosen: Api },
    Waiting { apis: &'a [Api], chosen: Api, status: String },
    Running { apis: &'a [Api], api: Api, status: String, elapsed_secs: f32 },
}

pub(super) fn section_head(id: &'static str, title: &str, right: Option<AnyElement>, p: &Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .px(px(2.0))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .id(SharedString::from(id))
                .role(Role::Heading)
                .aria_level(2)
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.subtext)
                .child(title.to_owned()),
        )
        .children(right)
}

fn pill_colors(tone: PillTone, p: &Palette) -> (Rgba, Rgba) {
    match tone {
        PillTone::Green => (p.green, p.green_bg),
        PillTone::Amber => (p.amber, p.amber_bg),
        PillTone::Grey => (p.subtext, p.surface1),
        PillTone::Red => (p.red, p.red_bg),
    }
}

/// Top heading: the chip name (or why it is missing) and the one-line guest summary.
pub(super) fn heading(h: &Heading, p: &Palette) -> AnyElement {
    let mut col = div().w_full().min_w_0().pt(px(4.0)).flex().flex_col().gap(px(4.0)).child(
        div()
            .id("perf-heading")
            .role(Role::Heading)
            .aria_level(1)
            .min_w_0()
            .text_size(px(22.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text)
            .child(h.title.clone()),
    );
    if !h.subtitle.is_empty() {
        col = col.child(div().min_w_0().text_size(px(13.0)).text_color(p.subtext).child(h.subtitle.clone()));
    }
    col.into_any_element()
}

/// Graphics APIs card: one row per API in `APIS` order.
pub(super) fn apis_section(rows: &[ApiRow], p: &Palette) -> AnyElement {
    let row_divs: Vec<Div> = rows
        .iter()
        .map(|row| {
            let mut left = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(row.title),
                )
                .child(div().min_w_0().text_size(px(12.0)).text_color(p.subtext).child(row.detail.clone()));
            if let Some(note) = &row.note {
                left =
                    left.child(div().min_w_0().text_size(px(11.5)).text_color(p.muted).child(note.clone()));
            }

            let mut right_top = div().flex().items_center().gap(px(8.0));
            if let Some(fps) = &row.fps {
                right_top = right_top.child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(fps.clone()),
                );
            }
            if let Some((word, tone)) = &row.pill {
                let (fg, bg) = pill_colors(*tone, p);
                right_top = right_top.child(pill_badge(word, fg, bg, true));
            }
            let has_right = row.fps.is_some() || row.pill.is_some() || row.version.is_some();
            let right = has_right.then(|| {
                let mut col = div().flex_shrink_0().flex().flex_col().items_end().gap(px(3.0));
                if row.fps.is_some() || row.pill.is_some() {
                    col = col.child(right_top);
                }
                if let Some(ver) = &row.version {
                    col = col.child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(11.5))
                            .text_color(p.subtext)
                            .child(ver.clone()),
                    );
                }
                col
            });

            let item = div()
                .id(SharedString::from(format!("perf-api-{}", row.title)))
                .role(Role::ListItem)
                .aria_label(row.accessible_text.clone())
                .w_full()
                .min_h(px(API_ROW_MIN_HEIGHT))
                .px(px(14.0))
                .py(px(11.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(left)
                .children(right);
            div().w_full().child(item)
        })
        .collect();

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(section_head("perf-apis-heading", "Graphics APIs", None, p))
        .child(
            div().id("perf-apis-list").role(Role::List).aria_label("Graphics APIs").child(card(row_divs, p)),
        )
        .into_any_element()
}

/// Click handlers for the GravityMark card.
pub(super) struct GravityMarkActions {
    pub open_site: OnClick,
    pub pick_api: PickApi,
    pub run: OnClick,
    pub run_all: OnClick,
    pub stop: OnClick,
}

fn disabled_picker(apis: &[Api], chosen: Api, p: &Palette) -> Div {
    let labels: Vec<&'static str> = apis.iter().map(|api| api.label()).collect();
    let chosen_index = apis.iter().position(|&api| api == chosen);
    segmented("gm-api", &labels, chosen_index, false, p, |_| {
        Box::new(|_: &ClickEvent, _: &mut Window, _: &mut App| {}) as OnClick
    })
}

/// GravityMark card: install prompt or API picker, preset line, Run / Run all / Stop and live
/// elapsed bar.
pub(super) fn gravitymark_section(
    state: GravityMarkView<'_>,
    run_info: Option<&str>,
    warning: Option<&str>,
    p: &Palette,
    actions: GravityMarkActions,
) -> AnyElement {
    let mut rows: Vec<Div> = Vec::new();
    match state {
        GravityMarkView::Searching => {
            rows.push(plain_row("GravityMark", Some("Looking for GravityMark…"), None, p));
        }
        GravityMarkView::NotInstalled => {
            let btn = clickable_btn(
                "gm-open-website",
                "Open the website",
                BtnKind::Secondary,
                true,
                p,
                actions.open_site,
            );
            rows.push(plain_row(
                "GravityMark",
                Some(
                    "GravityMark isn't installed in this machine. It is Tellusim's free benchmark, and \
                     Kosmodrom starts your copy of it.",
                ),
                Some(btn.into_any_element()),
                p,
            ));
            rows.push(
                div()
                    .min_w_0()
                    .px(px(14.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(p.muted)
                    .child(format::install_hint(Guest::HERE)),
            );
        }
        GravityMarkView::Probing => {
            rows.push(plain_row(
                "GravityMark",
                Some("Asking the driver which graphics APIs work here…"),
                None,
                p,
            ));
        }
        GravityMarkView::NoRunnableApi { reason } => {
            rows.push(plain_row("GravityMark", Some(&reason), None, p));
        }
        GravityMarkView::Ready { apis, chosen, probing } => {
            let labels: Vec<&'static str> = apis.iter().map(|api| api.label()).collect();
            let chosen_index = apis.iter().position(|&api| api == chosen);
            let picker =
                segmented("gm-api", &labels, chosen_index, !probing, p, |idx| (actions.pick_api)(apis[idx]));
            let mut btns = div().flex().flex_wrap().items_center().gap(px(8.0)).max_w_full();
            if apis.len() > 1 {
                btns = btns.child(clickable_btn(
                    "gm-run-all",
                    "Run all",
                    BtnKind::Secondary,
                    !probing,
                    p,
                    actions.run_all,
                ));
            }
            btns = btns.child(clickable_btn("gm-run", "Run", BtnKind::Primary, !probing, p, actions.run));
            rows.push(controls_row(picker, btns.into_any_element(), apis.len() > 1, p));
        }
        GravityMarkView::Starting { apis, chosen } => {
            let picker = disabled_picker(apis, chosen, p);
            let starting =
                clickable_btn("gm-starting", "Starting…", BtnKind::Secondary, false, p, |_, _, _| {});
            rows.push(controls_row(picker, starting.into_any_element(), apis.len() > 1, p));
        }
        GravityMarkView::Waiting { apis, chosen, status } => {
            let picker = disabled_picker(apis, chosen, p);
            let stop_btn = clickable_btn("gm-stop", "Stop", BtnKind::Secondary, true, p, actions.stop);
            rows.push(controls_row(picker, stop_btn.into_any_element(), apis.len() > 1, p));
            rows.push(
                div()
                    .min_w_0()
                    .px(px(14.0))
                    .py(px(11.0))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.subtext)
                    .child(status),
            );
        }
        GravityMarkView::Running { apis, api, status, elapsed_secs } => {
            let picker = disabled_picker(apis, api, p);
            let stop_btn = clickable_btn("gm-stop", "Stop", BtnKind::Secondary, true, p, actions.stop);
            rows.push(controls_row(picker, stop_btn.into_any_element(), apis.len() > 1, p));

            let secs = elapsed_secs.max(0.0).floor() as u64;
            let elapsed = format::elapsed_text(secs);
            let share = format::progress_share(elapsed_secs);
            let pct = (f64::from(share) * 100.0).round();
            let track = div()
                .id("gm-progress")
                .role(Role::ProgressIndicator)
                .aria_label(format!("{status}, {elapsed} elapsed"))
                .aria_min_numeric_value(0.0)
                .aria_max_numeric_value(100.0)
                .aria_numeric_value(pct)
                .w_full()
                .h(px(PROGRESS_HEIGHT))
                .rounded_full()
                .bg(p.surface0)
                .overflow_hidden()
                .child(div().h_full().rounded_full().bg(p.accent).w(relative(share)));
            rows.push(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(14.0))
                    .py(px(11.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text)
                                    .child(status),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(elapsed),
                            ),
                    )
                    .child(track),
            );
        }
    }

    if let Some(info) = run_info {
        rows.push(
            div()
                .min_w_0()
                .px(px(14.0))
                .py(px(10.0))
                .text_size(px(12.0))
                .text_color(p.subtext)
                .child(info.to_owned()),
        );
    }

    let mut section = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(section_head("perf-gm-heading", "GravityMark", None, p))
        .child(card(rows, p));
    if let Some(why) = warning {
        section = section.child(notice_banner(NoticeKind::Warning, None, why, p));
    }
    section.into_any_element()
}

fn controls_row(picker: Div, action: AnyElement, multiple_apis: bool, p: &Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .px(px(14.0))
        .py(px(11.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(10.0))
                .gap_y(px(8.0))
                .child(picker)
                .child(action),
        )
        .child(
            div()
                .min_w_0()
                .text_size(px(12.0))
                .text_color(p.subtext)
                .child(format::preset_text(Preset::STANDARD, multiple_apis)),
        )
}

/// Secondary buttons below the Comparison section: optional "Forget my results" (confirming once)
/// and "Copy results" beside it (showing "Copied." in its place for two seconds after a click).
pub(super) fn bottom_actions(
    forget: Option<(bool, bool, OnClick)>,
    can_copy: bool,
    copied: bool,
    on_copy: OnClick,
    p: &Palette,
) -> AnyElement {
    let mut row = div().w_full().flex().flex_wrap().items_center().gap(px(8.0));
    if let Some((confirm, enabled, on_forget)) = forget {
        let label = if confirm { "Really forget?" } else { "Forget my results" };
        row = row.child(clickable_btn("perf-forget", label, BtnKind::Secondary, enabled, p, on_forget));
    }
    let copy_label = if copied { "Copied." } else { "Copy results" };
    row = row.child(clickable_btn("perf-copy", copy_label, BtnKind::Secondary, can_copy, p, on_copy));
    row.into_any_element()
}
