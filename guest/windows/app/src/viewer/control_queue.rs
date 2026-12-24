//! Pending window-control requests and focus-intent ordering for the app-windows helper.
//! Kept portable so focus superseding, blur cancellation, restore gating and disabled-owner
//! redirection are unit-tested off Windows too.

pub type WinId = isize;

/// Distinct later ticks a focus target must stay foreground before answering `ok`.
pub const FOCUS_SETTLE_TICKS: u8 = 2;

#[derive(Clone, Copy, Debug)]
pub struct Timings {
    pub restore_retry_ms: i64,
    pub focus_retry_ms: i64,
    pub focus_settle_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Minimize,
    Restore,
    Focus,
    Resize { w: i32, h: i32 },
}

pub struct Entry<L> {
    pub link: L,
    pub n: i64,
    pub kind: Kind,
    pub requested: WinId,
    pub win: WinId,
    pub turn: u64,
    pub deadline: i64,
    pub next_try: i64,
    pub fg_since: Option<i64>,
    pub fg_last: i64,
    pub fg_ticks: u8,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reply<L> {
    pub link: L,
    pub n: i64,
    pub ok: bool,
    pub error: &'static str,
    /// Present only when a focus request succeeded by activating an enabled popup of a disabled owner.
    pub target: Option<WinId>,
}

pub trait Platform {
    fn is_window(&mut self, h: WinId) -> bool;
    fn is_iconic(&mut self, h: WinId) -> bool;
    fn foreground_window(&mut self) -> WinId;
    fn focus_target(&mut self, h: WinId) -> WinId;
    fn show_minimize(&mut self, h: WinId);
    /// Restores a minimized window without activating it (`SW_SHOWNOACTIVATE`).
    fn show_restore(&mut self, h: WinId);
    fn give_focus(&mut self, h: WinId) -> bool;
    fn frame_size(&mut self, h: WinId) -> Option<(i32, i32)>;
}

pub struct ControlQueue<L> {
    entries: Vec<Entry<L>>,
    focus_gen: u64,
    focus_intent: Option<WinId>,
}

impl<L> Default for ControlQueue<L> {
    fn default() -> Self {
        Self { entries: Vec::new(), focus_gen: 0, focus_intent: None }
    }
}

impl<L> ControlQueue<L> {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The windows that still have a size to take.
    pub fn resizing(&self) -> Vec<WinId> {
        self.entries.iter().filter(|e| matches!(e.kind, Kind::Resize { .. })).map(|e| e.win).collect()
    }

