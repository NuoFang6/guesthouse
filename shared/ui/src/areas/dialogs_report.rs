//! Send Report on Mac and Linux: the machine and the kind of problem, what went wrong, the guest's
//! logs, and what the report holds. It is sent for an ID where the host sends reports
//! (`ReportSheetVm::send`), or saved to a file; then an issue can be opened for it.

use super::super::PageCx;
use super::super::dialogs::{DialogsAction, DialogsField, ReportSheetVm};
use super::{REPORT_WIDTH, choices_below, computer, well};
use crate::components::{
    BtnKind, Section, clickable_btn, copy_line, large_btn, notice_banner, row_words, section, section_block,
    setting_block, setting_row, toggle_switch,
};
use crate::model::UiAction;
use crate::sheet::{foot, scroll, sheet};
use crate::text_input::TextFieldId;
use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, Stateful,
    Styled, div, list, px,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// Reports longer than this scroll in a box of their own, so that the sheet's own scroll stays fast.
const VIRTUAL_REPORT_LINES: usize = 24;
/// That box's height.
const LONG_REPORT: f32 = 240.0;

#[derive(Default)]
struct ReportLinesCache {
    text: String,
    lines: Arc<Vec<String>>,
}

thread_local! {
    static REPORT_CACHE: RefCell<ReportLinesCache> = RefCell::new(ReportLinesCache::default());
    static REPORT_LIST: RefCell<ListState> = RefCell::new(ListState::new(0, ListAlignment::Top, px(80.0)));
}

fn cached_report_lines(text: &str) -> (Arc<Vec<String>>, bool) {
    REPORT_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.text == text {
            return (Arc::clone(&cache.lines), false);
        }
        cache.text.clear();
        cache.text.push_str(text);
        cache.lines = Arc::new(text.lines().map(str::to_owned).collect());
        (Arc::clone(&cache.lines), true)
    })
}

const SERIAL_NOTE: &str = "What Windows or Linux wrote to its serial port. Turned off, the app's log can still \
                           hold a few of the guest's answers to the app's own scripts.";
const GUEST_LOGS_NOTE: &str = "From a running Windows guest: Guesthouse's own guest logs, display events, the \
                               adapter and its driver, Windows' build, and whether a crash dump was written, by \
                               name, time and size. Never the dump itself, memory or your files. From Android: \
                               the errors and crashes its apps wrote to logcat in its last runs, with email \
                               addresses taken out.";
const AFTER_SAVING: &str = "Your browser opens on one filled in with the report's facts, what you wrote and a few \
                            lines of the app's own log, for you to check before you post it. Attach the saved \
                            report to it.";
/// The Mac app's, whose issue has no log in it.
const AFTER_SAVING_MAC: &str = "Your browser opens on one filled in with the report's facts and what you wrote, \
                                for you to check before you post it. Attach the saved report to it.";
const AFTER_SENDING: &str = "Your browser opens on one filled in with the report's ID, what you wrote and a few \
                             lines of the app's own log, for you to check before you post it.";

fn what_it_holds(computer: &str) -> String {
    format!(
        "The app's log, the chosen machine's logs from its last runs and its settings, and facts about this \
         {computer}: its system, GPU, driver and the checks Guesthouse makes. Your user name, host name and \
         home folder are taken out where they're found, but logs are free text, so something personal can \
         still be in them."
    )
}

fn act(action: DialogsAction) -> UiAction {
    UiAction::Dialogs(action)
}

/// The ID a sent report was given.
fn sent_id(report: &ReportSheetVm) -> Option<&String> {
    report.send.as_ref()?.id.as_ref()
}

fn is_sending(report: &ReportSheetVm) -> bool {
    report.send.as_ref().is_some_and(|send| send.sending)
}

pub(super) fn report(report: &ReportSheetVm, cx: &PageCx) -> Stateful<Div> {
    // What was chosen went with the report, so nothing changes once it is sent or saved.
    let open = report.saved.is_none() && sent_id(report).is_none() && !is_sending(report);
    let form = scroll("rep-body")
        .child(about_the_problem(report, open, cx))
        .child(guest_logs(report, open, cx))
        .child(holds(report, cx));
    // The message stays over the form, in view wherever that is scrolled to.
    sheet("dlg-report", "Send Report", REPORT_WIDTH, cx)
        .children(message(report, cx))
        .child(form)
        .child(buttons(report, cx))
}

/// Once it is sent or saved, what comes next; until then why it wasn't sent, or that it would be thin.
fn message(report: &ReportSheetVm, cx: &PageCx) -> Option<AnyElement> {
    let p = cx.p;
    let ask = |about| section_block(p).child(row_words("Also open a GitHub issue?", about, p));
    if let Some(id) = sent_id(report) {
        let copy = cx.on(UiAction::CopyText(id.clone()));
        let copy = clickable_btn("rep-id", "Copy ID", BtnKind::Secondary, true, p, copy);
        let about = "Mention it wherever you talk about this problem.";
        let id = setting_row(&format!("Report ID: {id}"), about, copy.into_any_element(), p);
        return Some(section("Sent", p).child(id).child(ask(AFTER_SENDING)).into_any_element());
    }
    if let Some(path) = &report.saved {
        let file = section_block(p).child(row_words("Report File", path, p));
        let mac = cx.model.areas.dialogs.mac_settings.is_some();
        let words = if mac { AFTER_SAVING_MAC } else { AFTER_SAVING };
        return Some(section("Saved", p).child(file).child(ask(words)).into_any_element());
    }
    let problem = report.send.as_ref().and_then(|send| send.problem.as_ref());
    let words = problem.or(report.thin.as_ref())?;
    Some(notice_banner(words, problem.is_some(), p).flex_shrink_0().into_any_element())
}

