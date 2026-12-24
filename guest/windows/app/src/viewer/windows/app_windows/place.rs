//! Placing cells: where each goes, packing them, and the pictures of hidden ones.

use super::native::*;
use super::state::*;
use windows_sys::Win32::Graphics::Dwm::{DWM_THUMBNAIL_PROPERTIES, DwmUpdateThumbnailProperties};
use windows_sys::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo};

// the host grows the screen after 0.5 s; the new mode takes about a second more
pub const NEWCOMER_WAIT_MS: i64 = 3000;
const FIT_WAIT_MS: i64 = 500;

// ================================================================ Placement
/// Whether two rectangles, each (x, y, w, h), overlap.
pub fn hit((ax, ay, aw, ah): (i32, i32, i32, i32), (bx, by, bw, bh): (i32, i32, i32, i32)) -> bool {
    ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
}

// Linux grows the screen. The Mac gets one pass to ask for a smaller
// window, then time for Windows to take that size. Repeated requests
// cannot push the deadline past the first half second.
pub fn overflow_at(c: &Cell, screen_grows: bool, resizing: &[Hwnd]) -> Option<i64> {
    if screen_grows {
        return Some(c.born_at + NEWCOMER_WAIT_MS);
    }
    let first = c.told_at?;
    Some(first + if resizing.contains(&c.src) { FIT_WAIT_MS } else { DEBOUNCE_MS })
}

// The foreground is what Windows granted, not necessarily what the host asked for.
// The last scan gives the stacking order of the other windows.
fn above(a: &Cell, b: &Cell) -> bool {
    let rank = |c: &Cell| ((c.ex_style & WS_EX_TOPMOST) != 0, c.fg, std::cmp::Reverse(c.z), c.stamp, c.src);
    rank(a) > rank(b)
}

// A window a popup or dialog can be shown on site against: a shown window of the same program.
pub fn site_window(c: &Cell, b: &Cell) -> bool {
    b.src != c.src
        && (b.pid == c.pid || b.app_pid == c.pid)
        && !b.popup
        && !b.full_screen
        && b.shown()
        && (c.popup || !b.on_site)
}

// Even a dormant app holds its spot for a little while. A closed menu
// or a full-screen window must not keep another app from being placed.
fn takes_space(c: &Cell) -> bool {
    c.placed && !c.iconic && !c.full_screen && !c.on_site && (!c.popup || c.active)
}

pub fn in_move_size(h: Hwnd) -> bool {
    let (thread, _) = thread_process(h);
    // SAFETY: the info is a local of the size it says.
    let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
    // SAFETY: as above.
    (unsafe { GetGUIThreadInfo(thread, &mut info) } != 0) && (info.flags & GUI_INMOVESIZE) != 0
}

pub fn covers_screen(c: &Cell) -> bool {
    (c.frame.r - c.frame.l) >= metric(SM_CXSCREEN) && (c.frame.b - c.frame.t) >= metric(SM_CYSCREEN)
}

pub fn thumbnail_properties(dest: Rect, source: Rect, visible: bool) -> DWM_THUMBNAIL_PROPERTIES {
    // A minimized window can no longer supply the source rectangle.
    if !visible {
        return DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_VISIBLE, ..Default::default() };
    }
    DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION
            | DWM_TNP_RECTSOURCE
            | DWM_TNP_OPACITY
            | DWM_TNP_VISIBLE
            | DWM_TNP_SOURCECLIENTAREAONLY,
        rcDestination: dest.win32(),
        rcSource: source.win32(),
        opacity: 255,
        fVisible: i32::from(visible),
        fSourceClientAreaOnly: 0,
    }
}

pub fn update_thumbnail(thumb: isize, properties: &DWM_THUMBNAIL_PROPERTIES) -> bool {
    // SAFETY: the properties are a local.
    unsafe { DwmUpdateThumbnailProperties(thumb, properties) == 0 }
}

impl Helper {
    // Where a popup's picture goes in the overlay to be at the same point of its window's picture as the popup really is over
    // that window: its real place, moved as far as the window's cell lies from the window (nothing for a parked window). One
    // that reaches past an edge (Word opens its dialogs 5 px above the screen, then moves them) is shown that much inside it.
    pub fn site_x(&self, c: &Cell) -> i32 {
        0.max((c.frame.l + c.in_l - self.vx + c.site_dx).min(self.ov_w - c.cell_w))
    }

