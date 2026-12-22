// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the app says when something of a machine dies: a start that failed, a machine that
//! stopped unexpectedly in the middle of a run, its graphics process lost or taken over by
//! another, and its screen window that closed by itself. The words are made here, from the
//! agent's state line (`MachineState`), for the notification and the card's banner alike.

use std::path::PathBuf;

use guesthouse_core::protocol::{FAILURE_RUN, FAILURE_START, MachineState};

use super::App;

/// Something to tell: a title, and what happened in a line or two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// In title case, as a notification has it ("Machine Stopped Unexpectedly").
    pub title: &'static str,
    /// What happened: the reason and where its log is.
    pub detail: String,
}

impl Note {
    /// The title in sentence case, as a banner has it ("Machine stopped unexpectedly").
    pub fn heading(&self) -> String {
        let mut words = self.title.split(' ');
        let first = words.next().unwrap_or_default().to_string();
        words.fold(first, |text, word| text + " " + &word.to_lowercase())
    }

    /// The few words a machine's status shows in place of "Off" ("Stopped unexpectedly").
    pub fn status(&self) -> String {
        let heading = self.heading();
        match heading.strip_prefix("Machine ") {
            Some(rest) => {
                let mut chars = rest.chars();
                chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
            }
            None => heading,
        }
    }
}

/// What a failed machine's state says. An older agent does not say whether it failed at the start
/// or later, so neither is claimed for it.
pub fn failure(st: &MachineState) -> Option<Note> {
    if st.state != "failed" {
        return None;
    }
    let lost = st.graphics.as_ref().is_some_and(|news| news.lost);
    let title = match st.failure.as_deref() {
        Some(FAILURE_RUN) if lost => "Graphics Process Lost",
        Some(FAILURE_RUN) => "Machine Stopped Unexpectedly",
        Some(FAILURE_START) => "Machine Failed to Start",
        _ => "Machine Failed",
    };
    let mut detail = st
        .reason
        .clone()
        .filter(|reason| !reason.is_empty())
        .unwrap_or_else(|| "Something went wrong.".into());
    if let Some(log) = st.log.as_deref() {
        detail = format!("{}. Log: {log}", detail.trim_end_matches('.'));
    }
    Some(Note { title, detail })
}

/// A graphics process that ended and was replaced while the machine runs on, when `st` tells of
/// more such ends than `before` did.
pub fn graphics_restarted(before: Option<&MachineState>, st: &MachineState) -> Option<Note> {
    let restarts = |state: &MachineState| state.graphics.as_ref().map_or(0, |news| news.restarts);
    let news = st.graphics.as_ref()?;
    if news.lost || restarts(st) <= before.map_or(0, restarts) {
        return None;
    }
    Some(Note { title: "Graphics Process Restarted", detail: restarted_detail(news) })
}

/// What a running machine's card says of graphics processes that ended in this run.
pub fn graphics_banner(st: &MachineState) -> Option<Note> {
    let news = st.graphics.as_ref().filter(|news| news.restarts > 0 && !news.lost)?;
    (st.state == "running")
        .then(|| Note { title: "Graphics Process Restarted", detail: restarted_detail(news) })
}

fn restarted_detail(news: &guesthouse_core::protocol::GraphicsNews) -> String {
    let times = if news.restarts == 1 { "once".to_string() } else { format!("{} times", news.restarts) };
    let said = news.said.as_deref().map(|said| format!(" Its last words: {said}.")).unwrap_or_default();
    format!(
        "The graphics process ended {times} in this run and another took its place; the machine runs on. If the screen stays dark, restart the machine.{said}"
    )
}

/// A screen window (`guesthouse-screen`) that ended by itself, not closed by the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenClosed {
    pub machine: String,
    /// How it ended, in words ("it crashed (signal 11, SIGSEGV)").
    pub how: String,
    /// Where its output is.
    pub log: Option<PathBuf>,
}

/// What to say of a screen window that closed by itself. Its machine still running is what makes
/// it news: a reopen is one Show Screen away.
pub fn screen_closed(name: &str, closed: &ScreenClosed, machine_running: bool) -> String {
    let log = closed.log.as_ref().map(|log| format!(" Its log: {}.", log.display())).unwrap_or_default();
    let again = if machine_running { " Show Screen opens it again." } else { "" };
    format!("The screen of {name} closed unexpectedly: {}.{log}{again}", closed.how)
}