    fn cancel_where(
        &mut self,
        mut pred: impl FnMut(&Entry<L>) -> bool,
        error: &'static str,
    ) -> Vec<Reply<L>> {
        let mut replies = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());
        for entry in std::mem::take(&mut self.entries) {
            if pred(&entry) {
                replies.push(Reply { link: entry.link, n: entry.n, ok: false, error, target: None });
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        replies
    }

    /// Supersedes any older pending focus request so the newest selection always wins.
    pub fn push_focus(
        &mut self,
        link: L,
        n: i64,
        requested: WinId,
        target: WinId,
        now: i64,
        wait_ms: i64,
    ) -> Vec<Reply<L>> {
        let superseded =
            self.cancel_where(|e| matches!(e.kind, Kind::Focus), "superseded by a newer focus request");
        self.focus_gen += 1;
        self.focus_intent = Some(target);
        self.entries.push(Entry {
            link,
            n,
            kind: Kind::Focus,
            requested,
            win: target,
            turn: self.focus_gen,
            deadline: now + wait_ms,
            next_try: 0,
            fg_since: None,
            fg_last: 0,
            fg_ticks: 0,
        });
        superseded
    }

    /// Cancels pending focus retries and clears the active focus intent when the host leaves the guest.
    pub fn blur(&mut self) -> Vec<Reply<L>> {
        self.focus_gen += 1;
        self.focus_intent = None;
        self.cancel_where(|e| matches!(e.kind, Kind::Focus), "focus cancelled")
    }

    /// Queues a restore and records it as the latest focus intent, superseding stale focus retries for other windows.
    pub fn push_restore(
        &mut self,
        link: L,
        n: i64,
        win: WinId,
        target: WinId,
        now: i64,
        wait_ms: i64,
    ) -> Vec<Reply<L>> {
        let superseded = self.cancel_where(
            |e| {
                matches!(e.kind, Kind::Minimize | Kind::Restore) && e.win == win
                    || matches!(e.kind, Kind::Focus) && e.win != target
            },
            "superseded by a newer request",
        );
        self.focus_gen += 1;
        self.focus_intent = Some(target);
        self.entries.push(Entry {
            link,
            n,
            kind: Kind::Restore,
            requested: win,
            win,
            turn: self.focus_gen,
            deadline: now + wait_ms,
            next_try: 0,
            fg_since: None,
            fg_last: 0,
            fg_ticks: 0,
        });
        superseded
    }

    /// Queues a minimize and cancels opposing pending restore or focus retries for the same window.
    pub fn push_minimize(&mut self, link: L, n: i64, win: WinId, now: i64, wait_ms: i64) -> Vec<Reply<L>> {
        let superseded = self.cancel_where(
            |e| {
                matches!(e.kind, Kind::Minimize | Kind::Restore) && e.win == win
                    || matches!(e.kind, Kind::Focus) && (e.requested == win || e.win == win)
            },
            "superseded by a newer request",
        );
        if self.focus_intent == Some(win) {
            self.focus_gen += 1;
            self.focus_intent = None;
        }
        self.entries.push(Entry {
            link,
            n,
            kind: Kind::Minimize,
            requested: win,
            win,
            turn: 0,
            deadline: now + wait_ms,
            next_try: 0,
            fg_since: None,
            fg_last: 0,
            fg_ticks: 0,
        });
        superseded
    }

    /// Queues a resize, superseding any older pending resize for the same window.
    pub fn push_resize(
        &mut self,
        link: L,
        n: i64,
        win: WinId,
        size: (i32, i32),
        now: i64,
        wait_ms: i64,
    ) -> Vec<Reply<L>> {
        let superseded = self.cancel_where(
            |e| matches!(e.kind, Kind::Resize { .. }) && e.win == win,
            "superseded by a newer resize request",
        );
        self.entries.push(Entry {
            link,
            n,
            kind: Kind::Resize { w: size.0, h: size.1 },
            requested: win,
            win,
            turn: 0,
            deadline: now + wait_ms,
            next_try: 0,
            fg_since: None,
            fg_last: 0,
            fg_ticks: 0,
        });
        superseded
    }

    /// Advances all pending control requests against the platform and returns completed answers.
    pub fn tick<P: Platform>(&mut self, now: i64, timings: Timings, p: &mut P) -> Vec<Reply<L>> {
        let all = std::mem::take(&mut self.entries);
        let mut left = Vec::new();
        let mut replies = Vec::new();
        for mut e in all {
            let (mut done, mut ok) = (false, false);
            let failure;
            let mut target = None;
            let check = if matches!(e.kind, Kind::Focus) { e.requested } else { e.win };
            if !p.is_window(check) {
                done = true;
                failure = "the window is gone";
            } else {
                match e.kind {
                    Kind::Minimize => {
                        if p.is_iconic(e.win) {
                            done = true;
                            ok = true;
                        } else if now >= e.next_try {
                            p.show_minimize(e.win);
                            e.next_try = now + timings.restore_retry_ms * 2;
                        }
                        failure = "Windows did not minimize the window";
                    }
                    Kind::Restore => {
                        // A restore asked for during the minimize animation is ignored, so it is asked again until the window is up.
                        if !p.is_iconic(e.win) {
                            done = true;
                            ok = true;
                            let want = p.focus_target(e.win);
                            if e.turn == self.focus_gen || self.focus_intent == Some(want) {
                                p.give_focus(want);
                            }
                        } else if now >= e.next_try {
                            p.show_restore(e.win);
                            e.next_try = now + timings.restore_retry_ms;
                        }
                        failure = "Windows did not restore the window";
                    }
                    Kind::Focus => {
                        let want = p.focus_target(e.requested);
                        if want != e.win {
                            e.win = want;
                            e.fg_since = None;
                            e.fg_ticks = 0;
                            e.next_try = 0;
                            if self.focus_gen == e.turn {
                                self.focus_intent = Some(want);
                            }
                        }
                        // Windows can carry out an earlier SetForegroundWindow asynchronously or
                        // hand focus through ApplicationFrameHost. Only confirm once the target
                        // has held the foreground across the settle window.
                        if p.foreground_window() == want {
                            match e.fg_since {
                                None => {
                                    e.fg_since = Some(now);
                                    e.fg_last = now;
                                    e.fg_ticks = 0;
                                }
                                Some(since) => {
                                    if now > e.fg_last {
                                        e.fg_last = now;
                                        e.fg_ticks = e.fg_ticks.saturating_add(1);
                                    }
                                    if e.fg_ticks >= FOCUS_SETTLE_TICKS
                                        && now.saturating_sub(since) >= timings.focus_settle_ms
                                    {
                                        done = true;
                                        ok = true;
                                    }
                                }
                            }
                        } else {
                            if e.fg_since.is_some() {
                                e.fg_since = None;
                                e.fg_ticks = 0;
                                e.next_try = 0;
                            }
                            if now >= e.next_try {
                                if p.give_focus(want) {
                                    e.fg_since = Some(now);
                                    e.fg_last = now;
                                    e.fg_ticks = 0;
                                }
                                e.next_try = now + timings.focus_retry_ms;
                            }
                        }
                        if ok && want != e.requested {
                            target = Some(want);
                        }
                        failure = "Windows kept the focus elsewhere";
                    }
                    Kind::Resize { w, h: want_h } => {
                        if p.frame_size(e.win) == Some((w, want_h)) {
                            done = true;
                            ok = true;
                        }
                        failure = "the window did not take the size";
                    }
                }
            }
            if !done && now >= e.deadline {
                done = true;
            }
            if done {
                replies.push(Reply { link: e.link, n: e.n, ok, error: failure, target });
            } else {
                left.push(e);
            }
        }
        // Requests added while ticking go after the remaining entries.
        left.append(&mut self.entries);
        self.entries = left;
        replies
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[derive(Default)]
    struct FakeWin {
        live: HashSet<WinId>,
        iconic: HashSet<WinId>,
        fg: WinId,
        modal_of: HashMap<WinId, WinId>,
        allow_focus: HashSet<WinId>,
        frames: HashMap<WinId, (i32, i32)>,
        focus_calls: Vec<WinId>,
        restore_calls: Vec<WinId>,
        minimize_calls: Vec<WinId>,
    }

    impl Platform for FakeWin {
        fn is_window(&mut self, h: WinId) -> bool {
            self.live.contains(&h)
        }
        fn is_iconic(&mut self, h: WinId) -> bool {
            self.iconic.contains(&h)
        }
        fn foreground_window(&mut self) -> WinId {
            self.fg
        }
        fn focus_target(&mut self, h: WinId) -> WinId {
            self.modal_of.get(&h).copied().unwrap_or(h)
        }
        fn show_minimize(&mut self, h: WinId) {
            self.minimize_calls.push(h);
        }
        fn show_restore(&mut self, h: WinId) {
            self.restore_calls.push(h);
        }
        fn give_focus(&mut self, h: WinId) -> bool {
            self.focus_calls.push(h);
            if self.allow_focus.contains(&h) {
                self.fg = h;
                true
            } else {
                false
            }
        }
        fn frame_size(&mut self, h: WinId) -> Option<(i32, i32)> {
            self.frames.get(&h).copied()
        }
    }

    const TIMINGS: Timings = Timings { restore_retry_ms: 60, focus_retry_ms: 100, focus_settle_ms: 80 };

    #[test]
    fn old_focus_cannot_win_after_new_success() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.extend([10, 20, 30]);
        p.fg = 30;
        // A (10) is refused at first; B (20) will be accepted.
        p.allow_focus.insert(20);

        assert!(q.push_focus(1, 1, 10, 10, 0, 800).is_empty());
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());
        assert_eq!(p.focus_calls, [10]);
        assert_eq!(p.fg, 30);

        // Selecting B supersedes A immediately and answers A as superseded.
        let sup = q.push_focus(1, 2, 20, 20, 50, 800);
        assert_eq!(sup.len(), 1);
        assert_eq!((sup[0].n, sup[0].ok), (1, false));
        // B takes foreground at 50 and settles across two later ticks (90, 130).
        assert!(q.tick(50, TIMINGS, &mut p).is_empty());
        assert!(q.tick(90, TIMINGS, &mut p).is_empty());
        let done = q.tick(130, TIMINGS, &mut p);
        assert_eq!(
            done,
            vec![Reply { link: 1, n: 2, ok: true, error: "Windows kept the focus elsewhere", target: None }]
        );
        assert_eq!(p.fg, 20);
        assert!(q.is_empty());

        // Even if A would now succeed, no late retry can reactivate A.
        p.allow_focus.insert(10);
        assert!(q.tick(200, TIMINGS, &mut p).is_empty());
        assert_eq!(p.fg, 20);
        assert_eq!(p.focus_calls, [10, 20]);
    }