    pub fn site_y(&self, c: &Cell) -> i32 {
        0.max((c.frame.t + c.in_t - self.vy + c.site_dy).min(self.ov_h - c.cell_h))
    }

    // Does a box of the given size at (x, y) collide with another cell's box? Overflow cells take no space of their own.
    pub fn collides(&self, me: Hwnd, popup: bool, x: i32, y: i32, bw: i32, bh: i32) -> bool {
        self.cells.values().any(|o| {
            // A popup behind an overflow window would never be seen.
            if o.src == me || !takes_space(o) || (o.overflow && !popup) {
                return false;
            }
            hit((x, y, bw + CELL_GAP, bh + CELL_GAP), (o.x, o.y, o.cell_w + CELL_GAP, o.cell_h + CELL_GAP))
        })
    }

    // The window's picture changed size. The cell keeps its place when the new size still fits there, otherwise
    // it keeps showing the part that fits and moves once after SettleMs (so a drag-resize moves it once, not per step).
    pub fn on_src_size(&mut self, h: Hwnd, sw: i32, sh: i32, now: i64) {
        {
            let c = &mut self.cells[h];
            c.src_w = sw;
            c.src_h = sh;
        }
        if !self.cells[h].popup {
            self.read_caption(h);
        } else {
            let c = &mut self.cells[h];
            if c.in_done {
                // a new size has new margins
                c.in_done = false;
                c.in_tries = 0;
                c.have_cand = false;
                c.in_at = now + INSET_FIRST_MS;
                c.in_l = 0;
                c.in_t = 0;
                c.in_r = 0;
                c.in_b = 0;
            } else if c.clear_wait != 0 {
                c.clear_wait = 0;
                c.in_tries = 0;
                c.in_at = now + INSET_FIRST_MS;
            }
        }
        self.size_cell(h, now);
    }

    pub fn size_cell(&mut self, h: Hwnd, now: i64) {
        let c = &mut self.cells[h];
        let want_w = (c.src_w - c.in_l - c.in_r).min(self.ov_w);
        let want_h = (c.src_h - c.in_t - c.in_b).min(self.ov_h);
        c.thumb_dirty = true;
        if !c.placed || c.on_site {
            c.cell_w = want_w;
            c.cell_h = want_h;
            c.move_at = 0;
            c.placed = false;
            return;
        }
        if want_w == c.cell_w && want_h == c.cell_h && c.move_at == 0 {
            return;
        }
        let overflow = c.overflow;
        if overflow || !self.fits_in_place(h, want_w, want_h) {
            let c = &mut self.cells[h];
            c.cell_w = c.cell_w.min(want_w);
            c.cell_h = c.cell_h.min(want_h);
            if c.move_at == 0 || c.move_at > now {
                c.move_at = now + SETTLE_MS;
            }
        } else {
            let c = &mut self.cells[h];
            c.cell_w = want_w;
            c.cell_h = want_h;
            c.move_at = 0;
        }
    }

    pub fn fits_in_place(&self, h: Hwnd, w: i32, height: i32) -> bool {
        let c = &self.cells[h];
        if c.x + w > self.pack_r || c.y + height > self.pack_b {
            return false;
        }
        !self.collides(h, c.popup, c.x, c.y, w, height)
    }

    // Moves cells whose resize settled. This is the only time a cell moves because of its own size.
    pub fn settle(&mut self, now: i64) {
        for h in self.cells.keys() {
            let c = &self.cells[h];
            if c.move_at == 0 || now < c.move_at {
                continue;
            }
            // Only the latest measured picture counts, also after a refused resize.
            let w = (c.src_w - c.in_l - c.in_r).min(self.ov_w);
            let height = (c.src_h - c.in_t - c.in_b).min(self.ov_h);
            let fits = c.placed && !c.overflow && self.fits_in_place(h, w, height);
            let c = &mut self.cells[h];
            c.move_at = 0;
            c.thumb_dirty = true;
            c.cell_w = w;
            c.cell_h = height;
            c.placed = fits;
        }
    }

