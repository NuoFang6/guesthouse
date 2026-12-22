//! The New Machine and first run area, drawn: its sheet. One shows at a time: a recipe's text, then
//! first-run setup (`new_machine_view/setup.rs`), then New Machine, whose first step is the kinds and
//! whose second the details (`new_machine_view/details.rs`). `new_machine_view/parts.rs` has the pieces
//! they share with the Windows app's New Machine.

mod details;
pub(crate) mod parts;
mod setup;

use super::PageCx;
use super::new_machine::{KindVm, NewMachineAction, NewMachineArea, NewMachineDialogVm, RecipeViewerVm};
use crate::components::{BtnKind, DivWhenExt, chip, clickable_btn, large_btn, surface};
use crate::icon_tiles;
use crate::model::{GuestKind, MachineGlyph, MachineIcon, MachineTint, UiAction};
use crate::sheet::{scroll, sheet};
use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, img, px,
};
use parts::{SHEET, foot_with, lead};

/// A recipe's text is narrower than New Machine, which it lies over.
const VIEWER: f32 = 540.0;
/// Two kinds stand side by side; one left over takes the whole line.
const KIND_LEAST: f32 = 240.0;
const KIND_TILE: f32 = 32.0;
/// The corners of a sheet, for what dims one.
const SHEET_CORNER: f32 = 24.0;

/// The area's sheet, when one of its sections is open.
pub(crate) fn modal(area: &NewMachineArea, cx: &PageCx) -> Option<Div> {
    if let Some(step) = &area.setup {
        return Some(div().child(setup::page(step, cx)));
    }
    let viewer = area.viewer.as_ref().map(|viewer| recipe_viewer(viewer, cx));
    let Some(dialog) = &area.dialog else { return viewer.map(|viewer| div().child(viewer)) };
    let under = new_machine(dialog, cx);
    let Some(viewer) = viewer else { return Some(div().child(under)) };
    // Over New Machine, dimmed under it, and in the window's middle however low New Machine is.
    let dimmed = div()
        .id("nm-viewer-over")
        .absolute()
        .inset_0()
        .occlude()
        .rounded(px(SHEET_CORNER))
        .bg(cx.p.modal_scrim)
        .on_click(|_, _, cx| cx.stop_propagation());
    let middle = || div().size_full().flex().items_center().justify_center();
    Some(
        middle()
            .relative()
            .child(div().relative().child(under).child(dimmed))
            .child(middle().absolute().inset_0().child(viewer)),
    )
}

fn act(action: NewMachineAction) -> UiAction {
    UiAction::NewMachine(action)
}

/// A button of a sheet's foot, greyed unless `enabled`.
fn answer(
    cx: &PageCx,
    id: &'static str,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    action: NewMachineAction,
) -> AnyElement {
    large_btn(id, label, kind, enabled, cx.p, cx.on(act(action))).into_any_element()
}

/// A button of a row, greyed unless `enabled`.
fn button(
    cx: &PageCx,
    id: impl Into<SharedString>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    action: NewMachineAction,
) -> AnyElement {
    clickable_btn(id, label, kind, enabled, cx.p, cx.on(act(action))).into_any_element()
}

/// A click that sends first the monitor the window is on, whose refresh rate the new machine takes,
/// and then `action`.
fn with_monitor(
    cx: &PageCx,
    action: NewMachineAction,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let emit = (cx.emit)();
    move |_, window, app| {
        if let Some(display) = window.display(app) {
            let place = display.bounds();
            let at = |pixels: gpui::Pixels| f32::from(pixels).round() as i32;
            let bounds =
                [at(place.origin.x), at(place.origin.y), at(place.size.width), at(place.size.height)];
            let uuid = display.uuid().map(|uuid| uuid.to_string()).unwrap_or_default();
            emit(act(NewMachineAction::OnMonitor { uuid, bounds }), window, app);
        }
        emit(act(action.clone()), window, app);
    }
}

