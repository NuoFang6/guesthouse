//! Send Report, as the GTK app's dialog (`report_dialog/`): gathered again whenever a choice changes,
//! then written into the app's reports folder and either sent, for the ID the server gives it, or
//! copied where the person says. Then the dialog offers a GitHub issue, filled in with the ID (or the
//! saved file's name), for the person to check and post.

use super::{DialogsMsg, Open, PathFor, show};
use crate::app::{App, Message};
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::report::{
    Bundle, Collection, ProblemKind, Request, Words, before_sending, collect, latest_machine, new_issue_link,
    send::send, write_in_reports_folder,
};
use guesthouse_ui::PathKind;
use guesthouse_ui::areas::dialogs::{DialogsAction, DialogsField};
use std::fs;
use std::path::PathBuf;

pub const GATHERING: &str = "Gathering what goes in…";

/// The dialog as it stands.
#[derive(Debug, Default)]
pub struct Report {
    /// The machines when it opened; one past the last is none.
    pub machines: Vec<Machine>,
    pub machine: usize,
    /// The person chose a machine, so the latest to run doesn't take its place.
    chose: bool,
    pub kind: usize,
    pub guest_serial: bool,
    pub guest_logs: bool,
    pub description: String,
    pub contact: String,
    /// What was gathered for the choices as they stand; `None` while it is gathered.
    pub collected: Option<Collection>,
    /// Each new look gets a number, so an older one that ends late is ignored.
    looks: u32,
    /// It is being written or copied.
    pub writing: bool,
    /// Written in the reports folder, for the chooser to copy and the issue to name.
    pub bundle: Option<Bundle>,
    /// Where it was copied to.
    pub saved: Option<PathBuf>,
    /// It is being written and sent.
    pub sending: bool,
    /// The ID the server gave it, once sent.
    pub sent: Option<String>,
    /// Why the last try wasn't sent.
    pub send_problem: Option<String>,
}

impl Report {
    pub fn request(&self) -> Request {
        Request {
            machine: self.machines.get(self.machine).cloned(),
            kind: ProblemKind::ALL.get(self.kind).copied().unwrap_or_default(),
            guest_serial: self.guest_serial,
            guest_logs: self.guest_logs,
            app_facts: vec![("Window in the app".to_owned(), "GPUI".to_owned())],
        }
    }

    fn words(&self) -> Words {
        Words { description: self.description.clone(), contact: self.contact.clone() }
    }

    /// What it would hold, or that it is being gathered.
    pub fn contents(&self) -> String {
        self.collected.as_ref().map_or_else(|| GATHERING.to_owned(), contents_text)
    }

    /// What to say before it's sent or saved, when it would be thin.
    pub fn thin(&self) -> Option<String> {
        before_sending(self.collected.as_ref()?, self.request().kind)
    }

    /// Sent or saved: the choices are kept as they went.
    fn done(&self) -> bool {
        self.saved.is_some() || self.sent.is_some()
    }
}

fn report_mut(app: &mut App) -> Option<&mut Report> {
    match app.areas.dialogs.open.as_mut()? {
        Open::Report(report) => Some(report),
        _ => None,
    }
}

/// Opens Send Report on the machine that ran last, the kind of problem left at "Something else". It
/// takes the place of the log, whose own button asks for it. While another sheet or a question is open
/// it doesn't open, so a report half written stays.
pub fn open_report(app: &mut App) {
    app.more_menu_open = false;
    let another = !matches!(app.areas.dialogs.open, None | Some(Open::Log(..)));
    if another || app.palette.is_some() || app.question.is_some() || app.areas.new_machine.is_open() {
        return;
    }
    let report = Report {
        machines: app.machines.iter().map(|entry| entry.machine.clone()).collect(),
        machine: app.machines.len(),
        kind: ProblemKind::ALL.len() - 1,
        guest_serial: true,
        guest_logs: true,
        ..Report::default()
    };
    show(app, Open::Report(Box::new(report)));
    app.jobs.spawn("latest machine", |context| {
        Message::Dialogs(DialogsMsg::Latest(latest_machine(context).map(|machine| machine.id)))
    });
}

/// Send Report from outside the window, a screen's menu for one: it can't see what is open here. What
/// there is only to read makes way. Anything half done stays, and a message says why no report opens.
pub fn report_asked(app: &mut App) {
    let done = match &app.areas.dialogs.open {
        Some(Open::Report(report)) => report.done(),
        Some(Open::About | Open::Shortcuts | Open::PluginDetails(_)) => true,
        Some(Open::Log(..)) | None => false,
    };
    if done {
        app.areas.dialogs.open = None;
    }
    let writing = |app: &App| matches!(app.areas.dialogs.open, Some(Open::Report(_)));
    if writing(app) {
        // The one asked for is there already.
        return;
    }
    open_report(app);
    if !writing(app) {
        app.toast("Finish or close what is open first, then send the report.");
    }
}

/// Gathers again for what's chosen now. It's only reading, so it can run as often as a choice changes.
fn look(app: &mut App) {
    let Some(report) = report_mut(app) else { return };
    report.looks += 1;
    report.collected = None;
    let (number, request) = (report.looks, report.request());
    app.jobs.spawn("gather report", move |context| {
        Message::Dialogs(DialogsMsg::Gathered(number, Box::new(collect(context, &request))))
    });
}