    // First spot (top to bottom, left to right) where the cell's box fits among the cells that are already placed.
    // Candidates are the corners next to existing boxes, so cells pack against each other and the edge of the work area.
    pub fn try_spot(&mut self, h: Hwnd) -> bool {
        let (bw, bh, popup) = {
            let c = &self.cells[h];
            (c.cell_w, c.cell_h, c.popup)
        };
        let mut xs = vec![self.pack_l];
        let mut ys = vec![self.pack_t];
        for o in self.cells.values() {
            if o.src == h || !takes_space(o) || o.overflow {
                continue;
            }
            xs.push(o.x + o.cell_w + CELL_GAP);
            ys.push(o.y + o.cell_h + CELL_GAP);
        }
        xs.sort_unstable();
        ys.sort_unstable();
        for &y in &ys {
            if y + bh > self.pack_b {
                break;
            }
            for &x in &xs {
                if x + bw > self.pack_r {
                    break;
                }
                if !self.collides(h, popup, x, y, bw, bh) {
                    let c = &mut self.cells[h];
                    c.x = x;
                    c.y = y;
                    c.placed = true;
                    c.overflow = false;
                    return true;
                }
            }
        }
        false
    }

    // Place a cell: a free spot; else an overflow cell at the corner of the work area that hides the cells it lies over.
    // A popup never overflows (it would hide real cells for a moment). With no free spot, which is the case whenever a window
    // fills the screen (a maximized one does, after Unzoom), it is shown where it really is (PlaceOnSite); else it has no picture.
    pub fn place_cell(&mut self, h: Hwnd, now: i64, resizing: &[Hwnd]) {
        self.cells[h].on_site = false;
        let (popup, in_done, owner) = {
            let c = &self.cells[h];
            (c.popup, c.in_done, c.owner)
        };
        if popup && in_done && self.place_inside(h) {
            return;
        }
        if self.try_spot(h) {
            return;
        }
        // A dialog comes up before the screen has grown for it. As an overflow cell it would hide its own program's window,
        // whose host window would go and come back over it. Where it really is, it hides nothing until the screen has grown.
        if (popup || owner != 0) && self.place_on_site(h) {
            return;
        }
        let (pack_l, pack_t) = (self.pack_l, self.pack_t);
        let c = &mut self.cells[h];
        // A held layout has not reached the Mac yet. Leave the old windows
        // in place until the viewer has had a chance to fit the new one.
        if !c.popup
            && !c.ever_placed
            && ((!self.screen_grows && self.held_back)
                || overflow_at(c, self.screen_grows, resizing).is_none_or(|at| now < at))
        {
            c.placed = false;
            c.overflow = false;
            return;
        }
        if !c.popup {
            c.x = pack_l;
            c.y = pack_t;
            // Even the overflow spot starts after a taskbar at the left or top.
            if !self.screen_grows {
                c.cell_w = c.cell_w.min((self.pack_r - pack_l).max(1));
                c.cell_h = c.cell_h.min((self.pack_b - pack_t).max(1));
            }
            c.placed = true;
            c.overflow = true;
        } else {
            c.placed = false;
            c.overflow = false;
        }
    }

    // The window of its own program a popup belongs to: the one its owners lead to, else the one it lies over the most.
    pub fn site_cell(&self, h: Hwnd) -> Option<Hwnd> {
        let c = &self.cells[h];
        for o in self.owners(c) {
            let Some(oc) = self.cells.get(o) else { continue };
            if site_window(c, oc) {
                return Some(o);
            }
            if c.popup && oc.active && !oc.popup && !oc.shown() {
                return None;
            }
        }
        let mut under = None;
        let mut best = 0i64;
        for b in self.cells.values() {
            if !site_window(c, b) {
                continue;
            }
            let ix = i64::from(c.frame.r.min(b.frame.r)) - i64::from(c.frame.l.max(b.frame.l));
            let iy = i64::from(c.frame.b.min(b.frame.b)) - i64::from(c.frame.t.max(b.frame.t));
            if ix > 0 && iy > 0 && ix * iy > best {
                best = ix * iy;
                under = Some(b.src);
            }
        }
        under
    }

    // A popup with no free spot is shown on site, against the window of its own program it belongs to: the one its owners lead
    // to, else the one it lies over the most. Its picture then sits at the same point of that window's cell as in the window the
    // app drew it over, so the window's host window shows it where the popup's host surface is anyway. A window that covers the
    // screen and is not parked (a maximized one Windows keeps so) counts too: the offset of its cell is taken along.
    pub fn place_on_site(&mut self, h: Hwnd) -> bool {
        let (w, height) = (self.cells[h].cell_w, self.cells[h].cell_h);
        if w <= 0 || height <= 0 || w > self.ov_w || height > self.ov_h {
            return false;
        }
        let Some(under) = self.site_cell(h) else { return false };
        let u = self.cells[under].clone();
        let (vx, vy) = (self.vx, self.vy);
        {
            let c = &mut self.cells[h];
            c.site_dx = vx + u.x - u.frame.l;
            c.site_dy = vy + u.y - u.frame.t;
            c.site_under = u.src;
        }
        let (x, y) = (self.site_x(&self.cells[h]), self.site_y(&self.cells[h]));
        let c = &mut self.cells[h];
        c.x = x;
        c.y = y;
        if !hit((c.x, c.y, w, height), (u.x, u.y, u.cell_w, u.cell_h)) {
            c.site_dx = 0;
            c.site_dy = 0;
            return false;
        }
        c.placed = true;
        c.overflow = false;
        c.on_site = true;
        true
    }

