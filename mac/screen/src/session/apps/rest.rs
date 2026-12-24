// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Viewer side of Osmose automatic rest and pause-wake coordination with the agent.
//!
//! All rest policy and timing live in the agent (`mac/host/src/agent/rest.rs`). The viewer only
//! reports whether Osmose is empty, tells the agent when a program is being opened or Show Screen
//! is chosen, and sends a wake-only continue when a paused window is clicked or typed into.

use super::{Desktop, Model, Phase, ScreenSession};
use serde_json::{Value, json};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// How often an empty Osmose viewer refreshes its report so the agent knows it is still alive.
const HEARTBEAT: Duration = Duration::from_secs(15);
/// Minimum interval between wake-on-input continue requests for a paused window.
const WAKE_DEBOUNCE: Duration = Duration::from_secs(5);
const ASK_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether this Osmose session is known to have zero windows and no pending launch on the normal
/// desktop.
pub(super) fn is_empty(
    phase: Phase,
    model: &Model,
    pending: usize,
    launches: usize,
    catalog: usize,
    ending: bool,
) -> bool {
    phase == Phase::Running
        && !ending
        && model.seq().is_some()
        && model.desktop_now() == Desktop::Normal
        && pending == 0
        && launches == 0
        && catalog == 0
        && model.windows().next().is_none()
}

fn is_unknown_variant(reply: &Value) -> bool {
    reply.get("ok").and_then(Value::as_bool) == Some(false)
        && reply.get("error").and_then(Value::as_str).is_some_and(|e| e.contains("unknown variant"))
}

#[derive(Default)]
pub(super) struct RestLink {
    last_reported: Option<bool>,
    last_sent: Option<Instant>,
    unsupported: bool,
    waking: Option<Instant>,
}

impl RestLink {
    pub(super) fn should_report(&mut self, empty: bool, now: Instant) -> Option<bool> {
        if self.unsupported {
            return None;
        }
        if self.last_reported != Some(empty) {
            self.last_reported = Some(empty);
            self.last_sent = Some(now);
            return Some(empty);
        }
        if empty && self.last_sent.is_none_or(|at| now.saturating_duration_since(at) >= HEARTBEAT) {
            self.last_sent = Some(now);
            return Some(true);
        }
        None
    }

    pub(super) fn may_wake(&mut self, now: Instant) -> bool {
        if self.waking.is_some_and(|at| now.saturating_duration_since(at) < WAKE_DEBOUNCE) {
            return false;
        }
        self.waking = Some(now);
        true
    }

    pub(super) fn on_reconnected(&mut self) {
        self.unsupported = false;
        self.last_reported = None;
        self.last_sent = None;
    }

    pub(super) fn on_resumed(&mut self) {
        self.waking = None;
    }

    pub(super) fn observe(&mut self, s: &ScreenSession, empty: bool, paused: bool, now: Instant) {
        if paused || !s.agent.is_connected() {
            self.last_reported = None;
            return;
        }
        if let Some(empty) = self.should_report(empty, now) {
            self.send_state(s, if empty { "empty" } else { "active" });
        }
    }

    /// Tells the agent a program is being opened so an in-flight rest check cannot pause the
    /// machine, and continues a paused machine for apps. Falls back to `continue` on older agents.
    pub(super) fn opening(&mut self, s: &ScreenSession, paused: bool) {
        self.last_reported = Some(false);
        self.last_sent = Some(Instant::now());
        if !s.agent.is_connected() {
            return;
        }
        if !self.unsupported {
            let reply = s
                .agent
                .ask(json!({"op": "app_windows", "machine": s.machine.id, "state": "opening"}), ASK_TIMEOUT);
            if !is_unknown_variant(&reply) {
                return;
            }
            self.unsupported = true;
        }
        if paused {
            let _ = s
                .agent
                .ask(json!({"op": "continue", "machine": s.machine.id, "for_apps": "open_app"}), ASK_TIMEOUT);
        }
    }

    pub(super) fn screen(&mut self, s: &ScreenSession) {
        self.last_reported = None;
        self.send_state(s, "screen");
    }

    pub(super) fn closed(&mut self, s: &ScreenSession) {
        self.last_reported = None;
        self.send_state(s, "closed");
    }

    /// Continues a paused machine when the user clicks or presses a key in a paused Osmose window,
    /// preserving whichever `for_apps` note the machine had.
    pub(super) fn wake_paused(&mut self, s: &Arc<ScreenSession>, now: Instant) {
        if !s.agent.is_connected() || !self.may_wake(now) {
            return;
        }
        let s = Arc::clone(s);
        thread::spawn(move || {
            let _ = s.agent.ask(
                json!({"op": "continue", "machine": s.machine.id, "for_apps": "wake_window"}),
                Duration::from_secs(5),
            );
        });
    }

