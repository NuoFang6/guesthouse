//! The title bar: All Machines or the list of machines at its left, the machine's tabs in its
//! middle, search and the app's menu at its right, and the window's own buttons where the system
//! draws none. What a machine can be told to do is on its page, never here as well (#1049).

mod fit;

use crate::areas::{Emit, PageCx};
use crate::components::{DISABLED, DivWhenExt, icon_btn, raised, segment};
use crate::icon_tiles;
use crate::icons::{self, Icon};
use crate::local::{Local, MenuKind, TITLE_BAR};
use crate::measure::text_width;
use crate::menu::with_menu;
use crate::model::{ServiceView, TabId, UiAction};
use crate::window_buttons::{ButtonLayout, WindowButton, taken, window_buttons};
use fit::{Fit, GAP, PILL_PAD, Parts};
use gpui::{
    AnyElement, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels, Role,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, WindowControlArea, div, img, px,
};

/// A pill's and a round button's height.
const PILL: f32 = 32.0;
/// The window buttons macOS draws itself end here.
const LIGHTS: f32 = 92.0;
/// Between a round button and the next.
const STEP: f32 = 8.0;

/// What the title bar's window buttons are: which, on which side, and whether maximize shows restore.
pub struct Chrome<'a> {
    pub buttons: &'a ButtonLayout,
    pub maximized: bool,
    pub corner: Pixels,
}

/// The room inside the window: its size, less the shadow a floating Linux window draws.
pub fn content_size(window: &Window) -> (f32, f32) {
    let size = window.viewport_size();
    let (width, height) = (f32::from(size.width), f32::from(size.height));
    #[cfg(target_os = "linux")]
    if let gpui::Decorations::Client { tiling } = window.window_decorations() {
        let inset = |tiled: bool| if tiled { 0.0 } else { crate::client_frame::INSET };
        return (
            width - inset(tiling.left) - inset(tiling.right),
            height - inset(tiling.top) - inset(tiling.bottom),
        );
    }
    (width, height)
}

/// The space left of the bar's own things, and what the window's buttons take at its right.
fn sides(chrome: &Chrome, window: &Window) -> (f32, f32) {
    let taken = |count: usize| if count == 0 { 0.0 } else { taken(count) + STEP };
    if cfg!(target_os = "macos") {
        // A full-screen window has no buttons.
        return (if window.is_fullscreen() { 14.0 } else { LIGHTS }, 14.0);
    }
    if cfg!(windows) {
        return (14.0, taken(chrome.buttons.right.len()));
    }
    (14.0 + taken(chrome.buttons.left.len()), 10.0 + taken(chrome.buttons.right.len()))
}

/// The window's buttons of one side, for the systems that leave them to the app.
fn side_buttons(side: &[WindowButton], chrome: &Chrome, cx: &PageCx) -> Option<Div> {
    if side.is_empty() {
        return None;
    }
    let emit = cx.emit;
    let hook = |button: WindowButton, el: Stateful<Div>| hook(button, el, emit);
    Some(window_buttons(side, chrome.maximized, cx.p, &hook))
}

/// Windows is told what each button is, so that its own hover, such as Snap Layouts, still works.
#[cfg(not(target_os = "linux"))]
fn hook(button: WindowButton, el: Stateful<Div>, _emit: &dyn Fn() -> Emit) -> Stateful<Div> {
    el.window_control_area(match button {
        WindowButton::Minimize => WindowControlArea::Min,
        WindowButton::Maximize => WindowControlArea::Max,
        WindowButton::Close => WindowControlArea::Close,
    })
}

#[cfg(target_os = "linux")]
fn hook(button: WindowButton, el: Stateful<Div>, emit: &dyn Fn() -> Emit) -> Stateful<Div> {
    let emit = emit();
    let action = match button {
        WindowButton::Minimize => UiAction::MinimizeWindow,
        WindowButton::Maximize => UiAction::MaximizeOrRestoreWindow,
        WindowButton::Close => UiAction::CloseWindow,
    };
    el.on_click(move |_, window, cx| emit(action.clone(), window, cx))
}