    // A popup that lies wholly over a window of its own program is shown there, over that window's picture, and not on a spot of
    // its own. DWM then draws it over the window as on a real desktop: what it lets through (a WinUI menu's acrylic, its round
    // corners, its shadow) has the window behind it and not the overlay's dark (measured: such a menu was grey with dark wedges
    // at its corners), and when it opens or closes its cell shows the window, never an empty spot. Its margins have to be known
    // first, as they say where the popup itself lies; until then it has a spot of its own, where they are measured, and a
    // second picture over its window (Preview).
    pub fn place_inside(&mut self, h: Hwnd) -> bool {
        let (x, y, placed, overflow) = {
            let c = &self.cells[h];
            (c.x, c.y, c.placed, c.overflow)
        };
        if self.place_on_site(h) {
            let c = &self.cells[h];
            if let Some(u) = self.cells.get(c.site_under)
                // not moved in from an edge of the screen
                && c.x == c.frame.l + c.in_l - self.vx + c.site_dx
                && c.y == c.frame.t + c.in_t - self.vy + c.site_dy
                && c.x >= u.x
                && c.y >= u.y
                && c.x + c.cell_w <= u.x + u.cell_w
                && c.y + c.cell_h <= u.y + u.cell_h
            {
                return true;
            }
        }
        let c = &mut self.cells[h];
        c.x = x;
        c.y = y;
        c.placed = placed;
        c.overflow = overflow;
        c.on_site = false;
        c.site_dx = 0;
        c.site_dy = 0;
        false
    }

    // Whether the window a cell on site is shown against is still there, with its cell as far from it as when it was placed.
    pub fn site_holds(&self, c: &Cell) -> bool {
        self.cells.get(c.site_under).is_some_and(|u| {
            site_window(c, u)
                && self.vx + u.x - u.frame.l == c.site_dx
                && self.vy + u.y - u.frame.t == c.site_dy
        })
    }

    pub fn place_all(&mut self, now: i64, resizing: &[Hwnd]) {
        // Keep the frame for restore, but give the spot to another window straight away.
        for c in self.cells.values_mut().filter(|c| c.iconic && c.placed) {
            c.placed = false;
            c.overflow = false;
            c.on_site = false;
            c.thumb_dirty = true;
        }
        // The player owns the monitor, including the taskbar strip. Keep the
        // other spots so that leaving full screen does not move every app.
        for c in self.cells.values_mut().filter(|c| c.active && !c.iconic && c.full_screen) {
            c.x = 0;
            c.y = 0;
            c.cell_w = self.ov_w.min(c.src_w);
            c.cell_h = self.ov_h.min(c.src_h);
            c.move_at = 0;
            c.placed = true;
            c.ever_placed = true;
            c.overflow = false;
            c.on_site = false;
        }
        // A popup shown on site goes where the popup went, and gets a free spot again if one has come up meanwhile.
        for h in self.cells.keys() {
            let c = &self.cells[h];
            if c.on_site
                && c.placed
                && c.active
                && (c.x != self.site_x(c) || c.y != self.site_y(c) || !self.site_holds(c))
            {
                self.cells[h].placed = false;
            }
        }
        // A dialog first shows up where it cannot be on site (off the screen, before its program moves it over itself), so an
        // overflow dialog tries again on each pass rather than hide its program's window until the screen has grown.
        for h in self.cells.keys() {
            let c = &self.cells[h];
            if c.overflow && c.placed && c.active && !c.popup && c.owner != 0 && self.place_on_site(h) {
                self.cells[h].thumb_dirty = true;
            }
        }
        // An overflow cell takes a free spot as soon as there is one: a window that closed, or a work area that grew after the
        // change of mode had placed every cell (the taskbar settles after WM_DISPLAYCHANGE, measured), frees one without any change
        // of mode, and the screen the windows need is then the one they have, so nothing else would place it again.
        let mut over: Vec<(i32, Hwnd)> = self
            .cells
            .values()
            .filter(|c| c.overflow && c.placed && c.active && !c.popup)
            .map(|c| (c.order, c.src))
            .collect();
        over.sort_by_key(|&(order, _)| order);
        for (_, h) in over {
            if self.try_spot(h) {
                self.cells[h].thumb_dirty = true;
            }
        }
        self.place_todo(now, resizing);
        if self.pack_again() {
            self.place_todo(now, resizing);
        }
    }

