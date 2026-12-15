//! Architectural 48px draggable titlebar with brand + All Machines pill, numbered pill tabs,
//! `Ctrl+K` search, `···` menu, and native OS window controls (zero duplicate VM action buttons
//! per #1049).

mod fit;

use crate::components::DivWhenExt;
use crate::model::{AppModel, UiAction};
use crate::theme::{Palette, monospace_family};
use crate::window_buttons::{ButtonLayout, WindowButton, window_buttons};
use gpui::{
    ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, WindowControlArea, div, px,
};

use fit::{DRAG_GAP, DRAG_GAP_TIGHT, GAP, GAP_TIGHT, SQUARE, TAB_ROW_HEIGHT};

const TITLEBAR_HEIGHT: f32 = 48.0;

#[cfg(windows)]
const APP_BUTTONS_ON_WINDOWS: bool = false;

/// What the titlebar's buttons are: which, on which side, and whether maximize shows restore.
pub struct Chrome<'a> {
    pub buttons: &'a ButtonLayout,
    pub maximized: bool,
    pub corner: gpui::Pixels,
    pub width: f32,
}

/// The width the titlebar has: the window's, less the shadow a floating Linux window draws.
pub fn content_width(window: &gpui::Window) -> f32 {
    let width = f32::from(window.viewport_size().width);
    #[cfg(target_os = "linux")]
    if let gpui::Decorations::Client { tiling } = window.window_decorations() {
        let inset = crate::client_frame::INSET;
        return width - if tiling.left { 0.0 } else { inset } - if tiling.right { 0.0 } else { inset };
    }
    width
}

/// Distance from the window's right edge to the `···` menu button.
pub fn actions_right_inset(chrome: &Chrome) -> gpui::Pixels {
    #[cfg(windows)]
    if !APP_BUTTONS_ON_WINDOWS {
        return px(6.0 + 3.0 * 46.0);
    }
    match chrome.buttons.right.len() {
        0 => px(12.0),
        n => px(10.0 + n as f32 * 32.0 + (n as f32 - 1.0) * 4.0 + 6.0),
    }
}