fn new_machine(dialog: &NewMachineDialogVm, cx: &PageCx) -> Stateful<Div> {
    if let Some(details) = &dialog.details {
        return details::page(dialog, details, cx);
    }
    let kinds = dialog.kinds.as_deref().unwrap_or_default();
    let grid = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_wrap()
        .gap(px(10.0))
        .children(kinds.iter().enumerate().map(|(n, kind)| kind_tile(n, kind, cx)));
    let cancel = answer(cx, "nm-cancel", "Cancel", BtnKind::Secondary, true, NewMachineAction::Cancel);
    sheet("nm-kinds", "New Machine", SHEET, cx)
        .child(lead("Choose what it will run.", cx).mt(px(-8.0)))
        .child(scroll("nm-kinds-scroll").child(grid))
        .child(foot_with(None, None, [cancel]))
}

/// The picture of a kind. The host gives a kind only words, so its title picks one.
fn picture(title: &str) -> MachineIcon {
    let with = |glyph, tint| MachineIcon { glyph, tint };
    let has = |word: &str| title.contains(word);
    if has("Windows") {
        MachineIcon::default_for(GuestKind::Windows)
    } else if has("ISO") || has("Another") {
        MachineIcon::default_for(GuestKind::Plain)
    } else if has("Linux") || has("Ubuntu") {
        MachineIcon::default_for(GuestKind::Linux)
    } else if has("Android") {
        MachineIcon::default_for(GuestKind::Android)
    } else if has("macOS") {
        MachineIcon::default_for(GuestKind::MacOs)
    } else if has("Import") {
        with(MachineGlyph::Briefcase, MachineTint::Teal)
    } else {
        with(MachineGlyph::Server, MachineTint::Lavender)
    }
}

/// One choice of the first step: its picture, its name and what it is, with a mark for a preview.
fn kind_tile(n: usize, kind: &KindVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let accent = p.accent;
    let title = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div().min_w_0().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).child(kind.title.clone()),
        )
        .when(kind.preview, |d| {
            d.child(
                chip(p).h(px(20.0)).px(px(8.0)).text_size(px(11.0)).text_color(p.subtext).child("Preview"),
            )
        });
    surface(p)
        .id(SharedString::from(format!("nm-kind-{n}")))
        .role(Role::Button)
        .aria_label(format!("{}. {}", kind.title, kind.note))
        .flex_1()
        .min_w(px(KIND_LEAST))
        .p(px(14.0))
        .flex()
        .items_start()
        .gap(px(12.0))
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.border_color(accent))
        .on_click(cx.on(act(NewMachineAction::Pick(n))))
        .child(img(icon_tiles::tile(picture(&kind.title), KIND_TILE)).size(px(KIND_TILE)).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(title)
                .child(div().mt(px(2.0)).text_size(px(12.5)).text_color(p.muted).child(kind.note.clone())),
        )
}

/// What a recipe will run, in full, with the script as it is; for one of the user's own, the question.
fn recipe_viewer(viewer: &RecipeViewerVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let text = div()
        .w_full()
        .flex_shrink_0()
        .rounded(px(14.0))
        .bg(p.surface0)
        .px(px(15.0))
        .py(px(12.0))
        .text_size(px(12.0))
        .line_height(px(19.0))
        .font_family(crate::theme::monospace_family())
        .text_color(p.subtext)
        .child(viewer.text.clone());
    let close = NewMachineAction::ViewerClose;
    let buttons = match &viewer.yes {
        Some(yes) => vec![
            answer(cx, "nm-view-no", "Cancel", BtnKind::Secondary, true, close),
            answer(cx, "nm-view-yes", yes, BtnKind::Primary, true, NewMachineAction::ViewerYes),
        ],
        None => vec![answer(cx, "nm-view-close", "Close", BtnKind::Secondary, true, close)],
    };
    sheet("nm-viewer", &viewer.title, VIEWER, cx)
        .child(scroll("nm-viewer-scroll").child(text))
        .child(foot_with(None, None, buttons))
}