    pub fn place_todo(&mut self, now: i64, resizing: &[Hwnd]) {
        let mut todo: Vec<(i32, Hwnd)> = self
            .cells
            .values()
            .filter(|c| !c.placed && c.active && !c.iconic)
            .map(|c| (c.order, c.src))
            .collect();
        if todo.is_empty() {
            return;
        }
        todo.sort_by_key(|&(order, _)| order);
        for (_, h) in todo {
            self.place_cell(h, now, resizing);
            let c = &mut self.cells[h];
            c.thumb_dirty = true;
            if c.placed {
                c.ever_placed = true;
            }
        }
    }

    // A window with no spot on a screen that has room for all of them, packed anew: the room is in pieces, left by a window
    // that closed or became smaller. The screen the windows need is worked out for a fresh packing, so it does not grow, and
    // the window stayed an overflow cell over another, whose host window was gone for good (measured: four windows on a screen
    // wide enough for them, one hidden). Every window is placed again then, in order, as after a change of mode: once for
    // the windows and the screen there are, so that one a popup keeps from its spot is not tried over and over.
    pub fn pack_again(&mut self) -> bool {
        let mut stuck = false;
        let mut all: Vec<&Cell> = Vec::new();
        for c in self.cells.values() {
            if !c.active
                || c.iconic
                || c.popup
                || c.full_screen
                || c.on_site
                || c.cell_w <= 0
                || c.cell_h <= 0
            {
                continue;
            }
            all.push(c);
            if c.owner == 0 && (c.overflow || !c.placed) {
                stuck = true;
            }
        }
        if !stuck {
            return false;
        }
        all.sort_by_key(|c| c.order);
        let (w, h) = (self.pack_r - self.pack_l, self.pack_b - self.pack_t);
        let mut what = format!("{w}x{h}");
        let mut sizes = Vec::new();
        for c in &all {
            sizes.push((c.cell_w, c.cell_h));
            what.push_str(&format!(" {}:{}x{}", c.src, c.cell_w, c.cell_h));
        }
        if what == self.packed_again_for || !packs_into(&sizes, w, h) {
            return false;
        }
        let keys: Vec<Hwnd> = all.iter().map(|c| c.src).collect();
        self.packed_again_for = what;
        for k in keys {
            let c = &mut self.cells[k];
            c.placed = false;
            c.overflow = false;
            c.thumb_dirty = true;
        }
        true
    }

    // Input follows the observed frame, even when Windows delays or refuses
    // a move. Only a frame wholly outside the screen is unreachable.
    fn frame_on_screen(&self, c: &Cell) -> bool {
        c.frame.l.max(self.vx) < c.frame.r.min(self.vx + self.ov_w)
            && c.frame.t.max(self.vy) < c.frame.b.min(self.vy + self.ov_h)
    }

    // Either window of an overlapping pair can be raised, including one in a regular spot.
    fn covered_by(&self, a: &Cell, b: &Cell) -> bool {
        if a.src == b.src || !b.active || !b.placed || b.iconic || b.popup || b.full_screen || b.on_site {
            return false;
        }
        let spot = (a.x, a.y, a.cell_w, a.cell_h);
        (a.overflow || b.overflow)
            && (a.popup || above(b, a))
            && self.frame_on_screen(b)
            && hit(spot, (b.x, b.y, b.cell_w, b.cell_h))
    }

    // A separate video window can leave the keyboard with its owner. While
    // focus is outside the guest, keep the picture that was already up.
    fn front_player(&self) -> Option<Hwnd> {
        let front = self.cells.values().find(|c| c.active && c.fg && !c.iconic && !c.popup);
        self.cells
            .values()
            .filter(|c| c.active && c.full_screen && c.placed && !c.iconic && c.id_settled)
            .filter(|c| {
                front.map_or(c.told_at.is_some() && !c.hidden, |f| c.fg || (c.owner == f.src && c.z < f.z))
            })
            .min_by_key(|c| c.z)
            .map(|c| c.src)
    }

