// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ControlKind {
    Focus,
    Close,
    Resize,
    Minimize,
    Restore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ControlEntry {
    pub(super) kind: ControlKind,
    pub(super) id: String,
    pub(super) pid: u32,
    pub(super) sent_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ControlOutcome {
    None,
    /// The newest focus request succeeded and the model already shows the target or its modal focused.
    ConfirmedFocus,
    Refused {
        kind: &'static str,
        id: String,
        pid: u32,
        error: Option<&'static str>,
        show_screen: bool,
    },
    RedirectedFocus {
        from: String,
        pid: u32,
        to: Option<String>,
    },
}

#[derive(Default)]
pub(super) struct Controls {
    pub(super) entries: HashMap<u64, ControlEntry>,
    /// A window whose latest focus request was refused or redirected; withhold any stale `focus: true`
    /// still in `model` until a fresh layout arrives after that answer.
    pub(super) suppressed_focus: Option<(String, u32)>,
}

impl Controls {
    pub(super) fn track(&mut self, n: u64, req: &Request, model: &Model, now: Instant) {
        let (kind, id) = match req {
            Request::Blur => {
                self.entries.retain(|_, e| e.kind != ControlKind::Focus);
                self.suppressed_focus = None;
                return;
            }
            Request::Focus { id } => {
                self.entries.retain(|_, e| e.kind != ControlKind::Focus);
                self.suppressed_focus = None;
                (ControlKind::Focus, id)
            }
            Request::Close { id } => {
                self.entries.retain(|_, e| !(e.kind == ControlKind::Close && e.id == *id));
                (ControlKind::Close, id)
            }
            Request::Resize { id, .. } => {
                self.entries.retain(|_, e| !(e.kind == ControlKind::Resize && e.id == *id));
                (ControlKind::Resize, id)
            }
            Request::Minimize { id } => {
                self.entries.retain(|_, e| {
                    !(matches!(e.kind, ControlKind::Minimize | ControlKind::Restore) && e.id == *id)
                });
                (ControlKind::Minimize, id)
            }
            Request::Restore { id } => {
                self.entries.retain(|_, e| {
                    !(matches!(e.kind, ControlKind::Minimize | ControlKind::Restore) && e.id == *id)
                });
                (ControlKind::Restore, id)
            }
            _ => return,
        };
        if let Some(cell) = model.get(id).filter(|c| !c.popup) {
            self.entries.insert(n, ControlEntry { kind, id: id.clone(), pid: cell.pid, sent_at: now });
        }
    }

    pub(super) fn is_focus(&self, re: u64) -> bool {
        self.entries.get(&re).is_some_and(|e| e.kind == ControlKind::Focus)
    }

    pub(super) fn has_pending_focus(&self) -> bool {
        self.entries.values().any(|e| e.kind == ControlKind::Focus)
    }

    pub(super) fn suppressed_focus(&self) -> Option<&(String, u32)> {
        self.suppressed_focus.as_ref()
    }

    pub(super) fn expire_focus(&mut self, now: Instant) -> bool {
        let expired = self.entries.iter().find_map(|(&re, e)| {
            (e.kind == ControlKind::Focus && now.saturating_duration_since(e.sent_at) >= FOCUS_HOLD_MAX)
                .then_some(re)
        });
        if let Some(re) = expired
            && let Some(entry) = self.entries.remove(&re)
        {
            self.suppressed_focus = Some((entry.id, entry.pid));
            return true;
        }
        false
    }

    pub(super) fn on_layout(&mut self, model: &Model) {
        self.suppressed_focus = None;
        self.prune(model);
    }

    pub(super) fn prune(&mut self, model: &Model) {
        self.entries.retain(|_, e| model.get(&e.id).is_some_and(|c| !c.popup && c.pid == e.pid));
    }

    pub(super) fn finish(
        &mut self,
        re: u64,
        ok: bool,
        target: Option<&str>,
        model: &Model,
    ) -> ControlOutcome {
        let Some(entry) = self.entries.remove(&re) else {
            return ControlOutcome::None;
        };
        let Some(cell) = model.get(&entry.id).filter(|c| !c.popup && c.pid == entry.pid) else {
            return ControlOutcome::None;
        };
        if ok {
            if entry.kind == ControlKind::Focus {
                if let Some(actual) = target.filter(|t| !t.is_empty() && *t != entry.id) {
                    self.suppressed_focus = Some((entry.id.clone(), entry.pid));
                    let to = model
                        .get(actual)
                        .filter(|c| !c.popup && c.state == cells::State::Shown)
                        .map(|c| c.id.clone());
                    return ControlOutcome::RedirectedFocus { from: entry.id, pid: entry.pid, to };
                }
                self.suppressed_focus = None;
                let modal_focused = model.cells().iter().any(|c| !c.popup && c.focus && c.owner == entry.id);
                if cell.focus || modal_focused {
                    return ControlOutcome::ConfirmedFocus;
                }
            }
            return ControlOutcome::None;
        }
        match entry.kind {
            ControlKind::Focus => {
                self.suppressed_focus = Some((entry.id.clone(), entry.pid));
                ControlOutcome::Refused {
                    kind: "focus",
                    id: entry.id,
                    pid: entry.pid,
                    error: Some(
                        "Windows did not switch keyboard focus to this window. Choose Show Screen to use it on the Windows desktop.",
                    ),
                    show_screen: true,
                }
            }
            ControlKind::Close => ControlOutcome::Refused {
                kind: "close",
                id: entry.id,
                pid: entry.pid,
                error: Some(
                    "Windows did not close this window. Choose Show Screen to close it on the Windows desktop.",
                ),
                show_screen: true,
            },
            ControlKind::Resize => ControlOutcome::Refused {
                kind: "resize",
                id: entry.id,
                pid: entry.pid,
                error: None,
                show_screen: false,
            },
            ControlKind::Minimize => {
                if cell.state == cells::State::Minimized {
                    return ControlOutcome::None;
                }
                ControlOutcome::Refused {
                    kind: "minimize",
                    id: entry.id,
                    pid: entry.pid,
                    error: None,
                    show_screen: false,
                }
            }
            ControlKind::Restore => {
                if cell.state != cells::State::Minimized {
                    return ControlOutcome::None;
                }
                ControlOutcome::Refused {
                    kind: "restore",
                    id: entry.id,
                    pid: entry.pid,
                    error: None,
                    show_screen: false,
                }
            }
        }
    }
}

pub(super) fn cells_for_ui(
    cells: &[cells::Cell],
    hold_focus: bool,
    suppressed: Option<&(String, u32)>,
) -> Vec<cells::Cell> {
    if !hold_focus && suppressed.is_none() {
        return cells.to_vec();
    }
    cells
        .iter()
        .map(|c| {
            let hide = hold_focus || suppressed.is_some_and(|(id, pid)| c.id == *id && c.pid == *pid);
            if hide && c.focus { cells::Cell { focus: false, ..c.clone() } } else { c.clone() }
        })
        .collect()
}

pub(super) fn reidentified_cells(old: &Model, layout: &cells::Layout) -> Vec<String> {
    layout
        .cells
        .iter()
        .filter(|c| !c.popup && !c.app.is_empty())
        .filter(|c| old.get(&c.id).is_some_and(|prev| !prev.popup && prev.pid == c.pid && prev.app != c.app))
        .map(|c| c.id.clone())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IconRequest {
    pub(super) id: String,
    pub(super) pid: u32,
    pub(super) app: String,
}

#[derive(Default)]
pub(super) struct PendingIcons {
    pub(super) by_req: HashMap<u64, IconRequest>,
    pub(super) by_window: HashMap<String, u64>,
}

impl PendingIcons {
    pub(super) fn track(&mut self, n: u64, cell: &cells::Cell) {
        if cell.popup {
            return;
        }
        if let Some(old) = self.by_window.insert(cell.id.clone(), n) {
            self.by_req.remove(&old);
        }
        self.by_req.insert(n, IconRequest { id: cell.id.clone(), pid: cell.pid, app: cell.app.clone() });
    }

    pub(super) fn prune(&mut self, model: &Model) {
        self.by_req.retain(|&re, req| {
            let keep = model.get(&req.id).is_some_and(|c| !c.popup && c.pid == req.pid && c.app == req.app);
            if !keep && self.by_window.get(&req.id) == Some(&re) {
                self.by_window.remove(&req.id);
            }
            keep
        });
    }

    pub(super) fn take(&mut self, re: u64, model: &Model) -> Option<(String, u32)> {
        let req = self.by_req.remove(&re)?;
        if self.by_window.get(&req.id) == Some(&re) {
            self.by_window.remove(&req.id);
        }
        model
            .get(&req.id)
            .is_some_and(|c| !c.popup && c.pid == req.pid && c.app == req.app)
            .then_some((req.id, req.pid))
    }

    #[cfg(test)]
    pub(super) fn contains(&self, re: u64) -> bool {
        self.by_req.contains_key(&re)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.by_req.len()
    }
}

pub(super) fn answer_target(line: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct FocusTarget {
        target: Option<String>,
    }
    serde_json::from_str::<FocusTarget>(line).ok()?.target
}

#[derive(Default)]
pub(super) struct ScaleAsk {
    pub(super) asked: Option<u64>,
    pub(super) refused: u32,
    pub(super) again: Option<Instant>,
}

/// Limits how often in-session modal error sheets can appear from a broken or hostile helper.
#[derive(Default)]
pub(super) struct ErrorGate {
    pub(super) recent: VecDeque<Instant>,
}

impl ErrorGate {
    pub(super) const COOLDOWN: Duration = Duration::from_secs(3);
    pub(super) const WINDOW: Duration = Duration::from_secs(30);
    pub(super) const MAX_IN_WINDOW: usize = 3;

    pub(super) fn allow(&mut self, now: Instant) -> bool {
        while self.recent.front().is_some_and(|&t| now.saturating_duration_since(t) >= Self::WINDOW) {
            self.recent.pop_front();
        }
        if self.recent.back().is_some_and(|&last| now.saturating_duration_since(last) < Self::COOLDOWN) {
            return false;
        }
        if self.recent.len() >= Self::MAX_IN_WINDOW {
            return false;
        }
        self.recent.push_back(now);
        true
    }
}
