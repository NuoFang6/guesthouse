//! Parking cells at their places, curing layered windows, taking out zoom, and square corners.

use super::native::*;
use super::place::{covers_screen, in_move_size};
use super::state::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SetWindowPlacement, WINDOWPLACEMENT};

const UNZOOM_FORGET_MS: i64 = 5000;
// maximized again within this of being taken out: not the user's hand
const ZOOM_AGAIN_MS: i64 = 700;

impl Cell {
    // A posted move may send no location event. Check it once at the deadline.
    pub fn take_park_check(&mut self, now: i64) -> bool {
        if self.park_after == 0 || now < self.park_after {
            return false;
        }
        self.park_after = 0;
        self.park_tries > 0 && !self.popup && !self.iconic && !self.cloaked
    }

    pub fn note_park(&mut self, now: i64, sent: bool) {
        if !sent {
            // Windows can refuse a move, for example to an elevated window.
            self.park_tries = 0;
            self.park_after = now + PARK_BACKOFF_MS;
            return;
        }
        if !self.has_orig {
            self.has_orig = true;
            self.orig_l = self.win.l;
            self.orig_t = self.win.t;
        }
        self.park_tries += 1;
        self.park_after = now + PARK_SETTLE_MS;
    }
}

impl Helper {
    // ================================================================ Parking
    // Moves every app window that has a cell so that its frame sits at its cell, and puts back one that has left. Left alone: popups, which
    // cannot be moved; minimized and maximized windows and ones as big as the screen, which Windows places itself; a window the user is
    // moving or sizing right now (it is put back when the user lets go); a window that is stuck; and a window that keeps leaving.
    pub fn park_all(&mut self, now: i64) {
        if self.desktop_kind != "normal" {
            return;
        }
        for h in self.cells.keys() {
            self.park(h, now);
        }
    }

    fn park(&mut self, h: Hwnd, now: i64) {
        let c = &mut self.cells[h];
        if !c.active || c.popup || c.full_screen || !c.placed || c.iconic || c.cloaked {
            return;
        }
        let (want_l, want_t) = (self.vx + c.x, self.vy + c.y);
        if c.frame.l == want_l && c.frame.t == want_t {
            c.park_tries = 0;
            c.park_after = 0;
            return;
        }
        if now < c.park_after
            || (is_zoomed(h) && !c.held_zoomed)
            || (self.screen_grows && covers_screen(c))
            || is_hung(h)
            || in_move_size(h)
        {
            return;
        }
        // The window rectangle reaches past the frame into the invisible border, so the corner to aim at is further out.
        let x = want_l - (c.frame.l - c.win.l);
        let y = want_t - (c.frame.t - c.win.t);
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
        let sent = c.park_tries < PARK_TRIES_MAX && set_window_pos(h, 0, x, y, 0, 0, flags);
        c.note_park(now, sent);
    }

    // ================================================================ Layered cure
    // Chromium treats a window as covered, and stops painting, when a window above it fully covers it, unless that
    // window is layered. So each app window is given WS_EX_LAYERED with alpha 254 once. Only styles set here are undone.
    pub fn cure(&mut self, h: Hwnd) {
        let c = &mut self.cells[h];
        if c.popup || c.cured || c.cure_tries >= 3 {
            return;
        }
        // SetWindowLongPtr would wait for a stuck window
        if is_hung(h) {
            return;
        }
        let ex = window_long(h, GWL_EXSTYLE);
        // the app's own layered window: leave it alone
        if (ex & WS_EX_LAYERED) != 0 {
            return;
        }
        let no_caption = (c.style & WS_CAPTION) != WS_CAPTION;
        // borderless fullscreen (a game): layering could cost it direct presentation
        if no_caption && covers_screen(c) {
            return;
        }
        set_window_long(h, GWL_EXSTYLE, ex | WS_EX_LAYERED);
        set_layered_alpha(h, ALPHA_FOR_CURE);
        if (window_long(h, GWL_EXSTYLE) & WS_EX_LAYERED) != 0 {
            c.cured = true;
            c.cure_tries += 1;
        }
    }