    pub fn update_hidden(&mut self) {
        if !self.screen_grows
            && let Some(player) = self.front_player()
        {
            for c in self.cells.values_mut() {
                let hide = c.src != player;
                c.thumb_dirty |= c.hidden != hide;
                c.hidden = hide;
            }
            return;
        }
        let keys = self.cells.keys();
        for &h in &keys {
            let a = &self.cells[h];
            if a.popup && a.on_site {
                continue;
            }
            let hid = a.active
                && a.placed
                && !a.iconic
                && (a.full_screen
                    || (!a.popup && !self.frame_on_screen(a))
                    || (!a.on_site && self.cells.values().any(|b| self.covered_by(a, b))));
            let a = &mut self.cells[h];
            if hid != a.hidden {
                a.hidden = hid;
                a.thumb_dirty = true;
            }
        }
        // A menu already on site must not paint over a newly raised window.
        for h in keys {
            let c = &self.cells[h];
            if c.popup && c.on_site {
                let hide = !self.cells.get(c.site_under).is_some_and(Cell::shown);
                let c = &mut self.cells[h];
                c.thumb_dirty |= c.hidden != hide;
                c.hidden = hide;
            }
        }
    }

    // Writes the thumbnail properties of cells that changed. Destination = source size = cell size, so nothing is scaled.
    pub fn apply_thumbs(&mut self) {
        for h in self.cells.keys() {
            let c = &self.cells[h];
            if !c.active || c.thumb == 0 || !c.thumb_dirty {
                continue;
            }
            let (w, height) = c.picture_size();
            // The source rectangle is measured from the window rectangle's corner, which on Windows 10 and 11 lies in the
            // invisible resize border, about 7 px left of what DWM calls the frame. Start at the frame, or the picture
            // sits that much to the right with the border's emptiness on its left (seen on a GPU guest).
            let (left, top) = if c.full_screen { (0, 0) } else { (c.frame.l, c.frame.t) };
            let ox = 0.max(left - c.win.l) + c.in_l;
            let oy = 0.max(top - c.win.t) + c.in_t;
            // A popup on site shows its margins too, as far as they lie over its window: its shadow, in that window's picture.
            let (mut ml, mut mt, mut mr, mut mb) = (0, 0, 0, 0);
            if c.popup
                && c.on_site
                && let Some(u) = self.cells.get(c.site_under)
            {
                ml = 0.max(c.in_l.min(c.x - u.x));
                mt = 0.max(c.in_t.min(c.y - u.y));
                mr = 0.max(c.in_r.min(u.x + u.cell_w - c.x - w));
                mb = 0.max(c.in_b.min(u.y + u.cell_h - c.y - height));
            }
            let dest = Rect { l: c.x - ml, t: c.y - mt, r: c.x + w + mr, b: c.y + height + mb };
            let source = Rect { l: ox - ml, t: oy - mt, r: ox + w + mr, b: oy + height + mb };
            let properties = thumbnail_properties(dest, source, c.shown());
            if update_thumbnail(c.thumb, &properties) {
                self.cells[h].thumb_dirty = false;
            }
            self.preview(h);
            self.back(h);
        }
    }
}

// Whether boxes of these sizes, in this order, all find a spot in a pack area of w x h, by the same rule as TrySpot: the first
// spot, top to bottom and left to right, among the corners next to boxes already placed.
pub fn packs_into(sizes: &[(i32, i32)], w: i32, h: i32) -> bool {
    let mut placed: Vec<(i32, i32, i32, i32)> = Vec::new();
    for &(sw, sh) in sizes {
        let mut xs = vec![0];
        let mut ys = vec![0];
        for b in &placed {
            xs.push(b.0 + b.2 + CELL_GAP);
            ys.push(b.1 + b.3 + CELL_GAP);
        }
        xs.sort_unstable();
        ys.sort_unstable();
        let mut found = None;
        'rows: for &y in &ys {
            if y + sh > h {
                break;
            }
            for &x in &xs {
                if x + sw > w {
                    break;
                }
                let blocked = placed.iter().any(|b| {
                    hit((x, y, sw + CELL_GAP, sh + CELL_GAP), (b.0, b.1, b.2 + CELL_GAP, b.3 + CELL_GAP))
                });
                if !blocked {
                    found = Some((x, y, sw, sh));
                    break 'rows;
                }
            }
        }
        match found {
            Some(spot) => placed.push(spot),
            None => return false,
        }
    }
    true
}