/// Under all of the bar, what moves the window. What can be pressed is over it and occludes it: the
/// system takes a press on a point of it for its own, also where a button is drawn over that point.
fn drag_area() -> Div {
    let area = div().absolute().inset_0().window_control_area(WindowControlArea::Drag);
    #[cfg(target_os = "linux")]
    let area = crate::client_frame::drag_to_move(area);
    area
}

/// What the pill at the left is.
enum Pill {
    /// Goes to All Machines, or is where the window is.
    All,
    /// Lists the machines, while the machine bar is off. `None` on Settings, no machine's page.
    Switch(Option<String>),
}

/// `None` until there is a machine to go to.
fn pill(cx: &PageCx) -> Option<Pill> {
    let model = cx.model;
    if model.machines.is_empty() || !model.service.lists_machines() {
        return None;
    }
    if model.machine_bar || model.all_machines {
        return Some(Pill::All);
    }
    let shown = model.current_machine().filter(|_| !model.settings.open);
    Some(Pill::Switch(shown.map(|m| m.name.clone())))
}

/// The tabs the bar shows: a machine's, on its own pages.
fn tabs<'a>(cx: &PageCx<'a>) -> &'a [TabId] {
    let model = cx.model;
    let page = model.service == ServiceView::Ready && !model.all_machines && !model.settings.open;
    match model.current_machine() {
        Some(m) if page && m.install_view.is_none() => model.tabs(),
        _ => &[],
    }
}

/// The title bar, as wide as the window.
pub(crate) fn render_titlebar(cx: &PageCx, chrome: &Chrome, window: &Window) -> Div {
    let p = cx.p;
    let (left, right) = sides(chrome, window);
    let (pill, tabs) = (pill(cx), tabs(cx));
    let words = match &pill {
        Some(Pill::Switch(name)) => name.as_deref().unwrap_or("Machines"),
        _ => "All Machines",
    };
    let tab_words = |size: f32| -> f32 {
        // The chosen tab's words are the wide ones, and any can be chosen.
        tabs.iter().map(|tab| text_width(tab.label(), size, FontWeight::SEMIBOLD, window).ceil()).sum()
    };
    let fit = Parts {
        width: cx.room.width,
        left,
        right: right + 2.0 * PILL + STEP,
        icon: if matches!(pill, Some(Pill::Switch(_))) { 55.0 } else { PILL },
        pill: text_width(words, 13.0, FontWeight::MEDIUM, window).ceil(),
        named: matches!(pill, Some(Pill::Switch(Some(_)))),
        tabs: &tab_words,
        tab_count: tabs.len(),
    }
    .fit();

    let left_part = div()
        .relative()
        .flex_1()
        .h_full()
        .pl(px(left))
        .flex()
        .items_center()
        .children(side_buttons(&chrome.buttons.left, chrome, cx).map(|d| d.absolute().top_0().left(px(10.0))))
        .children(pill.map(|pill| match pill {
            Pill::All => all_machines(&fit, cx),
            Pill::Switch(name) => switcher(name, &fit, cx),
        }));
    // A question is answered before anything else: the palette would open under it unseen.
    let asking = cx.model.dialog.is_some();
    let right_part = div()
        .relative()
        .flex_1()
        .h_full()
        .pr(px(right))
        .flex()
        .items_center()
        .justify_end()
        .gap(px(STEP))
        .child(
            icon_btn(
                "tb-search",
                Icon::Search,
                "Search machines and commands",
                PILL,
                cx.model.palette.open,
                p,
                cx.on(UiAction::OpenPalette),
            )
            .occlude()
            .when(asking, |d| d.opacity(DISABLED).cursor(CursorStyle::Arrow)),
        )
        .child(with_menu(
            icon_btn(
                "tb-more",
                Icon::More,
                "More",
                PILL,
                cx.menu == Some(MenuKind::App),
                p,
                cx.go(Local::Menu(MenuKind::App)),
            )
            .occlude()
            .aria_expanded(cx.menu == Some(MenuKind::App)),
            PILL,
            MenuKind::App,
            cx,
        ))
        .children(side_buttons(&chrome.buttons.right, chrome, cx).map(|d| {
            let d = d.absolute().top_0().h_full();
            if cfg!(windows) { d.right_0() } else { d.right(px(10.0)) }
        }));

    div()
        .relative()
        .w_full()
        .h(px(TITLE_BAR))
        .flex_shrink_0()
        .bg(p.bar_bg)
        .border_b_1()
        .border_color(p.border)
        .when(chrome.corner > px(0.0), |d| d.rounded_t(chrome.corner))
        .flex()
        .items_center()
        .gap(px(GAP))
        .child(drag_area())
        .child(left_part)
        .children((!tabs.is_empty()).then(|| strip(tabs, &fit, cx)))
        .child(right_part)
}