    // A maximized window covers the whole guest screen, which hides every other cell, takes no size the host asks for, and grows
    // with the screen. So it comes out of that as a window like the others, a monitor's work area at most (the host's floor), and is
    // maximized again at the end. A borderless full screen window (a game) is left alone. One that goes back to maximized at once
    // 3 times stays maximized, but at that same size and parked like any other (Windows keeps a maximized window maximized at a
    // size and place it is given, measured with Word): left covering the screen, it hid every other window. One the user maximizes
    // again after a while is taken out of that again.
    pub fn unzoom(&mut self, h: Hwnd) {
        let now = now();
        if !is_zoomed(h) {
            let c = &mut self.cells[h];
            c.held_zoomed = false;
            if c.unzoom_tries > 0 && now - c.unzoom_at > UNZOOM_FORGET_MS {
                c.unzoom_tries = 0;
            }
            return;
        }
        if self.desktop_kind != "normal" || is_hung(h) {
            return;
        }
        if (self.cells[h].style & WS_CAPTION) != WS_CAPTION {
            return;
        }
        if self.cells[h].unzoom_tries >= 3 {
            self.hold_zoomed(h);
            return;
        }
        // A host that maximizes its own window for it is told, and the window goes back to the size it had: the host's window
        // is then maximized as its desktop does that, and asks for the size it has there. Taken out at a monitor's size instead,
        // the window was no maximized one on the host, and came out wider than the screen by what a maximized window's frame
        // has over a plain one's (measured at 125 %: 3844 on a screen of 3840, so the screen grew for it and shrank again).
        // One back in maximize as soon as it is out is the program's doing, which the old way below deals with.
        if self.host_maximizes() && now - self.cells[h].unzoom_at >= ZOOM_AGAIN_MS && self.unmaximize(h, 0, 0)
        {
            {
                let c = &mut self.cells[h];
                c.unzoom_at = now;
                c.maximized += 1;
                c.was_zoomed = (c.maximized & 1) == 1;
            }
            self.read_state(h, now);
            if self.cells[h].overflow {
                self.cells[h].placed = false;
            }
            return;
        }
        {
            let c = &mut self.cells[h];
            c.unzoom_tries += 1;
            c.unzoom_at = now;
        }
        // Its new size is read at once, so the pass places it at that size: placed at the screen's size it was an overflow
        // cell that hid every other for a pass, and the host closed their windows (measured with Word, maximized again by
        // Windows as its monitor came back).
        if let Some((w, height)) = self.unzoom_size(&self.cells[h])
            && self.unmaximize(h, w, height)
        {
            self.read_state(h, now);
            if self.cells[h].overflow {
                self.cells[h].placed = false;
            }
        }
    }

    // The size a window comes out of maximized at: its frame, a monitor's work area at most. None when it would be too small.
    pub fn unzoom_size(&self, c: &Cell) -> Option<(i32, i32)> {
        let border_w = (c.win.r - c.win.l) - (c.frame.r - c.frame.l);
        let border_h = (c.win.b - c.win.t) - (c.frame.b - c.frame.t);
        let (mut w, mut h) = (c.frame.r - c.frame.l, c.frame.b - c.frame.t);
        if self.floor_w > 0 && self.floor_h > 0 {
            let taskbar_w = 0.max(self.ov_w - (self.pack_r - self.pack_l));
            let taskbar_h = 0.max(self.ov_h - (self.pack_b - self.pack_t));
            w = w.min(self.floor_w - taskbar_w);
            h = h.min(self.floor_h - taskbar_h);
        }
        if w < MIN_CELL_SIDE || h < MIN_CELL_SIDE {
            return None;
        }
        Some((w + border_w, h + border_h))
    }

