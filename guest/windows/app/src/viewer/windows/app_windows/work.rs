//! The work pass: one coalesced pass over the cells, and the fast pass inside it.

use super::link::{NEW_SIZE_MOST_MS, NEW_SIZE_STILL_MS};
use super::native::*;
use super::place::overflow_at;
use super::state::*;

// Still starts its clock only once the window qualifies for the layout.
pub fn first_check(c: &Cell, now: i64, screen_grows: bool, resizing: &[Hwnd]) -> Option<i64> {
    if !c.active || c.popup || c.iconic {
        return None;
    }
    if !c.ever_placed
        && let Some(at) = overflow_at(c, screen_grows, resizing)
    {
        return (at > now).then_some(at - now);
    }
    if c.told_at.is_some() || c.still_w == 0 || !c.id_settled || !c.in_done {
        return None;
    }
    let limit = c.born_at + NEW_SIZE_MOST_MS;
    let stable = c.still_at + NEW_SIZE_STILL_MS;
    let due = if stable > now { stable.min(limit) } else { limit };
    (due > now).then_some(due - now)
}

impl Helper {
    // ================================================================ Work: one coalesced pass
    pub fn work(&mut self) {
        if self.shut_down {
            return;
        }
        // held until the windows' monitor is back (see ScreenAway)
        if self.screen_away() {
            self.arm_work(HEARTBEAT_MS);
            return;
        }
        // before any window is read on a screen of another size
        self.keep_sizes();
        // a size waits for its scale to be back, or is kept after
        if self.sizes_wait_since >= 0 || now() < self.sizes_guard_until {
            self.put_sizes_back();
        }
        // Windows keeps its scale as a step from the one it recommends, which grows with the resolution: a larger screen took
        // Windows from 100 % to 150 % by itself (measured, 6144x1300). The scale changes only when the host asks, so the one it had
        // when the helper started is kept until then.
        if !self.scale_taken {
            self.scale_taken = true;
            if self.wanted_percent == 0 {
                self.wanted_percent = self.percent_now();
            }
            // kept as the lowest step (see SetScale)
            if self.wanted_percent == super::display::DPI_STEPS[0] {
                let _ = self.set_scale(self.wanted_percent);
            }
        }
        let now = now();
        // Windows keeps its scale as a step from the one it recommends, and a new mode can move that one: for a moment Windows
        // is at another scale, and setting it back from inside the message that says so did not always hold (measured: the host
        // saw 175 % after a wider screen and asked for 125 % again). So it is looked at for a while after, and the host is not
        // told of the moment between (Held).
        if now < self.scale_watch_until
            && self.wanted_percent > 0
            && self.percent_now() != self.wanted_percent
        {
            self.keep_scale();
            self.hold(now + SCALE_SETTLE_MS);
        }
        let scanned = self.scan_due;
        if scanned {
            self.scan_due = false;
            self.scan(now);
        }
        let mut next = self.fast_pass(now, scanned);
        if self.scan_due {
            self.scan_due = false;
            self.scan(now);
        }
        self.settle(now);
        let resizing = self.pending.resizing();
        self.place_all(now, &resizing);
        self.park_all(now);
        self.update_hidden();
        self.apply_thumbs();
        self.measure_insets(now);
        for h in self.cells.keys() {
            let c = &self.cells[h];
            if c.pre != 0 && c.in_done && now >= c.pre_until {
                self.drop_preview(h);
            }
        }
        self.compute_parents();
        self.layout_step();
        self.release_held(now);
        if self.held_back {
            let r = (if self.hold_until > now { self.hold_until - now } else { 100 }).max(10);
            next = next.min(r);
        }
        if !self.waiting_launches.is_empty() {
            next = next.min((self.launch_by - now).max(10));
        }
        if (now < self.scale_watch_until || self.sizes_wait_since >= 0 || now < self.sizes_guard_until)
            && next > 50
        {
            next = 50;
        }
        self.read_percent = self.percent_now();
        for c in self.cells.values() {
            if c.move_at != 0 {
                next = next.min((c.move_at - now).max(1));
            }
            // not 1 ms: a size noted for a window that is not looked at stays past its time
            if c.away_w > 0 {
                next = next.min((c.away_until - now).clamp(10, super::display::PUT_BACK_STEP_MS));
            }
            if c.park_after > now {
                next = next.min(c.park_after - now);
            }
            if let Some(delay) = first_check(c, now, self.screen_grows, &resizing) {
                next = next.min(delay);
            }
            if c.pre != 0 && c.in_done {
                next = next.min((c.pre_until - now).max(10));
            }
            // never a timer of 1 ms for a popup that has no place
            if !c.in_done && c.popup && c.shown() && c.thumb != 0 {
                next = next.min((c.in_at - now).max(10));
            }
        }
        if next != i64::from(i32::MAX) {
            self.arm_work(next);
        }
    }

    // Handles cells flagged by location and name events without a full scan. Returns ms until a deferred title is due.
    fn fast_pass(&mut self, now: i64, scanned: bool) -> i64 {
        let mut next = i64::from(i32::MAX);
        let fg = foreground_window();
        for h in self.cells.keys() {
            let c = &mut self.cells[h];
            if !c.active {
                continue;
            }
            c.fg = c.src == fg;
            // owed its size: looked at each pass, until the wait is over
            if c.away_w > 0 {
                if now >= c.away_until {
                    c.away_w = 0;
                    c.away_h = 0;
                }
                c.loc_dirty = true;
            }
            let check_park = c.take_park_check(now);
            // maximized: out of it before it is placed
            if c.loc_dirty {
                c.loc_dirty = false;
                self.read_state(h, now);
                let c = &self.cells[h];
                // F11 can change both the style and the size without changing focus.
                if !scanned
                    && !self.screen_grows
                    && (c.full_screen || super::scan::fills_monitor(c.frame, self.ov_w, self.ov_h))
                {
                    self.scan_due = true;
                } else if !c.popup && !c.full_screen {
                    self.unzoom(h);
                }
            } else if !scanned && check_park {
                self.read_state(h, now);
            }
            let c = &mut self.cells[h];
            if c.name_dirty {
                let since = now - c.title_at;
                if since >= TITLE_MS {
                    c.title = text_of(c.src);
                    c.title_at = now;
                    c.name_dirty = false;
                } else {
                    // title changes at most once per TitleMs
                    next = next.min(TITLE_MS - since);
                }
            }
        }
        next
    }

    pub fn owners(&self, c: &Cell) -> impl Iterator<Item = Hwnd> + '_ {
        std::iter::successors((c.owner != 0).then_some(c.owner), |&h| {
            let owner = self.cells.get(h).map_or_else(|| get_window(h, GW_OWNER), |o| o.owner);
            (owner != 0).then_some(owner)
        })
        .take(8)
    }

    // The nearest owner of a window that is an app window here: the host keeps a dialog over its program's window.
    pub fn owner_cell_of(&self, c: &Cell) -> Hwnd {
        self.owners(c).find(|&h| self.cells.get(h).is_some_and(|o| o.active && !o.popup)).unwrap_or(0)
    }
}
