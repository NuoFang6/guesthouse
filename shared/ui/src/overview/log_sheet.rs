//! A machine's Activity Log, as a sheet: each line copies on a click.

use crate::areas::dialogs::{DialogsAction, MacUiAction};
use crate::areas::{PageCx, SharedEmit};
use crate::components::{BtnKind, copy_line, large_btn};
use crate::model::{MachineVm, UiAction};
use crate::sheet::{foot, sheet};
use crate::theme::monospace_family;
use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, div, list, px,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// Logs longer than this are drawn line by line as they scroll into sight.
const LONG: usize = 12;
const TALL: f32 = 340.0;

/// The lines last shown and where they are scrolled to, kept from one frame to the next.
struct Shown {
    machine: String,
    lines: Arc<Vec<String>>,
    list: ListState,
}

thread_local! {
    static SHOWN: RefCell<Shown> = RefCell::new(Shown {
        machine: String::new(),
        lines: Arc::new(Vec::new()),
        list: ListState::new(0, ListAlignment::Bottom, px(80.0)),
    });
}

fn kept(m: &MachineVm) -> (Arc<Vec<String>>, ListState) {
    SHOWN.with_borrow_mut(|shown| {
        if shown.machine != m.key() || *shown.lines != m.activity_lines {
            m.key().clone_into(&mut shown.machine);
            shown.lines = Arc::new(m.activity_lines.clone());
            shown.list.reset(shown.lines.len());
        }
        (Arc::clone(&shown.lines), shown.list.clone())
    })
}

pub(crate) fn render_log(m: &MachineVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let (lines, state) = kept(m);
    let well = div()
        .id("activity-log-scroll")
        .w_full()
        .min_h_0()
        .overflow_hidden()
        .rounded(px(14.0))
        .bg(p.surface0)
        .px(px(15.0))
        .py(px(12.0))
        .font_family(monospace_family())
        .text_size(px(12.0))
        .line_height(px(20.0))
        .text_color(p.subtext);
    let well = if lines.is_empty() {
        well.child("Nothing yet.")
    } else if lines.len() > LONG {
        let emit = cx.emitter();
        let palette = *p;
        let lines = Arc::clone(&lines);
        let draw =
            move |n: usize, _: &mut gpui::Window, _: &mut gpui::App| line(n, &lines[n], &emit, &palette);
        well.h(px(TALL)).child(list(state, draw).size_full())
    } else {
        let emit = cx.emitter();
        well.overflow_y_scroll().children(lines.iter().enumerate().map(|(n, text)| line(n, text, &emit, p)))
    };

    let mut buttons = foot();
    for (n, (label, id)) in m.activity_buttons.iter().enumerate() {
        let action = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::OverviewBanner(id.clone())));
        buttons = buttons.child(large_btn(
            format!("log-btn-{n}"),
            label,
            BtnKind::Secondary,
            true,
            p,
            cx.on(action),
        ));
    }
    if m.can_watch_again {
        let watch = cx.on(UiAction::WatchAgainLog);
        buttons = buttons.child(large_btn("log-watch", "Watch Again", BtnKind::Secondary, true, p, watch));
    }
    let copy = cx.on(UiAction::CopyText(lines.join("\n")));
    let buttons = buttons
        .child(large_btn("log-copy", "Copy", BtnKind::Secondary, !lines.is_empty(), p, copy))
        .child(large_btn("log-done", "Done", BtnKind::Primary, true, p, cx.on(UiAction::CloseModal)));
    sheet("activity-log", "Activity Log", 620.0, cx).child(well).child(buttons)
}

fn line(n: usize, text: &str, emit: &SharedEmit, p: &crate::theme::Palette) -> AnyElement {
    let copied = text.to_owned();
    let emit = Rc::clone(emit);
    copy_line(("activity-line", n), text, p, move |_, window, cx| {
        emit(UiAction::CopyText(copied.clone()), window, cx);
    })
    .into_any_element()
}