/// A pill of the bar's: `on` is where the window is, or its menu is open.
fn bar_pill(id: &'static str, label: &str, on: bool, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let hover = p.surface1;
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_owned())
        .occlude()
        .relative()
        .flex_shrink_0()
        .h(px(PILL))
        .rounded_full()
        .bg(if on { p.selected } else { p.surface0 })
        .when(on, |d| d.shadow(raised()))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(7.0))
        .whitespace_nowrap()
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .cursor(CursorStyle::PointingHand)
        .when(!on, |d| d.hover(move |s| s.bg(hover)))
}

fn all_machines(fit: &Fit, cx: &PageCx) -> AnyElement {
    let on = cx.model.all_machines && !cx.model.settings.open;
    let pill = bar_pill("tb-all", "All Machines", on, cx).on_click(cx.on(UiAction::ShowAllMachines(!on)));
    if fit.words {
        pill.px(px(PILL_PAD)).child("All Machines").into_any_element()
    } else {
        pill.w(px(PILL))
            .child(img(icons::line(Icon::Machines, 16.0, cx.p.text)).size(px(16.0)))
            .into_any_element()
    }
}

fn switcher(name: Option<String>, fit: &Fit, cx: &PageCx) -> AnyElement {
    let p = cx.p;
    let open = cx.menu == Some(MenuKind::Switch);
    let label = name.as_ref().map_or("Switch machine".into(), |name| format!("Switch machine, now {name}"));
    let pill = bar_pill("tb-switch", &label, false, cx)
        .aria_expanded(open)
        .when(open, |d| d.bg(p.surface1))
        .on_click(cx.go(Local::Menu(MenuKind::Switch)));
    let icon = cx.model.current_machine().filter(|_| name.is_some() && !fit.words).map(|m| m.icon);
    let pill = match (fit.words, icon) {
        (true, _) => pill
            .pl(px(PILL_PAD))
            .pr(px(11.0))
            .child(div().max_w(px(fit.name)).truncate().child(name.unwrap_or_else(|| "Machines".into()))),
        (false, Some(icon)) => {
            pill.pl(px(4.0)).pr(px(9.0)).child(img(icon_tiles::round(icon, 24.0)).size(px(24.0)))
        }
        (false, None) => {
            pill.px(px(9.0)).child(img(icons::line(Icon::Machines, 16.0, p.text)).size(px(16.0)))
        }
    };
    let pill = pill.child(img(icons::line(Icon::ChevronDown, 10.0, p.text)).size(px(10.0)).flex_shrink_0());
    with_menu(pill, PILL, MenuKind::Switch, cx).into_any_element()
}

/// The machine's tabs, the one that shows raised.
fn strip(tabs: &[TabId], fit: &Fit, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let shown = cx.model.shown_tab();
    let mut strip = div()
        .id("tabs-strip")
        .role(Role::TabList)
        .occlude()
        .when(fit.scrolls, |d| d.min_w_0().overflow_x_scroll())
        .when(!fit.scrolls, |d| d.flex_shrink_0())
        .p(px(3.0))
        .rounded_full()
        .bg(p.surface0)
        .flex()
        .items_center();
    for &tab in tabs {
        let on = tab == shown;
        let id = SharedString::from(format!("tab-{}", tab.label()));
        let text = p.text;
        strip = strip.child(
            segment(id, tab.label(), on, fit.tab_pad, fit.tab_text, p)
                .role(Role::Tab)
                .cursor(CursorStyle::PointingHand)
                .when(!on, |d| d.hover(move |s| s.text_color(text)))
                .on_click(cx.on(UiAction::SelectTab(tab))),
        );
    }
    strip
}
