//! The machine bar: the machines as one pill floating over the foot of a machine's page, each with
//! its state, and New Machine at its end. It is only drawn where it is on (`AppModel::machine_bar`).

use crate::areas::PageCx;
use crate::components::{DivWhenExt, floating, raised, state_dot};
use crate::icon_tiles;
use crate::icons::{self, Icon};
use crate::measure::text_width;
use crate::model::{MachineStatus, MachineVm, UiAction};
use gpui::{
    CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, Window, div, img, px,
};

const ITEM: f32 = 34.0;
const TILE: f32 = 24.0;
/// An item's icon with the space at its ends, and the space to its name.
const AROUND: f32 = 5.0 + TILE + 5.0;
const AROUND_NAMED: f32 = 5.0 + TILE + 8.0 + 14.0;
/// Between two items.
const NEXT: f32 = 2.0;
/// The pill's padding and edge, the line and New Machine.
const REST: f32 = 10.0 + 11.0 + ITEM;
/// The page left and right of the bar.
const BESIDE: f32 = 24.0;

/// Which names the bar has room for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Names {
    /// Every name, and beside it what is under way with the machine.
    WithState,
    All,
    /// Only the shown machine's.
    Shown,
}

/// What is under way with a machine, where a dot alone doesn't say it.
fn under_way(m: &MachineVm) -> Option<String> {
    match m.status {
        MachineStatus::Paused | MachineStatus::Installing { .. } | MachineStatus::NeedsSetup { .. } => {
            Some(m.status.label())
        }
        _ => None,
    }
}

fn label(m: &MachineVm, shown: bool, names: Names) -> Option<String> {
    match names {
        Names::Shown if !shown => None,
        Names::Shown | Names::All => Some(m.name.clone()),
        Names::WithState => Some(match under_way(m) {
            Some(state) => format!("{} · {state}", m.name),
            None => m.name.clone(),
        }),
    }
}

/// The most of the names that `room` holds, `width` measuring one.
fn names(machines: &[MachineVm], room: f32, width: impl Fn(&str) -> f32) -> Names {
    let fits = |names: Names| {
        let items: f32 = machines
            .iter()
            .filter_map(|m| label(m, true, names))
            .map(|text| AROUND_NAMED + NEXT + width(&text))
            .sum();
        items + REST <= room
    };
    [Names::WithState, Names::All].into_iter().find(|&names| fits(names)).unwrap_or(Names::Shown)
}

/// The bar, centred at the foot of the page.
pub(crate) fn render_machine_bar(cx: &PageCx, window: &Window) -> Div {
    let p = cx.p;
    let model = cx.model;
    let shown = model.current_machine().filter(|_| !model.settings.open).map(MachineVm::key);
    let room = cx.room.width - 2.0 * BESIDE;
    let names = names(&model.machines, room, |text| text_width(text, 13.0, FontWeight::SEMIBOLD, window));

    let mut items = div()
        .id("machine-bar-items")
        .min_w_0()
        .overflow_x_scroll()
        .track_scroll(cx.bar_scroll)
        .flex()
        .items_center()
        .gap(px(NEXT));
    for m in &model.machines {
        items = items.child(item(m, shown == Some(m.key()), names, cx));
    }
    let hover = p.surface0;
    let new = div()
        .id("machine-bar-new")
        .role(Role::Button)
        .aria_label("New Machine")
        .size(px(ITEM))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover))
        .on_click(cx.on(UiAction::OpenNewMachine))
        .child(img(icons::line(Icon::Plus, 14.0, p.subtext)).size(px(14.0)));

    div()
        .absolute()
        .left(px(BESIDE))
        .right(px(BESIDE))
        .bottom(px(cx.room.under_bar()))
        .flex()
        .justify_center()
        .child(
            div()
                .id("machine-bar")
                .occlude()
                .max_w_full()
                .min_w_0()
                .p(px(4.0))
                .rounded_full()
                .bg(p.float)
                .border_1()
                .border_color(p.border)
                .shadow(floating())
                .flex()
                .items_center()
                .child(items)
                .child(div().flex_shrink_0().w(px(1.0)).h(px(18.0)).mx(px(5.0)).bg(p.surface1))
                .child(new),
        )
}

fn item(m: &MachineVm, shown: bool, names: Names, cx: &PageCx) -> impl IntoElement {
    let p = cx.p;
    let label = label(m, shown, names);
    let hover = p.surface0;
    // The dot is cut out of the tile by a ring in the colour under it.
    let ring = if shown { p.on_float(p.selected) } else { p.float };
    let tile = div()
        .relative()
        .size(px(TILE))
        .flex_shrink_0()
        .child(img(icon_tiles::round(m.icon, TILE)).size(px(TILE)))
        .child(
            div()
                .absolute()
                .right(px(-2.0))
                .bottom(px(-2.0))
                .size(px(11.0))
                .rounded_full()
                .bg(state_dot(&m.status, p))
                .border_2()
                .border_color(ring),
        );
    let color = match (shown, &m.status) {
        (true, _) => p.text,
        (false, MachineStatus::Off) => p.muted,
        _ => p.subtext,
    };
    div()
        .id(SharedString::from(format!("bar-{}", m.key())))
        .role(Role::Button)
        .aria_label(format!("{}, {}", m.name, m.status.label()))
        .aria_selected(shown)
        .flex_shrink_0()
        .h(px(ITEM))
        .pl(px(5.0))
        .pr(px(if label.is_some() { 14.0 } else { AROUND - 5.0 - TILE }))
        .rounded_full()
        .flex()
        .items_center()
        .gap(px(8.0))
        .whitespace_nowrap()
        .text_size(px(13.0))
        .font_weight(if shown { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .text_color(color)
        .cursor(CursorStyle::PointingHand)
        .when(shown, |d| d.bg(p.selected).shadow(raised()))
        .when(!shown, |d| d.hover(move |s| s.bg(hover)))
        .on_click(cx.on(UiAction::SelectMachine(m.key().to_owned())))
        .child(tile)
        .children(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machines(names: &[&str]) -> Vec<MachineVm> {
        names.iter().map(|name| MachineVm { name: (*name).into(), ..MachineVm::default() }).collect()
    }

    fn about(text: &str) -> f32 {
        text.chars().count() as f32 * 7.1
    }

    #[test]
    fn names_go_when_they_no_longer_fit() {
        let four = machines(&["Windows 11", "Ubuntu", "Test Bench", "Build Server"]);
        assert_eq!(names(&four, 852.0, about), Names::WithState);
        let nine = machines(&["Windows 11 Gaming Machine"; 9]);
        assert_eq!(names(&nine, 852.0, about), Names::Shown);
        assert_eq!(label(&nine[0], false, Names::Shown), None);
        assert_eq!(label(&nine[0], true, Names::Shown).as_deref(), Some("Windows 11 Gaming Machine"));
    }

    #[test]
    fn what_is_under_way_goes_before_a_name_does() {
        let mut two = machines(&["Windows 11", "Ubuntu"]);
        two[0].status = MachineStatus::Paused;
        assert_eq!(label(&two[0], false, Names::WithState).as_deref(), Some("Windows 11 · Paused"));
        let whole = REST + two.iter().map(|m| AROUND_NAMED + NEXT + about(&m.name)).sum::<f32>();
        assert_eq!(names(&two, whole, about), Names::All);
    }
}