fn side_buttons(
    side: &[WindowButton],
    chrome: &Chrome,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Option<Div> {
    if side.is_empty() {
        return None;
    }
    #[cfg(not(target_os = "linux"))]
    let hook = |button: WindowButton, el: StatefulDiv| {
        let _ = emit_clone;
        el.window_control_area(match button {
            WindowButton::Minimize => WindowControlArea::Min,
            WindowButton::Maximize => WindowControlArea::Max,
            WindowButton::Close => WindowControlArea::Close,
        })
    };
    #[cfg(target_os = "linux")]
    let hook = |button: WindowButton, el: gpui::Stateful<Div>| {
        let emit = emit_clone();
        let action = match button {
            WindowButton::Minimize => UiAction::MinimizeWindow,
            WindowButton::Maximize => UiAction::MaximizeOrRestoreWindow,
            WindowButton::Close => UiAction::CloseWindow,
        };
        el.on_click(move |_, w, cx| emit(action.clone(), w, cx))
    };
    Some(window_buttons(side, chrome.maximized, p, &hook))
}

#[cfg(windows)]
fn win_caption_btn(
    id: &'static str,
    label: &'static str,
    area: WindowControlArea,
    is_close: bool,
    p: &Palette,
) -> StatefulDiv {
    let hover_bg = if is_close { gpui::rgba(0xe81123ff) } else { p.hover_bg };
    let hover_fg = if is_close { gpui::rgba(0xffffffff) } else { p.text };

    div()
        .id(id)
        .window_control_area(area)
        .w(px(46.0))
        .h(px(TITLEBAR_HEIGHT - 1.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::PointingHand)
        .text_size(px(12.5))
        .text_color(p.subtext)
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .child(label)
}

#[cfg(not(target_os = "linux"))]
type StatefulDiv = gpui::Stateful<Div>;

/// Builds the full-width architectural top titlebar with native OS window controls.
pub fn render_titlebar(
    model: &AppModel,
    fleet_open: bool,
    p: &Palette,
    chrome: &Chrome,
    on_toggle_fleet: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    on_select_tab: impl Fn(crate::model::TabId, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let current = model.current_machine();
    let e_toggle = emit_clone();
    let e_search = emit_clone();
    let e_more = emit_clone();

    #[cfg(windows)]
    let left_buttons =
        APP_BUTTONS_ON_WINDOWS.then(|| side_buttons(&chrome.buttons.left, chrome, p, emit_clone)).flatten();
    #[cfg(target_os = "linux")]
    let left_buttons = side_buttons(&chrome.buttons.left, chrome, p, emit_clone);
    #[cfg(target_os = "macos")]
    let left_buttons: Option<Div> = None;

    let fit = fit::fit(model, chrome, left_buttons.is_some());
    let gap = if fit.tight { GAP_TIGHT } else { GAP };
    let running = model.running_count();
    let hover_bg = p.hover_bg;

    let mut brand =
        div().flex().items_center().gap(px(8.0)).h_full().window_control_area(WindowControlArea::Drag).child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text)
                .child(fit::brand(current.map(|m| &m.status))),
        );

    if !model.title_version.is_empty() && !fit.tight {
        brand = brand.child(
            div()
                .px(px(7.0))
                .py(px(2.0))
                .rounded_full()
                .bg(p.surface0)
                .border_1()
                .border_color(p.rule)
                .font_family(monospace_family())
                .text_size(px(10.5))
                .text_color(p.muted)
                .child(model.title_version.clone()),
        );
    }
    #[cfg(target_os = "linux")]
    let brand = crate::client_frame::drag_to_move(brand);

    let running_pill = (!model.machines.is_empty()).then(|| {
        let pill_label = if fleet_open {
            "All Machines".to_owned()
        } else if running > 0 {
            format!("{running} Running")
        } else {
            "All Machines".to_owned()
        };
        div()
            .id("tb-fleet-pill")
            .h(px(28.0))
            .px(px(10.0))
            .rounded_full()
            .bg(if fleet_open { p.accent_bg } else { p.surface0 })
            .border_1()
            .border_color(if fleet_open { p.hot } else { p.rule })
            .cursor(CursorStyle::PointingHand)
            .hover(move |s| s.bg(hover_bg))
            .on_click(on_toggle_fleet)
            .flex()
            .items_center()
            .gap(px(6.0))
            .when(running > 0, |d| d.child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(p.green)))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if fleet_open { p.accent } else { p.text })
                    .child(pill_label),
            )
    });

    let left_group = div()
        .h_full()
        .flex_shrink_0()
        .pl(px(if cfg!(target_os = "macos") { 76.0 } else { 12.0 }))
        .pr(px(10.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .children(left_buttons)
        .child(
            div()
                .id("toggle-sidebar")
                .w(px(28.0))
                .h(px(28.0))
                .rounded(px(7.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::PointingHand)
                .text_size(px(13.0))
                .text_color(p.subtext)
                .hover(move |s| s.bg(hover_bg).text_color(p.text))
                .on_click(move |_, w, cx| e_toggle(UiAction::ToggleSidebar, w, cx))
                .child("◧"),
        )
        .child(brand)
        .children(running_pill);

    // Numbered pill tab strip (`01 Overview`, `02 Sharing`, ...)
    let mut tabs_strip = div()
        .id("tabs-strip")
        .when(fit.tab_row, |d| d.min_w_0().max_w_full().overflow_x_scroll())
        .when(!fit.tab_row, |d| d.flex_shrink_0())
        .h(px(32.0))
        .p(px(3.0))
        .rounded_full()
        .bg(p.main_bg)
        .border_1()
        .border_color(p.rule)
        .flex()
        .items_center()
        .gap(px(2.0));

    let shown = model.shown_tab();
    for (idx, &tab) in model.tabs().iter().enumerate() {
        let active = !fleet_open && shown == tab;
        let pick = on_select_tab.clone();
        let pad = if fit.tight && !fit.tab_row { fit::TAB_PAD_TIGHT } else { fit::TAB_PAD };
        tabs_strip = tabs_strip.child(
            div()
                .id(SharedString::from(format!("tab-{}", tab.label())))
                .flex_shrink_0()
                .h(px(24.0))
                .px(px(pad))
                .rounded_full()
                .flex()
                .items_center()
                .gap(px(5.0))
                .cursor(CursorStyle::PointingHand)
                .when(active, |d| d.bg(p.card_bg).border_1().border_color(p.border_strong))
                .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(move |_, w, cx| pick(tab, w, cx))
                .when(!fit.tight, |d| {
                    d.child(
                        div()
                            .font_family(monospace_family())
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if active { p.accent } else { p.muted })
                            .child(format!("{:02}", idx + 1)),
                    )
                })
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                        .text_color(if active { p.text } else { p.subtext })
                        .child(tab.label()),
                ),
        );
    }

    let search_pill = div()
        .id("ctrl-k-pill")
        .h(px(28.0))
        .px(px(11.0))
        .rounded_full()
        .bg(p.surface0)
        .border_1()
        .border_color(p.rule)
        .cursor(CursorStyle::PointingHand)
        .flex()
        .items_center()
        .gap(px(8.0))
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, w, cx| e_search(UiAction::OpenPalette, w, cx));
    let search_pill = if fit.tight {
        search_pill.w(px(SQUARE)).px_0().justify_center().child(search_icon(p))
    } else {
        search_pill.child(div().text_size(px(12.0)).text_color(p.subtext).child("Search")).child(
            div()
                .font_family(monospace_family())
                .text_size(px(10.5))
                .text_color(p.muted)
                .child(if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl+K" }),
        )
    };

    // Right actions: strictly Search + More (`···`), ZERO duplicated Start/Stop/Screen buttons (#1049)
    let mut right_actions = div().flex().items_center().gap(px(gap)).child(search_pill);
    if current.is_some() || model.areas.dialogs.menu {
        right_actions = right_actions.child(
            div()
                .id("tb-more")
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .bg(if model.more_menu_open { p.surface1 } else { p.surface0 })
                .border_1()
                .border_color(p.rule)
                .cursor(CursorStyle::PointingHand)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(p.text)
                .on_click(move |_, w, cx| e_more(UiAction::ToggleMoreMenu, w, cx))
                .child("···"),
        );
    }

    #[cfg(windows)]
    let caption_group = if APP_BUTTONS_ON_WINDOWS {
        side_buttons(&chrome.buttons.right, chrome, p, emit_clone).map(|d| d.ml(px(10.0)).mr(px(6.0)))
    } else {
        Some(
            div()
                .h_full()
                .flex()
                .items_center()
                .ml(px(8.0))
                .border_l_1()
                .border_color(p.rule)
                .child(win_caption_btn("win-min", "—", WindowControlArea::Min, false, p))
                .child(win_caption_btn("win-max", "□", WindowControlArea::Max, false, p))
                .child(win_caption_btn("win-close", "×", WindowControlArea::Close, true, p)),
        )
    };
    #[cfg(not(windows))]
    let caption_group =
        side_buttons(&chrome.buttons.right, chrome, p, emit_clone).map(|d| d.ml(px(10.0)).mr(px(6.0)));
    let right_edge = if caption_group.is_none() { px(12.0) } else { px(0.0) };

    let drag_gap = if fit.tight { DRAG_GAP_TIGHT } else { DRAG_GAP };
    let left_drag = div().flex_1().min_w(px(drag_gap)).h_full().window_control_area(WindowControlArea::Drag);
    let right_drag = div().flex_1().min_w(px(drag_gap)).h_full().window_control_area(WindowControlArea::Drag);
    #[cfg(target_os = "linux")]
    let left_drag = crate::client_frame::drag_to_move(left_drag);
    #[cfg(target_os = "linux")]
    let right_drag = crate::client_frame::drag_to_move(right_drag);

    let actions_group = div()
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .pr(right_edge)
        .child(right_actions)
        .children(caption_group);

    let mut top_row = div().w_full().h(px(TITLEBAR_HEIGHT - 1.0)).flex().items_center().child(left_group);
    let row_tabs = if fit.tab_row {
        top_row = top_row.child(left_drag).child(actions_group);
        Some(tabs_strip)
    } else {
        top_row = top_row.child(left_drag).child(tabs_strip).child(right_drag).child(actions_group);
        None
    };

    let height = if fit.tab_row { TITLEBAR_HEIGHT + TAB_ROW_HEIGHT } else { TITLEBAR_HEIGHT };
    let mut bar = div()
        .w_full()
        .h(px(height))
        .bg(p.sidebar_bg)
        .border_b_1()
        .border_color(p.rule)
        .when(chrome.corner > px(0.), |d| d.rounded_t(chrome.corner))
        .flex()
        .flex_col()
        .child(top_row);

    if let Some(tabs_strip) = row_tabs {
        let row_drag =
            div().flex_1().min_w(px(DRAG_GAP)).h_full().window_control_area(WindowControlArea::Drag);
        #[cfg(target_os = "linux")]
        let row_drag = crate::client_frame::drag_to_move(row_drag);
        bar = bar.child(
            div()
                .w_full()
                .h(px(TAB_ROW_HEIGHT))
                .px(px(14.0))
                .pb(px(6.0))
                .flex()
                .items_center()
                .child(tabs_strip)
                .child(row_drag),
        );
    }
    bar
}

fn search_icon(p: &Palette) -> Div {
    div()
        .relative()
        .size(px(13.0))
        .child(
            div().absolute().top_0().left_0().size(px(9.5)).rounded_full().border_1().border_color(p.subtext),
        )
        .child(div().absolute().top(px(8.0)).left(px(8.0)).size(px(2.5)).rounded(px(1.0)).bg(p.subtext))
        .child(div().absolute().top(px(9.5)).left(px(9.5)).size(px(2.5)).rounded(px(1.0)).bg(p.subtext))
}