    // A window that comes larger than the host's monitor, as one whose program remembers its size from a larger monitor does,
    // is cut to the monitor before it gets a cell. The host cuts its own window to the monitor a moment later anyway, and
    // until then the window was an overflow cell over every other, whose host windows closed and opened again, on a screen
    // grown to the largest there is (measured: System Information came 4850 wide to a monitor of 1920).
    pub fn cut_to_monitor(&mut self, h: Hwnd) {
        if self.floor_w <= 0
            || self.floor_h <= 0
            || (self.cells[h].style & WS_THICKFRAME) == 0
            || is_zoomed(h)
            || is_iconic(h)
            || is_hung(h)
        {
            return;
        }
        let Some((w, height)) = self.unzoom_size(&self.cells[h]) else { return };
        let (ov_w, ov_h) = (self.ov_w, self.ov_h);
        let c = &mut self.cells[h];
        let (had_w, had_h) = (c.win.r - c.win.l, c.win.b - c.win.t);
        if w >= had_w && height >= had_h {
            return;
        }
        set_window_pos(
            h,
            0,
            0,
            0,
            w,
            height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
        // Its cell is the size it will have, so the screen is not grown for the one it came with.
        c.src_w = MIN_CELL_SIDE.max(c.src_w - (had_w - w));
        c.src_h = MIN_CELL_SIDE.max(c.src_h - (had_h - height));
        c.cell_w = c.src_w.min(ov_w);
        c.cell_h = c.src_h.min(ov_h);
    }

    // A window that keeps going back to maximized is left maximized at the size it would come out at; Park then moves it like the
    // others. Windows makes it cover the screen again at each change of the screen or the work area, and this sizes it again.
    fn hold_zoomed(&mut self, h: Hwnd) {
        self.cells[h].held_zoomed = true;
        let Some((w, height)) = self.unzoom_size(&self.cells[h]) else { return };
        let c = &mut self.cells[h];
        if c.win.r - c.win.l == w && c.win.b - c.win.t == height {
            return;
        }
        set_window_pos(
            h,
            0,
            0,
            0,
            w,
            height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
        c.away_w = 0;
        c.away_h = 0;
        c.move_at = now() + 1;
    }

    // Takes a maximized window out of that, at an outer size of w x h, or with none given at the size it had before it was
    // maximized, without the focus. Its place is the helper's to set, as for any.
    pub fn unmaximize(&mut self, h: Hwnd, w: i32, height: i32) -> bool {
        // SAFETY: the placement is a local of the size it says.
        let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        // SAFETY: as above.
        if unsafe { GetWindowPlacement(hwnd(h), &mut wp) } == 0 {
            return false;
        }
        let sized = w > 0 && height > 0;
        if sized {
            wp.rcNormalPosition.right = wp.rcNormalPosition.left + w;
            wp.rcNormalPosition.bottom = wp.rcNormalPosition.top + height;
        }
        wp.showCmd = SW_SHOWNOACTIVATE as u32;
        wp.flags = 0;
        // SAFETY: as above.
        if unsafe { SetWindowPlacement(hwnd(h), &wp) } == 0 {
            return false;
        }
        // Some windows come back at a size they keep themselves (WinForms does, measured), so the size is set again.
        if sized {
            set_window_pos(
                h,
                0,
                0,
                0,
                w,
                height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
        let c = &mut self.cells[h];
        c.was_zoomed = true;
        // a size owed from before the screen changed is not this one
        c.away_w = 0;
        c.away_h = 0;
        c.move_at = now() + 1;
        true
    }

    // Called on each scan: sets the cure on windows that qualified late, and again where an app cleared it (at most 3 times).
    pub fn keep_cured(&mut self, h: Hwnd) {
        if self.cells[h].cured {
            if (window_long(h, GWL_EXSTYLE) & WS_EX_LAYERED) != 0 {
                return;
            }
            self.cells[h].cured = false;
        }
        self.cure(h);
    }

    pub fn uncure(&mut self, h: Hwnd) {
        let c = &mut self.cells[h];
        if !c.cured {
            return;
        }
        c.cured = false;
        if !is_window(h) || is_hung(h) {
            return;
        }
        let ex = window_long(h, GWL_EXSTYLE);
        if (ex & WS_EX_LAYERED) != 0 {
            set_window_long(h, GWL_EXSTYLE, ex & !WS_EX_LAYERED);
        }
    }

    // ================================================================ Square corners
    // Windows 11 rounds a window's corners, and what lies outside the round is the overlay's dark in the window's picture: four
    // dark wedges at the corners of its host window (measured). A host window has the corners its own desktop gives it, so the
    // guest's window is asked to have square ones, and is given its rounding back when the helper lets it go. A program that
    // has a wish of its own keeps it.
    pub fn square(&mut self, h: Hwnd) {
        let c = &mut self.cells[h];
        if c.popup || c.squared {
            return;
        }
        // a dwmapi.dll from before these attributes says no
        if dwm_int(h, DWMWA_WINDOW_CORNER_PREFERENCE) != Some(DWMWCP_DEFAULT) {
            return;
        }
        if dwm_set_int(h, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND) {
            c.squared = true;
        }
    }

    pub fn unsquare(&mut self, h: Hwnd) {
        let c = &mut self.cells[h];
        if !c.squared {
            return;
        }
        c.squared = false;
        if is_window(h) {
            dwm_set_int(h, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT);
        }
    }
}
