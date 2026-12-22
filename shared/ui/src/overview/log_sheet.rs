//! A machine's Activity Log, as a sheet: each line copies on a click.

use crate::areas::dialogs::{DialogsAction, MacUiAction};
use crate::areas::{PageCx, SharedEmit};
use crate::components::{BtnKind, copy_line, large_btn};
use crate::model::{MachineVm, UiAction};
use crate::sheet::{foot, sheet};
use crate::theme::monospace_family;
use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, ScrollHandle,
    Stateful, StatefulInteractiveElement, Styled, div, list, px,
};
use std::cell::RefCell;
use std::ops::Range;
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
    /// Where a short log is, whose lines are drawn all at once.
    short: ScrollHandle,
}

thread_local! {
    static SHOWN: RefCell<Shown> = RefCell::new(Shown {
        machine: String::new(),
        lines: Arc::new(Vec::new()),
        list: ListState::new(0, ListAlignment::Bottom, px(80.0)),
        short: ScrollHandle::new(),
    });
}

/// The log opens at its end, wherever it was left the last time.
pub(crate) fn log_opened() {
    SHOWN.with_borrow_mut(|shown| {
        shown.list.reset(shown.lines.len());
        shown.short.scroll_to_bottom();
    });
}

fn kept(m: &MachineVm) -> (Arc<Vec<String>>, ListState, ScrollHandle) {
    SHOWN.with_borrow_mut(|shown| {
        let same = shown.machine == m.key();
        if !same || *shown.lines != m.activity_lines {
            // The lines still there keep their place, so that a new one doesn't take the reader away
            // from them. Where none is left there is nothing to keep, and the log is at its end.
            let changes = changes(&shown.lines, &m.activity_lines);
            let gone: usize = changes.iter().map(|(gone, _)| gone.len()).sum();
            if same && gone < shown.lines.len() {
                // From the last, as each moves the ones after it.
                for (gone, new) in changes.into_iter().rev() {
                    shown.list.splice(gone, new);
                }
            } else {
                shown.list.reset(m.activity_lines.len());
            }
            m.key().clone_into(&mut shown.machine);
            shown.lines = Arc::new(m.activity_lines.clone());
        }
        (Arc::clone(&shown.lines), shown.list.clone(), shown.short.clone())
    })
}

/// How the lines `before` became `now`: each run of them that is gone, in order, and how many new ones
/// are in its place. A host sends the ends of one or two logs, each of which drops its first line for a
/// new last one, and puts lines of its own over and under them.
fn changes(before: &[String], now: &[String]) -> Vec<(Range<usize>, usize)> {
    let mut found = Vec::new();
    compare(before, now, 0, &mut found);
    found
}

/// `changes` for a part of the log, which starts `at` this line of it.
fn compare(before: &[String], now: &[String], at: usize, found: &mut Vec<(Range<usize>, usize)>) {
    let first = before.iter().zip(now).take_while(|(a, b)| a == b).count();
    let (before, now, at) = (&before[first..], &now[first..], at + first);
    let last = before.iter().rev().zip(now.iter().rev()).take_while(|(a, b)| a == b).count();
    let (before, now) = (&before[..before.len() - last], &now[..now.len() - last]);
    if let Some((old, new, len)) = longest_run(before, now) {
        compare(&before[..old], &now[..new], at, found);
        compare(&before[old + len..], &now[new + len..], at + old + len, found);
    } else if !before.is_empty() || !now.is_empty() {
        found.push((at..at + before.len(), now.len()));
    }
}

/// The longest run of lines that is in both: where it starts in each, and how long it is.
fn longest_run(before: &[String], now: &[String]) -> Option<(usize, usize, usize)> {
    let mut best = (0, 0, 0);
    // How long the run is that ends at the last line looked at and at each line of `now`.
    let mut runs = vec![0; now.len() + 1];
    for (old, line) in before.iter().enumerate() {
        for new in (0..now.len()).rev() {
            let len = if *line == now[new] { runs[new] + 1 } else { 0 };
            runs[new + 1] = len;
            if len > best.2 {
                best = (old + 1 - len, new + 1 - len, len);
            }
        }
    }
    (best.2 > 0).then_some(best)
}

pub(crate) fn render_log(m: &MachineVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let (lines, state, short) = kept(m);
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
        well.overflow_y_scroll()
            .track_scroll(&short)
            .children(lines.iter().enumerate().map(|(n, text)| line(n, text, &emit, p)))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(words: &str) -> Vec<String> {
        words.split(' ').filter(|word| !word.is_empty()).map(str::to_owned).collect()
    }

    #[test]
    fn a_new_line_leaves_the_others_where_they_are() {
        let changes = |before: &str, now: &str| changes(&lines(before), &lines(now));
        assert_eq!(changes("a b c", "a b c"), []);
        assert_eq!(changes("a b c", "a b c d"), [(3..3, 1)]);
        assert_eq!(changes("a b c", "b c d"), [(0..1, 0), (3..3, 1)], "the log's first line fell away");
        assert_eq!(changes("top a b c", "top b c d e"), [(1..2, 0), (4..4, 2)]);
        assert_eq!(changes("a b c err", "b c d err"), [(0..1, 0), (3..3, 1)], "and before the error");
        assert_eq!(changes("top a b c err", "top b c d err"), [(1..2, 0), (4..4, 1)]);
        assert_eq!(changes("q1 q2 d1", "q2 q3 d1"), [(0..1, 0), (2..2, 1)], "the first of two logs");
        let both = changes("q1 q2 q3 d1 d2 d3 err", "q2 q3 q4 d3 d4 err");
        assert_eq!(both, [(0..1, 0), (3..5, 1), (6..6, 1)]);
        assert_eq!(changes("top a b", "top x y"), [(1..3, 2)]);
        assert_eq!(changes("a b", "x y"), [(0..2, 2)]);
        assert_eq!(changes("", "a"), [(0..0, 1)]);
        assert_eq!(changes("a b", ""), [(0..2, 0)]);
    }

    #[test]
    fn the_reader_stays_at_their_line_when_the_log_s_first_falls_off() {
        let mut m = MachineVm { name: "a".into(), ..MachineVm::default() };
        let mut show = |words: &str| {
            m.activity_lines = lines(words);
            let (now, list, _) = kept(&m);
            now.get(list.logical_scroll_top().item_ix).cloned()
        };
        assert_eq!(show("top q1 q2 q3 q4 err"), None, "it opens at its end");
        let (_, list) = SHOWN.with_borrow(|shown| (Arc::clone(&shown.lines), shown.list.clone()));
        list.scroll_to(gpui::ListOffset { item_ix: 3, offset_in_item: px(0.0) });
        assert_eq!(show("top q2 q3 q4 q5 err").as_deref(), Some("q3"));
        assert_eq!(show("top q3 q4 q5 q6 err").as_deref(), Some("q3"));
        assert_eq!(show("top q4 q5 q6 q7 err").as_deref(), Some("q4"), "it is gone: the next one");
        assert_eq!(show("x y"), None);
    }
}
