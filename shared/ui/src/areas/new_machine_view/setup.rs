//! First-run setup, drawn: step one checks this PC, step two takes NVIDIA's driver out of its installer,
//! and the last page is the way to the first machine.

use super::parts::{BAR, Mark, SHEET, foot_with, mark, progress, small};
use super::{act, answer};
use crate::areas::PageCx;
use crate::areas::new_machine::{CheckMark, CheckRowVm, DriverStepVm, NewMachineAction, SetupVm};
use crate::areas::rows::{explanation, info_button};
use crate::components::{BtnKind, DivWhenExt, row_words, section, setting_row};
use crate::sheet::{scroll, sheet};
use gpui::{AnyElement, Div, IntoElement, ParentElement, Stateful, Styled, div, px};

const STEPS: u32 = 2;

pub(super) fn page(step: &SetupVm, cx: &PageCx) -> Stateful<Div> {
    let close = answer(cx, "su-close", "Close", BtnKind::Secondary, true, NewMachineAction::CloseSetup);
    match step {
        SetupVm::Check { rows, line, more, more_open, can_next } => {
            let again = NewMachineAction::CheckAgain;
            let again = answer(cx, "su-again", "Check Again", BtnKind::Secondary, true, again);
            let checks = section("", cx.p).children(rows.iter().map(|row| check_row(row, cx)));
            sheet("su-check", "Check This PC", SHEET, cx)
                .children(line_with_more(line, more.as_deref(), *more_open, cx))
                .child(scroll("su-check-scroll").child(checks))
                .child(steps_foot(1, close, vec![again, next(*can_next, cx)], cx))
        }
        SetupVm::Driver(driver) => sheet("su-driver", "NVIDIA Driver", SHEET, cx)
            .children(line_with_more(&driver.line, Some(&driver.more), driver.more_open, cx))
            .child(scroll("su-driver-scroll").child(driver_rows(driver, cx)))
            .child(steps_foot(2, close, vec![next(driver.can_next, cx)], cx)),
        SetupVm::Done => {
            let first = NewMachineAction::SetupNewMachine;
            let first = answer(cx, "su-new-machine", "New Machine", BtnKind::Primary, true, first);
            let words = "Make your first machine, with Windows, Ubuntu, Android or another system.";
            sheet("su-done", "Guesthouse Is Ready", SHEET, cx).child(said(words, cx)).child(foot_with(
                None,
                Some(close),
                [first],
            ))
        }
    }
}

fn next(enabled: bool, cx: &PageCx) -> AnyElement {
    answer(cx, "su-next", "Next", BtnKind::Primary, enabled, NewMachineAction::SetupNext)
}

/// A step's buttons, and which step of how many it is.
fn steps_foot(number: u32, close: AnyElement, end: Vec<AnyElement>, cx: &PageCx) -> Div {
    let step = format!("Step {number} of {STEPS}");
    foot_with(Some((&step, cx.p.muted)), Some(close), end)
}

/// What a page says under its title.
fn said(words: &str, cx: &PageCx) -> Div {
    div().text_size(px(13.0)).text_color(cx.p.subtext).child(words.to_owned())
}

/// A page's line, with an info button after it when there is more to say, and the more under it
/// while it is open.
fn line_with_more(line: &str, more: Option<&str>, open: bool, cx: &PageCx) -> Vec<Div> {
    let info = more.map(|_| info_button(cx, "su-more", open, act(NewMachineAction::ExplainSetup)));
    let top = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(7.0))
        .child(said(line, cx).min_w_0())
        .children(info);
    let more = more.filter(|_| open).map(|more| explanation(cx, more).flex_shrink_0());
    [top].into_iter().chain(more).collect()
}

/// The installer, how far its files are copied, and how that went.
fn driver_rows(driver: &DriverStepVm, cx: &PageCx) -> impl IntoElement {
    let choose = act(NewMachineAction::ChooseInstaller);
    let choose = small("su-choose", "Choose", driver.can_choose, choose, cx).into_any_element();
    let copying = driver.progress.as_ref().map(|(title, share)| {
        let stop = small("su-stop", "Stop", true, act(NewMachineAction::StopCopying), cx);
        let end = div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(div().w(px(BAR)).child(progress(*share, cx.p)))
            .child(stop);
        setting_row(title, "", end.into_any_element(), cx.p)
    });
    section("", cx.p)
        .child(setting_row("Driver Installer", &driver.file, choose, cx.p))
        .children(copying)
        .children(driver.verdict.as_ref().map(|verdict| check_row(verdict, cx)))
}

/// A row saying how a check went, its mark at the left, and what to do about it under it.
fn check_row(row: &CheckRowVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let which = match row.mark {
        CheckMark::Ok => Mark::Good,
        CheckMark::Warning => Mark::Warning,
        CheckMark::Failed => Mark::Bad,
    };
    let words = row_words(&row.title, &row.said, p).flex_1().min_w_0().when(row.fix.is_some(), |d| {
        let fix = row.fix.clone().unwrap_or_default();
        d.child(div().mt(px(3.0)).text_size(px(12.5)).text_color(p.subtext).child(fix))
    });
    div()
        .w_full()
        .py(px(10.0))
        .border_t_1()
        .border_color(p.rule)
        .flex()
        .items_start()
        .gap(px(12.0))
        .child(mark(which, p))
        .child(words)
}
