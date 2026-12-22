//! The Windows app's report of a problem, as a sheet: what it is about in the person's words, then,
//! once it is prepared, sending it, saving it, and an issue that names it.

use crate::areas::PageCx;
use crate::areas::dialogs_view::{REPORT_WIDTH, choices_below, under_title, well};
use crate::components::{
    BtnKind, Section, clickable_btn, large_btn, notice_banner, section, section_block, setting_block,
    setting_row,
};
use crate::model::{ReportVm, UiAction};
use crate::sheet::{foot, scroll, sheet};
use crate::text_input::TextFieldId;
use gpui::{Div, IntoElement, ParentElement, Stateful, Styled};

pub(crate) fn render_report(report: &ReportVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let stage = format!("Diagnostics bundle · {}", report.stage_label);
    let mut form = scroll("rep-scroll").child(about_the_problem(report, cx));
    if !report.logs_preview.is_empty() {
        let holds = well("rep-preview", p).flex_shrink_0().child(report.logs_preview.clone());
        form = form.child(holds);
    }
    // What came of it stays over the form, in view wherever that is scrolled to.
    sheet("modal-report", "Send Report", REPORT_WIDTH, cx)
        .child(under_title(&stage, p))
        .children(report.error.as_ref().map(|error| notice_banner(error, true, p).flex_shrink_0()))
        .children(outcome(report, cx))
        .child(form)
        .child(buttons(report, cx))
}

/// Where the report went, and the ID it was given.
fn outcome(report: &ReportVm, cx: &PageCx) -> Option<Section> {
    let p = cx.p;
    let done = report.done_message.as_ref()?;
    let row = match &report.sent_id {
        Some(id) => {
            let copy = cx.on(UiAction::CopyText(id.clone()));
            let copy = clickable_btn("rep-copy-id", "Copy ID", BtnKind::Secondary, true, p, copy);
            setting_row(done, "", copy.into_any_element(), p)
        }
        None => section_block(p).child(done.clone()),
    };
    Some(section("", p).child(row))
}

fn about_the_problem(report: &ReportVm, cx: &PageCx) -> Section {
    let p = cx.p;
    // A prepared report keeps the choices it was prepared with.
    let open = !report.busy && !report.is_ready;
    let mut rows = section("", p);
    if !report.machines.is_empty() {
        let machines = cx.choices(
            "rep-mach",
            &report.machines,
            report.machine_index,
            open,
            UiAction::SelectReportMachine,
        );
        rows = rows.child(setting_block("Machine", "", choices_below(machines), p));
    }
    if !report.kinds.is_empty() {
        let kinds =
            cx.choices("rep-kind", &report.kinds, report.kind_index, open, UiAction::SelectReportKind);
        rows = rows.child(setting_block("What Happened", "", choices_below(kinds), p));
    }
    let note =
        cx.text_field("rep-note", TextFieldId::ReportNote, &report.note, "Briefly describe what went wrong");
    let contact =
        cx.text_field("rep-contact", TextFieldId::ReportContact, &report.contact, "Email or GitHub handle");
    rows.child(setting_block("Description", "", note.into_any_element(), p)).child(setting_block(
        "Contact",
        "Optional.",
        contact.into_any_element(),
        p,
    ))
}

fn buttons(report: &ReportVm, cx: &PageCx) -> Div {
    let button = |id: &'static str, label: &str, kind: BtnKind, enabled: bool, action: UiAction| {
        large_btn(id, label, kind, enabled, cx.p, cx.on(action))
    };
    let free = !report.busy;
    if !report.is_ready {
        let label = if report.busy { "Preparing…" } else { "Prepare Report" };
        return foot()
            .child(button("rep-cancel", "Cancel", BtnKind::Secondary, true, UiAction::CloseModal))
            .child(button("rep-prepare", label, BtnKind::Primary, free, UiAction::PrepareReport));
    }
    // Sent, the one thing left to do is the issue that names it.
    let main = if report.sent_id.is_some() {
        button("rep-issue", "Open GitHub Issue", BtnKind::Primary, true, UiAction::OpenReportIssue)
    } else {
        let label = if report.busy { "Sending…" } else { "Send Report" };
        button("rep-send", label, BtnKind::Primary, free, UiAction::SendReport)
    };
    foot()
        .child(button("rep-reset", "Start Over", BtnKind::Secondary, free, UiAction::ResetReport).mr_auto())
        .child(button("rep-save", "Save to File…", BtnKind::Secondary, free, UiAction::SaveReportFile))
        .child(main)
}
