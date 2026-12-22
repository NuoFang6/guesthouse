//! All Machines: every machine as a card with its picture and its state, one press from its screen.

use crate::areas::PageCx;
use crate::components::{BtnKind, DivWhenExt, clickable_btn, large_btn, segmented, state_dot, surface};
use crate::icon_tiles;
use crate::local::{Filter, Local};
use crate::model::{AppModel, MachineStatus, MachineVm, UiAction};
use crate::overview::{drawn_preview, gigabytes};
use gpui::{
    CursorStyle, Div, FontWeight, InteractiveElement, ObjectFit, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledImage, div, img, px, rgba,
};

/// The page left and right of its cards.
const SIDES: f32 = 48.0;
/// A picture's width to its height.
const ASPECT: f32 = 1.9;
/// A card's padding and its edge.
const AROUND: f32 = 18.0;
/// In a card this wide the state of a running machine is whole beside "Open Screen".
const ROOMY: f32 = 320.0;

/// How many cards stand side by side in `width`, and how wide each is.
fn columns(width: f32, least: f32, gap: f32) -> (usize, f32) {
    let count = (((width + gap) / (least + gap)).floor() as usize).max(1);
    // Rounded down, so that the last card of a row never falls to the next.
    (count, ((width - gap * (count - 1) as f32) / count as f32).floor())
}

fn shows(m: &MachineVm, filter: Filter) -> bool {
    match filter {
        Filter::All => true,
        Filter::Running => m.is_up(),
        Filter::Off => !m.is_up(),
    }
}

/// The line under the title: what runs, and the memory left for more.
fn summary(model: &AppModel) -> String {
    let running = match model.running_count() {
        0 => "Nothing running".to_owned(),
        n => format!("{n} running"),
    };
    // Every machine whose share is known is told the same totals; its own is free while it is off.
    let free = model.machines.iter().find_map(|m| {
        let memory = m.memory?;
        let own = if m.is_up() { memory.machine } else { 0 };
        Some(memory.total.saturating_sub(memory.host + memory.others + own))
    });
    match free {
        Some(free) => format!("{running} · {} of memory free", gigabytes(free)),
        None => running,
    }
}

pub(crate) fn render_all_machines(filter: Filter, cx: &PageCx) -> Div {
    let (p, model) = (cx.p, cx.model);
    let least = if cx.room.narrow() { 250.0 } else { 290.0 };
    let gap = if cx.room.short() { 12.0 } else { 16.0 };
    let (_, width) = columns(cx.room.width - SIDES, least, gap);
    let shown: Vec<_> = model.machines.iter().filter(|m| shows(m, filter)).collect();
    let nothing = shown.is_empty().then(|| {
        let words = if filter == Filter::Off { "Every machine is on." } else { "Nothing is running." };
        div().w_full().py(px(90.0)).text_center().text_color(p.muted).child(words)
    });
    let filters = (model.machines.len() > 3).then(|| {
        let chosen = Filter::ALL.iter().position(|&f| f == filter);
        segmented("all-filter", &Filter::ALL.map(Filter::label), chosen, true, p, |n| {
            cx.go(Local::Filter(Filter::ALL[n]))
        })
    });
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(gap))
        .child(
            div()
                .w_full()
                .min_h(px(cx.room.head()))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .child(
                    div()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(26.0))
                                .line_height(px(30.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("All Machines"),
                        )
                        .child(div().mt(px(3.0)).text_color(p.muted).child(summary(model))),
                )
                .child(div().flex_shrink_0().flex().items_center().gap(px(10.0)).children(filters).child(
                    large_btn(
                        "all-new",
                        "New Machine",
                        BtnKind::Primary,
                        true,
                        p,
                        cx.on(UiAction::OpenNewMachine),
                    ),
                )),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .gap(px(gap))
                .children(shown.into_iter().map(|m| card(m, width, cx)))
                .children(nothing),
        )
}

fn card(m: &MachineVm, width: f32, cx: &PageCx) -> Div {
    let p = cx.p;
    surface(p)
        .w(px(width))
        .rounded(px(20.0))
        .p(px(8.0))
        .child(picture(m, (width - AROUND) / ASPECT, cx))
        .child(
            div()
                .w_full()
                .pt(px(11.0))
                .px(px(6.0))
                .pb(px(5.0))
                .flex()
                .items_center()
                .gap(px(11.0))
                .child(img(icon_tiles::tile(m.icon, 32.0)).size(px(32.0)).flex_shrink_0())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(m.name.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(12.5))
                                .text_color(p.muted)
                                .child(
                                    div()
                                        .size(px(7.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(state_dot(&m.status, p)),
                                )
                                .child(div().min_w_0().truncate().child(state(m))),
                        ),
                )
                .children(button(m, width, cx)),
        )
}