impl App {
    /// The name a machine is shown with, else its id.
    fn shown_name(&self, id: &str) -> String {
        self.entry(id).map_or_else(|| id.to_string(), |entry| entry.machine.name.clone())
    }

    /// Notifies what a new state line tells beyond its state: a failure, how it came, and a
    /// graphics process that was replaced.
    pub(super) fn tell_what_died(&mut self, before: Option<&MachineState>, st: &MachineState) {
        let name = self.shown_name(&st.machine);
        if let Some(note) = failure(st) {
            self.shell.notify(
                &format!("failed.{}", st.machine),
                note.title,
                &format!("{name}: {}", note.detail),
            );
            self.push_log(format!("{name}: {}: {}", note.heading(), note.detail));
        }
        if let Some(note) = graphics_restarted(before, st) {
            self.shell.notify(
                &format!("graphics.{}", st.machine),
                note.title,
                &format!("{name}: {}", note.detail),
            );
            self.push_log(format!("{name}: {}: {}", note.heading(), note.detail));
        }
    }

    /// A screen window ended by itself.
    pub(super) fn tell_screen_closed(&mut self, closed: ScreenClosed) {
        let running = self.entry(&closed.machine).is_some_and(|entry| entry.is_busy());
        let text = screen_closed(&self.shown_name(&closed.machine), &closed, running);
        self.push_log(text.clone());
        if running {
            self.set_toast(text, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_core::protocol::GraphicsNews;

    fn state(state: &str, failure: Option<&str>, reason: &str) -> MachineState {
        MachineState {
            machine: "win".into(),
            state: state.into(),
            reason: Some(reason.into()),
            failure: failure.map(String::from),
            log: Some("/Run/win/qemu.log".into()),
            ..MachineState::default()
        }
    }

    #[test]
    fn a_start_failure_a_crash_mid_run_and_a_lost_graphics_process_are_told_apart() {
        let start = failure(&state("failed", Some("start"), "cannot open disk")).unwrap();
        assert_eq!(start.title, "Machine Failed to Start");
        assert_eq!(start.heading(), "Machine failed to start");
        assert_eq!(start.detail, "cannot open disk. Log: /Run/win/qemu.log");

        let crash = failure(&state("failed", Some("run"), "QEMU was ended by signal 9 (SIGKILL)")).unwrap();
        assert_eq!(crash.title, "Machine Stopped Unexpectedly");
        assert_eq!(crash.detail, "QEMU was ended by signal 9 (SIGKILL). Log: /Run/win/qemu.log");

        let mut lost = state("failed", Some("run"), "The graphics process ended: gone");
        lost.graphics = Some(GraphicsNews { restarts: 0, lost: true, said: Some("gone".into()) });
        lost.log = Some("/Run/win/host.out".into());
        let lost = failure(&lost).unwrap();
        assert_eq!(lost.title, "Graphics Process Lost");
        assert_eq!(lost.heading(), "Graphics process lost");
        assert_eq!(lost.detail, "The graphics process ended: gone. Log: /Run/win/host.out");

        // An older agent's line says neither, and is not called a start failure.
        let mut old = state("failed", None, "QEMU exited with status 3");
        old.log = None;
        let old = failure(&old).unwrap();
        assert_eq!((old.title, old.detail.as_str()), ("Machine Failed", "QEMU exited with status 3"));
        assert_eq!(failure(&state("running", None, "")), None);
    }

    #[test]
    fn a_failed_machines_status_says_how_in_a_few_words() {
        let status = |failure: Option<&str>, lost: bool| {
            let mut st = state("failed", failure, "x");
            st.graphics = lost.then_some(GraphicsNews { restarts: 0, lost: true, said: None });
            super::failure(&st).unwrap().status()
        };
        assert_eq!(status(Some("run"), false), "Stopped unexpectedly");
        assert_eq!(status(Some("start"), false), "Failed to start");
        assert_eq!(status(Some("run"), true), "Graphics process lost");
        assert_eq!(status(None, false), "Failed");
    }

    #[test]
    fn a_graphics_process_taken_over_is_told_once_per_end_and_shown_while_running() {
        let mut before = state("running", None, "");
        let mut now = before.clone();
        now.graphics = Some(GraphicsNews { restarts: 1, lost: false, said: Some("panic".into()) });
        let note = graphics_restarted(Some(&before), &now).unwrap();
        assert_eq!(note.title, "Graphics Process Restarted");
        assert!(note.detail.starts_with("The graphics process ended once in this run"), "{}", note.detail);
        assert!(note.detail.ends_with("Its last words: panic."), "{}", note.detail);
        assert_eq!(graphics_restarted(Some(&now), &now), None);
        before.graphics = now.graphics.clone();
        now.graphics.as_mut().unwrap().restarts = 2;
        assert!(graphics_restarted(Some(&before), &now).unwrap().detail.contains("2 times"));
        assert!(graphics_banner(&now).is_some());
        now.state = "off".into();
        assert!(graphics_banner(&now).is_none());
    }

    #[test]
    fn a_screen_that_closed_by_itself_says_how_and_where_its_log_is() {
        let closed = ScreenClosed {
            machine: "win".into(),
            how: "it crashed (signal 11, SIGSEGV)".into(),
            log: Some("/Run/win/screen.log".into()),
        };
        assert_eq!(
            screen_closed("Windows 11", &closed, true),
            "The screen of Windows 11 closed unexpectedly: it crashed (signal 11, SIGSEGV). Its log: /Run/win/screen.log. Show Screen opens it again."
        );
        assert!(!screen_closed("Windows 11", &closed, false).contains("Show Screen"));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod app_tests {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, mpsc};

    use guesthouse_core::protocol::{GraphicsNews, MachineState};

    use crate::agent::{AgentEvent, AgentPacket};
    use crate::app::App;
    use crate::app::message::AppMsg;
    use crate::args::{AgentMode, LaunchOptions};
    use crate::shell::native::MockShell;

    fn app(support: &std::path::Path, shell: Arc<MockShell>) -> App {
        let (tx, _rx) = mpsc::channel();
        let opts = LaunchOptions {
            agent_mode: Some(AgentMode::Socket),
            fake_agent: Some(PathBuf::from("/nonexistent/fake-agent")),
            ..Default::default()
        };
        App::new(&opts, support.to_path_buf(), true, shell, tx, Arc::new(AtomicUsize::new(0)))
    }

    fn told(app: &mut App, state: MachineState) {
        app.handle_message(AppMsg::Agent(AgentEvent::Packet(Box::new(AgentPacket::State(state)))));
    }

    fn line(machine: &str, state: &str) -> MachineState {
        MachineState { machine: machine.into(), state: state.into(), ..MachineState::default() }
    }

    #[test]
    fn the_app_tells_a_crash_mid_run_a_failed_start_and_a_replaced_graphics_process_apart() {
        let tmp = tempfile::tempdir().unwrap();
        let shell = Arc::new(MockShell::new());
        let mut app = app(tmp.path(), shell.clone());

        told(&mut app, line("win", "running"));
        let mut crashed = line("win", "failed");
        crashed.reason = Some("QEMU was ended by signal 9 (SIGKILL)".into());
        crashed.failure = Some("run".into());
        crashed.log = Some("/Run/win/qemu.log".into());
        told(&mut app, crashed.clone());
        // The same line again is not news.
        told(&mut app, crashed);

        let mut refused = line("lin", "failed");
        refused.reason = Some("qemu: cannot open disk".into());
        refused.failure = Some("start".into());
        told(&mut app, refused);

        told(&mut app, line("gfx", "running"));
        let mut replaced = line("gfx", "running");
        replaced.graphics = Some(GraphicsNews { restarts: 1, lost: false, said: Some("panic".into()) });
        told(&mut app, replaced);

        let notes = shell.notifications.lock().unwrap().clone();
        let titles: Vec<&str> = notes.iter().map(|(_, title, _)| title.as_str()).collect();
        assert_eq!(
            titles,
            ["Machine Stopped Unexpectedly", "Machine Failed to Start", "Graphics Process Restarted"],
            "{notes:?}"
        );
        assert_eq!(notes[0].2, "win: QEMU was ended by signal 9 (SIGKILL). Log: /Run/win/qemu.log");
        assert_eq!(notes[1].2, "lin: qemu: cannot open disk");
    }
}