    #[test]
    fn blur_cancels_pending_focus_and_gates_restore_activation() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.extend([10, 20]);
        p.iconic.insert(20);
        p.allow_focus.extend([10, 20]);

        // Focus A fails initially (not allowed yet).
        p.allow_focus.remove(&10);
        assert!(q.push_focus(1, 1, 10, 10, 0, 800).is_empty());
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());
        // Host deactivates (Blur): pending focus is cancelled and answered.
        let cancelled = q.blur();
        assert_eq!(cancelled.len(), 1);
        assert_eq!((cancelled[0].n, cancelled[0].ok), (1, false));
        assert!(q.is_empty());

        // Restore B starts, then Blur happens before B finishes restoring.
        assert!(q.push_restore(1, 2, 20, 20, 100, 3000).is_empty());
        assert!(q.tick(100, TIMINGS, &mut p).is_empty());
        assert!(q.blur().is_empty());
        p.iconic.remove(&20);
        let done = q.tick(160, TIMINGS, &mut p);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].n, done[0].ok), (2, true));
        // Because Blur superseded the restore intent, give_focus was NOT called for B.
        assert_eq!(p.focus_calls, [10]);
        assert_eq!(p.fg, 0);
    }

    #[test]
    fn restore_after_newer_focus_does_not_steal_keyboard() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.extend([10, 20]);
        p.iconic.insert(10);
        p.allow_focus.extend([10, 20]);

        assert!(q.push_restore(1, 1, 10, 10, 0, 3000).is_empty());
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());
        // While A is restoring, user focuses B.
        assert!(q.push_focus(1, 2, 20, 20, 40, 800).is_empty());
        assert!(q.tick(40, TIMINGS, &mut p).is_empty());
        assert!(q.tick(80, TIMINGS, &mut p).is_empty());
        let done = q.tick(120, TIMINGS, &mut p);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].n, done[0].ok), (2, true));
        assert_eq!(p.fg, 20);

        // Now A finishes restoring: restore succeeds, but B keeps the keyboard.
        p.iconic.remove(&10);
        let done = q.tick(160, TIMINGS, &mut p);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].n, done[0].ok), (1, true));
        assert_eq!(p.fg, 20);
        assert_eq!(p.focus_calls, [20]);
    }

    #[test]
    fn restore_after_newer_focus_and_blur_never_activates_a() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.extend([10, 20]);
        p.iconic.insert(10);
        p.allow_focus.extend([10, 20]);

        // Restore A while it is still minimized.
        assert!(q.push_restore(1, 1, 10, 10, 0, 3000).is_empty());
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());
        assert_eq!(p.restore_calls, [10]);
        assert_eq!(p.fg, 0);

        // Focus B settles, then blur clears focus intent.
        assert!(q.push_focus(1, 2, 20, 20, 20, 800).is_empty());
        assert!(q.tick(20, TIMINGS, &mut p).is_empty());
        assert!(q.tick(60, TIMINGS, &mut p).is_empty());
        let done = q.tick(100, TIMINGS, &mut p);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].n, done[0].ok), (2, true));
        assert_eq!(p.fg, 20);
        assert!(q.blur().is_empty());

        // A is still minimized on the next retry: show_restore retries without activating A.
        assert!(q.tick(140, TIMINGS, &mut p).is_empty());
        assert_eq!(p.restore_calls, [10, 10, 10]);
        assert_eq!(p.focus_calls, [20]);
        assert_eq!(p.fg, 20);

        // When A finally un-minimizes, restore completes without giving focus to A.
        p.iconic.remove(&10);
        let done = q.tick(200, TIMINGS, &mut p);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].n, done[0].ok), (1, true));
        assert_eq!(p.focus_calls, [20]);
        assert_eq!(p.fg, 20);
    }

    #[test]
    fn restore_activates_only_when_still_current_focus_intent() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.insert(10);
        p.iconic.insert(10);
        p.allow_focus.insert(10);

        assert!(q.push_restore(1, 1, 10, 10, 0, 3000).is_empty());
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());
        assert_eq!(p.restore_calls, [10]);
        assert!(p.focus_calls.is_empty());

        p.iconic.remove(&10);
        let done = q.tick(60, TIMINGS, &mut p);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].n, done[0].ok), (1, true));
        assert_eq!(p.focus_calls, [10]);
        assert_eq!(p.fg, 10);
    }

    #[test]
    fn focus_of_disabled_owner_targets_enabled_popup_and_reports_target() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.extend([10, 20]);
        p.modal_of.insert(10, 20);
        p.allow_focus.insert(20);

        assert!(q.push_focus(1, 7, 10, 20, 0, 800).is_empty());
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());
        assert!(q.tick(40, TIMINGS, &mut p).is_empty());
        let done = q.tick(80, TIMINGS, &mut p);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].n, 7);
        assert!(done[0].ok);
        assert_eq!(done[0].target, Some(20));
        assert_eq!(p.fg, 20);
    }

    #[test]
    fn rapid_focus_burst_supersedes_older_requests_and_retries_after_bounce() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.extend([10, 20]); // 10 = Notepad (N), 20 = Calculator (C)
        p.allow_focus.extend([10, 20]);
        p.fg = 10;

        // Burst: N, C, N, C all sent at once. Each newer request supersedes the previous one.
        assert!(q.push_focus(1, 1, 10, 10, 0, 800).is_empty());
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());

        let sup1 = q.push_focus(1, 2, 20, 20, 0, 800);
        assert_eq!((sup1.len(), sup1[0].n, sup1[0].ok), (1, 1, false));
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());

        let sup2 = q.push_focus(1, 3, 10, 10, 0, 800);
        assert_eq!((sup2.len(), sup2[0].n, sup2[0].ok), (1, 2, false));
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());

        let sup3 = q.push_focus(1, 4, 20, 20, 0, 800);
        assert_eq!((sup3.len(), sup3[0].n, sup3[0].ok), (1, 3, false));
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());
        assert_eq!(p.fg, 20);

        // Windows carries out the earlier SetForegroundWindow(N) asynchronously before the next tick.
        p.fg = 10;
        // Tick at 40 ms sees the bounce back to N, does NOT answer ok, and retries give_focus(C).
        assert!(q.tick(40, TIMINGS, &mut p).is_empty());
        assert_eq!(p.fg, 20);

        // C must stay foreground across two subsequent ticks (80, 120) before answering ok.
        assert!(q.tick(80, TIMINGS, &mut p).is_empty());
        let done = q.tick(120, TIMINGS, &mut p);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].n, done[0].ok, done[0].target), (4, true, None));
        assert_eq!(p.fg, 20);
        assert!(q.is_empty());
    }

    #[test]
    fn focus_that_keeps_bouncing_fails_at_deadline_instead_of_answering_ok() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.extend([10, 20]);
        p.allow_focus.insert(20);
        p.fg = 10;

        assert!(q.push_focus(1, 9, 20, 20, 0, 800).is_empty());
        for t in (0..800).step_by(40) {
            p.fg = 10; // Foreground always bounces back to 10 before the next tick.
            assert!(q.tick(t, TIMINGS, &mut p).is_empty());
        }
        p.fg = 10;
        let refused = q.tick(800, TIMINGS, &mut p);
        assert_eq!(refused.len(), 1);
        assert_eq!((refused[0].n, refused[0].ok, refused[0].target), (9, false, None));
    }

    #[test]
    fn focus_refusal_reports_failure_at_deadline_and_newer_resize_supersedes_old() {
        let mut q: ControlQueue<u32> = ControlQueue::default();
        let mut p = FakeWin::default();
        p.live.insert(10);
        p.frames.insert(10, (400, 300));

        assert!(q.push_focus(1, 1, 10, 10, 0, 800).is_empty());
        assert!(q.tick(0, TIMINGS, &mut p).is_empty());
        let refused = q.tick(800, TIMINGS, &mut p);
        assert_eq!(refused.len(), 1);
        assert_eq!((refused[0].n, refused[0].ok, refused[0].target), (1, false, None));

        // First resize superseded by a second resize on the same window.
        assert!(q.push_resize(1, 2, 10, (600, 400), 900, 1000).is_empty());
        let sup = q.push_resize(1, 3, 10, (800, 500), 950, 1000);
        assert_eq!(sup.len(), 1);
        assert_eq!((sup[0].n, sup[0].ok), (2, false));
        p.frames.insert(10, (800, 500));
        let ok = q.tick(980, TIMINGS, &mut p);
        assert_eq!(ok.len(), 1);
        assert_eq!((ok[0].n, ok[0].ok), (3, true));
    }
}