/// The machine's state, with the memory it holds while it runs.
fn state(m: &MachineVm) -> String {
    match m.memory.filter(|_| m.status == MachineStatus::Running) {
        Some(memory) => format!("{} · {}", m.status.label(), gigabytes(memory.machine)),
        None => m.status.label(),
    }
}

/// What the button of a card `width` wide does.
fn button(m: &MachineVm, width: f32, cx: &PageCx) -> Option<Stateful<Div>> {
    let key = m.key().to_owned();
    let (label, action) = if m.can_start {
        ("Start", UiAction::StartMachine(key))
    } else if m.can_screen {
        (if width < ROOMY { "Screen" } else { "Open Screen" }, UiAction::OpenScreen(key))
    } else {
        return None;
    };
    let id = format!("all-act-{}", m.key());
    Some(clickable_btn(id, label, BtnKind::Secondary, true, cx.p, cx.on(action)))
}

/// The machine's screen, or a quiet stand-in; a click goes to its page.
fn picture(m: &MachineVm, height: f32, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let accent = p.accent;
    let preview = drawn_preview(m);
    let off = m.status == MachineStatus::Off;
    let clear = rgba(0x00000000);
    // Nothing behind a picture: it would show as a dark line around it in the light theme.
    let behind = match (preview.is_some(), off) {
        (true, _) => clear,
        (false, true) => p.surface0,
        (false, false) => rgba(0x0a0a0bff),
    };
    div()
        .id(SharedString::from(format!("all-card-{}", m.key())))
        .role(Role::Button)
        .aria_label(format!("{}, {}", m.name, m.status.label()))
        .relative()
        .w_full()
        .h(px(height))
        .rounded(px(13.0))
        .border_1()
        .border_color(clear)
        .bg(behind)
        .flex()
        .items_center()
        .justify_center()
        .text_color(if off { p.muted } else { rgba(0xffffffff) })
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.border_color(accent))
        .on_click(cx.on(UiAction::SelectMachine(m.key().to_owned())))
        .children(preview.map(|preview| {
            img(preview.clone())
                .absolute()
                .inset_0()
                .size_full()
                .rounded(px(12.0))
                .object_fit(ObjectFit::Cover)
        }))
        .when(preview.is_some() && m.status == MachineStatus::Paused, |d| {
            d.child(div().absolute().inset_0().rounded(px(12.0)).bg(rgba(0x0a0a0b99)))
        })
        .when(preview.is_none(), |d| d.child(m.status.label()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MemoryShareVm;

    #[test]
    fn cards_fill_the_page_and_never_wrap_early() {
        for (width, least, gap) in [(852.0, 250.0, 12.0), (1112.0, 290.0, 16.0), (1552.0, 290.0, 16.0)] {
            let (count, each) = columns(width, least, gap);
            assert!(each >= least, "{width}: {each}");
            assert!(count as f32 * each + (count - 1) as f32 * gap <= width);
        }
        assert_eq!(columns(200.0, 290.0, 16.0).0, 1);
    }

    #[test]
    fn a_machine_without_figures_hides_nobodys_and_one_whose_install_stopped_holds_none() {
        let memory = Some(MemoryShareVm { total: 48 << 10, host: 8 << 10, others: 0, machine: 16 << 10 });
        let stopped = MachineStatus::NeedsSetup { label: "Not installed".into() };
        let known = MachineVm { status: stopped, memory, ..MachineVm::default() };
        let model = AppModel { machines: vec![MachineVm::default(), known], ..AppModel::default() };
        assert_eq!(summary(&model), "Nothing running · 40 GB of memory free");
    }

    #[test]
    fn the_line_counts_the_machines_the_running_filter_lists() {
        let machine = |status| MachineVm { status, ..MachineVm::default() };
        let installing = MachineStatus::Installing { percent: Some(25), label: String::new() };
        let all = [installing, MachineStatus::Stopping, MachineStatus::Paused, MachineStatus::Off];
        let model = AppModel { machines: all.map(machine).to_vec(), ..AppModel::default() };
        let listed = model.machines.iter().filter(|m| shows(m, Filter::Running)).count();
        assert_eq!((summary(&model).as_str(), listed), ("3 running", 3));
    }

    #[test]
    fn the_free_memory_is_the_same_whichever_machine_comes_first() {
        let machine = |status, others, own| MachineVm {
            status,
            memory: Some(MemoryShareVm { total: 48 << 10, host: 8 << 10, others, machine: own }),
            ..MachineVm::default()
        };
        let on = machine(MachineStatus::Running, 0, 16 << 10);
        let off = machine(MachineStatus::Off, 16 << 10, 8 << 10);
        let mut model = AppModel { machines: vec![on, off], ..AppModel::default() };
        assert_eq!(summary(&model), "1 running · 24 GB of memory free");
        model.machines.reverse();
        assert_eq!(summary(&model), "1 running · 24 GB of memory free");
    }
}