fn about_the_problem(report: &ReportSheetVm, open: bool, cx: &PageCx) -> Section {
    let p = cx.p;
    let machines = cx.choices("rep-machine", &report.machines, report.machine, open, |n| {
        act(DialogsAction::ReportMachine(n))
    });
    let kinds =
        cx.choices("rep-kind", &report.kinds, report.kind, open, |n| act(DialogsAction::ReportKind(n)));
    let field = |id: &'static str, field: DialogsField, value: &str, placeholder: &str| {
        cx.text_field(id, TextFieldId::Dialogs(field), value, placeholder).into_any_element()
    };
    let what = field(
        "rep-what",
        DialogsField::ReportDescription,
        &report.description,
        "Briefly describe what went wrong",
    );
    let contact =
        field("rep-contact", DialogsField::ReportContact, &report.contact, "Email or GitHub handle");
    section("The Problem", p)
        .child(setting_block("Machine", "", choices_below(machines), p))
        .child(setting_block("Kind of Problem", "", choices_below(kinds), p))
        .child(setting_block(
            "What Went Wrong",
            "What you did, what you expected, and what happened instead.",
            what,
            p,
        ))
        .child(setting_block("How to Reach You", "Optional.", contact, p))
}

fn guest_logs(report: &ReportSheetVm, open: bool, cx: &PageCx) -> Section {
    let p = cx.p;
    let switch = |id: &'static str, on: bool, action: DialogsAction| {
        toggle_switch(id, on, open, p, cx.on(act(action))).into_any_element()
    };
    section("Logs From the Machine", p)
        .child(setting_row(
            "Guest's Serial Log",
            SERIAL_NOTE,
            switch("rep-serial", report.guest_serial, DialogsAction::ToggleGuestSerial),
            p,
        ))
        .child(setting_row(
            "Logs From Inside the Guest",
            GUEST_LOGS_NOTE,
            switch("rep-guest-logs", report.guest_logs, DialogsAction::ToggleGuestLogs),
            p,
        ))
}

/// What is in the report, line by line; a click on a line copies it.
fn holds(report: &ReportSheetVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let (lines, changed) = cached_report_lines(&report.contents);
    let text =
        if lines.len() > VIRTUAL_REPORT_LINES {
            let state = REPORT_LIST.with_borrow(ListState::clone);
            if changed || state.item_count() != lines.len() {
                state.reset(lines.len());
            }
            let (all, emit, palette) = (Arc::clone(&lines), cx.emitter(), *p);
            let draw = move |ix: usize, _: &mut gpui::Window, _: &mut gpui::App| {
                let (copied, emit) = (all[ix].clone(), Rc::clone(&emit));
                copy_line(("report-line", ix), &all[ix], &palette, move |_, w, cx| {
                    emit(UiAction::CopyText(copied.clone()), w, cx)
                })
                .into_any_element()
            };
            // The wheel over it moves it alone, and not the form it is in.
            well("rep-contents", p).occlude().h(px(LONG_REPORT)).child(list(state, draw).size_full())
        } else {
            well("rep-contents", p).children(lines.iter().enumerate().map(|(n, line)| {
                copy_line(("report-line", n), line, p, cx.on(UiAction::CopyText(line.clone())))
            }))
        };
    let emit = cx.emitter();
    let copy = clickable_btn(
        "rep-copy",
        "Copy",
        BtnKind::Secondary,
        !report.contents.is_empty(),
        p,
        move |_, w, cx| emit(UiAction::CopyText(lines.join("\n")), w, cx),
    );
    let head = section("What It Holds", p).note(&what_it_holds(computer(cx))).right(copy);
    div().w_full().flex_shrink_0().flex().flex_col().gap(px(8.0)).child(head).child(text.flex_shrink_0())
}

fn buttons(report: &ReportSheetVm, cx: &PageCx) -> Div {
    let button = |id: &'static str, label: &str, kind: BtnKind, enabled: bool, action: UiAction| {
        large_btn(id, label, kind, enabled, cx.p, cx.on(action))
    };
    if report.saved.is_some() || sent_id(report).is_some() {
        let issue = act(DialogsAction::OpenReportIssue);
        return foot()
            .child(button("rep-close", "Close", BtnKind::Secondary, true, UiAction::CloseModal))
            .child(button("rep-issue", "Open an Issue", BtnKind::Primary, true, issue));
    }
    let sending = is_sending(report);
    let ready = report.ready && !sending;
    // Where the host can't send it, saving is the main thing to do.
    let sends = report.send.is_some();
    let save = if sends { BtnKind::Secondary } else { BtnKind::Primary };
    let send = sends.then(|| {
        let label = if sending { "Sending…" } else { "Send" };
        button("rep-send", label, BtnKind::Primary, ready, act(DialogsAction::SendReport))
    });
    foot()
        .child(button("rep-cancel", "Cancel", BtnKind::Secondary, true, UiAction::CloseModal))
        .child(button("rep-save", "Save to File…", save, ready, act(DialogsAction::SaveReport)))
        .children(send)
}