pub fn act(app: &mut App, action: DialogsAction) {
    let Some(report) = report_mut(app) else { return };
    if (report.done() && action != DialogsAction::OpenReportIssue) || report.sending {
        return;
    }
    report.send_problem = None;
    match action {
        DialogsAction::ReportMachine(n) if n <= report.machines.len() => {
            report.machine = n;
            report.chose = true;
        }
        DialogsAction::ReportKind(n) if n < ProblemKind::ALL.len() => report.kind = n,
        DialogsAction::ToggleGuestSerial => report.guest_serial = !report.guest_serial,
        DialogsAction::ToggleGuestLogs => report.guest_logs = !report.guest_logs,
        DialogsAction::SaveReport => return save(app),
        DialogsAction::SendReport => return send_report(app),
        DialogsAction::OpenReportIssue => return issue(app),
        _ => return,
    }
    look(app);
}

fn save(app: &mut App) {
    let Some(report) = report_mut(app) else { return };
    let Some(collection) = report.collected.clone().filter(|_| !report.writing) else { return };
    report.writing = true;
    let words = report.words();
    app.jobs.spawn("write report", move |context| {
        let written = write_in_reports_folder(context, &collection, &words);
        Message::Dialogs(DialogsMsg::Written(written.map(Box::new).map_err(|failure| failure.0)))
    });
}

/// Writes it and sends it with the system's curl, as `guesthouse-report` does.
fn send_report(app: &mut App) {
    let Some(report) = report_mut(app) else { return };
    let Some(collection) = report.collected.clone().filter(|_| !report.writing) else { return };
    report.sending = true;
    let words = report.words();
    app.jobs.spawn("send report", move |context| {
        let sent = write_in_reports_folder(context, &collection, &words)
            .map_err(|failure| format!("The report couldn't be written: {}", failure.0))
            .and_then(|bundle| match send(&bundle) {
                Ok(id) => Ok((Box::new(bundle), id)),
                Err(failure) => Err(format!(
                    "It wasn't sent. {} It is still in {}, and Save to File… keeps a copy.",
                    failure.0,
                    bundle.path.display()
                )),
            });
        Message::Dialogs(DialogsMsg::Sent(sent))
    });
}

/// The issue, as the GTK app offers after sending: with the report's ID, or the saved file's name
/// where the ID would be.
fn issue(app: &mut App) {
    let Some(report) = report_mut(app) else { return };
    let Some(bundle) = report.bundle.clone() else { return };
    let description = report.description.clone();
    let file = bundle.path.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let name = report.sent.clone().unwrap_or(file);
    app.jobs.spawn("issue link", move |context| {
        Message::Dialogs(DialogsMsg::IssueLink(new_issue_link(context, &name, &bundle, &description)))
    });
}

pub fn typed(app: &mut App, field: DialogsField, value: String) {
    let Some(report) = report_mut(app) else { return };
    match field {
        DialogsField::ReportDescription => report.description = value,
        DialogsField::ReportContact => report.contact = value,
    }
}

/// Where to copy the written report: nothing if the chooser was cancelled.
pub fn chosen(app: &mut App, paths: Vec<PathBuf>) {
    let Some(report) = report_mut(app) else { return };
    let (Some(path), Some(bundle)) = (paths.into_iter().next(), report.bundle.clone()) else {
        report.writing = false;
        return;
    };
    app.jobs.spawn("copy report", move |_| {
        let copied = fs::copy(&bundle.path, &path).map(|_| path);
        Message::Dialogs(DialogsMsg::Copied(
            copied.map_err(|error| format!("The report couldn't be saved there: {error}")),
        ))
    });
}

pub fn took(app: &mut App, msg: DialogsMsg) {
    let home = app.context.paths.home.clone();
    let Some(report) = report_mut(app) else { return };
    match msg {
        DialogsMsg::Latest(id) => {
            if !report.chose {
                let found = id.and_then(|id| report.machines.iter().position(|machine| machine.id == id));
                report.machine = found.unwrap_or(report.machines.len());
            }
            look(app);
        }
        DialogsMsg::Gathered(number, collection) => {
            if number == report.looks {
                report.collected = Some(*collection);
            }
        }
        DialogsMsg::Written(Ok(bundle)) => {
            let name = bundle.path.file_name().map(|name| name.to_string_lossy().into_owned());
            report.bundle = Some(*bundle);
            app.choose_paths_as(
                PathKind::Save { folder: home, name },
                "Save Report",
                None,
                crate::actions::PathFor::Dialogs(PathFor::SaveReport),
            );
        }
        DialogsMsg::Written(Err(problem)) => {
            report.writing = false;
            app.problem(format!("The report couldn't be written: {problem}"));
        }
        DialogsMsg::Sent(sent) => {
            report.sending = false;
            match sent {
                Ok((bundle, id)) => {
                    report.bundle = Some(*bundle);
                    report.sent = Some(id);
                }
                Err(problem) => report.send_problem = Some(problem),
            }
        }
        DialogsMsg::Copied(copied) => {
            report.writing = false;
            match copied {
                Ok(path) => report.saved = Some(path),
                Err(problem) => app.problem(problem),
            }
        }
        _ => {}
    }
}

/// The files it holds, and what isn't in it and why, as the GTK app lists them.
pub fn contents_text(collection: &Collection) -> String {
    let mut lines: Vec<String> = collection.names().map(str::to_owned).collect();
    lines.push("description.txt, summary.json, manifest.txt".to_owned());
    if !collection.missing.is_empty() {
        lines.push(String::new());
        lines.push("Not in it:".to_owned());
        for missing in &collection.missing {
            lines.push(format!("{}: {}", missing.name, missing.reason));
            if let Some(how) = &missing.how {
                lines.push(format!("  to get it yourself: {how}"));
            }
        }
    }
    if !collection.notes.is_empty() {
        lines.push(String::new());
        lines.extend(collection.notes.iter().cloned());
    }
    lines.join("\n")
}