    fn send_state(&mut self, s: &ScreenSession, state: &'static str) {
        if self.unsupported || !s.agent.is_connected() {
            return;
        }
        let reply =
            s.agent.ask(json!({"op": "app_windows", "machine": s.machine.id, "state": state}), ASK_TIMEOUT);
        if is_unknown_variant(&reply) {
            self.unsupported = true;
        }
    }
}

/// Reports Show Screen for a Windows viewer that never started an Osmose controller (for example,
/// a plain desktop window). Harmlessly ignored by older agents.
pub(super) fn report_screen_async(s: &Arc<ScreenSession>) {
    if s.machine.kind != guesthouse_core::launch::WINDOWS || !s.agent.is_connected() {
        return;
    }
    let s = Arc::clone(s);
    thread::spawn(move || {
        let _ = s
            .agent
            .ask(json!({"op": "app_windows", "machine": s.machine.id, "state": "screen"}), ASK_TIMEOUT);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_window_cells_core as cells;

    fn cell(popup: bool) -> cells::Cell {
        cells::Cell {
            id: "1".into(),
            pid: 1,
            exe: "notepad.exe".into(),
            app: String::new(),
            name: String::new(),
            cls: "Notepad".into(),
            title: "Notepad".into(),
            cell: cells::Rect { x: 0, y: 0, w: 400, h: 300 },
            frame: cells::Rect { x: 0, y: 0, w: 400, h: 300 },
            popup,
            parent: String::new(),
            owner: String::new(),
            rel: cells::Point { x: 0, y: 0 },
            state: cells::State::Shown,
            overflow: false,
            focus: false,
            caption: cells::Caption::default(),
            resizable: true,
            corner: 0,
            maximized: 0,
        }
    }

    #[test]
    fn empty_requires_running_helper_known_layout_normal_desktop_no_windows_and_no_launches() {
        let mut model = Model::new();
        assert!(!is_empty(Phase::Waiting, &model, 0, 0, 0, false));
        assert!(!is_empty(Phase::Running, &model, 0, 0, 0, false), "no layout yet");

        let screen = cells::Size { w: 1920, h: 1080 };
        model.layout(&cells::Layout { seq: 1, screen, cells: vec![] });
        assert!(is_empty(Phase::Running, &model, 0, 0, 0, false));
        assert!(!is_empty(Phase::Running, &model, 1, 0, 0, false), "pending launch");
        assert!(!is_empty(Phase::Running, &model, 0, 1, 0, false), "in-flight launch");
        assert!(!is_empty(Phase::Running, &model, 0, 0, 1, false), "catalog lookup");
        assert!(!is_empty(Phase::Running, &model, 0, 0, 0, true), "ending");

        model.desktop(Desktop::Secure);
        assert!(!is_empty(Phase::Running, &model, 0, 0, 0, false), "UAC desktop");
        model.desktop(Desktop::Normal);
        assert!(is_empty(Phase::Running, &model, 0, 0, 0, false));

        model.layout(&cells::Layout { seq: 2, screen, cells: vec![cell(false)] });
        assert!(!is_empty(Phase::Running, &model, 0, 0, 0, false), "window open");

        model.layout(&cells::Layout { seq: 3, screen, cells: vec![cell(true)] });
        assert!(is_empty(Phase::Running, &model, 0, 0, 0, false), "popup alone is not a window");
    }

    #[test]
    fn rest_link_reports_transitions_heartbeats_empty_and_debounces_wakes() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut link = RestLink::default();

        assert_eq!(link.should_report(false, at(0)), Some(false));
        assert_eq!(link.should_report(false, at(20)), None, "active does not heartbeat");
        assert_eq!(link.should_report(true, at(21)), Some(true));
        assert_eq!(link.should_report(true, at(35)), None);
        assert_eq!(link.should_report(true, at(36)), Some(true), "heartbeat after 15s");
        assert_eq!(link.should_report(false, at(37)), Some(false));

        assert!(link.may_wake(at(40)));
        assert!(!link.may_wake(at(44)));
        assert!(link.may_wake(at(45)));
        link.on_resumed();
        assert!(link.may_wake(at(46)));

        assert!(is_unknown_variant(
            &json!({"ok": false, "error": "not a request: unknown variant `app_windows`"})
        ));
        assert!(!is_unknown_variant(&json!({"ok": true})));
        assert!(!is_unknown_variant(&json!({"ok": false, "error": "machine not found"})));
    }
}
