//! A popup's pictures, its margins, what lies beneath it, and which window it belongs to.

use super::form::{invalidate, set_backed, update};
use super::native::*;
use super::place::{thumbnail_properties, update_thumbnail};
use super::scan::{register_thumbnail, unregister_thumbnail};
use super::state::*;
use windows_sys::Win32::Graphics::Dwm::DWM_THUMBNAIL_PROPERTIES;
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    GetDC, GetDIBits, HDC, ReleaseDC, SelectObject,
};

// ================================================================ Popup margins
// A menu of a WinUI program lives in a window that is larger than the menu: around it is room for its shadow, which the
// window leaves clear and DWM's thumbnail shows as a dark band. Windows reports no rectangle for the menu alone, so the
// picture the overlay shows of the popup is read from the screen, and the margin is where its edge is: the shadow is
// dark and smooth, the menu begins at a step. A window whose outer pixels are not dark has no margin.
pub fn lum(px: u32) -> i32 {
    let px = px as i32;
    ((px >> 16) & 255) * 3 / 10 + ((px >> 8) & 255) * 6 / 10 + (px & 255) / 10
}

// The distance from one end of a line of pixels to where the menu starts, or -1 if the line says nothing.
pub fn edge_margin(line: &[u32]) -> i32 {
    let first = lum(line[0]);
    if first > SHADOW_MAX_LUM {
        return 0;
    }
    let limit = (line.len() / 2).min(INSET_MAX + 1);
    for (i, &px) in line.iter().enumerate().take(limit).skip(1) {
        if (lum(px) - first).abs() > STEP_LUM {
            return i as i32;
        }
    }
    -1
}

// Whether a popup's picture, read over the overlay's dark, is a light one: its middle row and column inside its margins.
pub fn reads_light(px: &[u32], w: i32, h: i32, l: i32, t: i32, r: i32, b: i32) -> bool {
    let (mut sum, mut n) = (0i64, 0i64);
    for x in l..w - r {
        sum += i64::from(lum(px[((h / 2) * w + x) as usize]));
        n += 1;
    }
    for y in t..h - b {
        sum += i64::from(lum(px[(y * w + w / 2) as usize]));
        n += 1;
    }
    n > 0 && sum / n >= LIGHT_MIN_LUM
}

/// Whether a picture is all black, looked at every 37th pixel.
pub fn is_blank(px: &[u32]) -> bool {
    px.iter().step_by(37).all(|&pixel| (pixel & 0xFF_FFFF) == 0)
}

/// The margins a picture of w x h says on each side, from its middle row and column: (l, t, r, b), each -1 where it says nothing.
pub fn margins_of(px: &[u32], w: i32, h: i32) -> (i32, i32, i32, i32) {
    let (wu, hu) = (w as usize, h as usize);
    let (mid, cmid) = (hu / 2, wu / 2);
    let row: Vec<u32> = px[mid * wu..mid * wu + wu].to_vec();
    let rrow: Vec<u32> = row.iter().rev().copied().collect();
    let col: Vec<u32> = (0..hu).map(|y| px[y * wu + cmid]).collect();
    let rcol: Vec<u32> = col.iter().rev().copied().collect();
    (edge_margin(&row), edge_margin(&col), edge_margin(&rrow), edge_margin(&rcol))
}

/// A bitmap's 32-bit pixels, from the top row down.
fn read_bits(dc: HDC, bitmap: *mut std::ffi::c_void, w: i32, h: i32) -> Option<Vec<u32>> {
    // SAFETY: the info is a local; the pixels go to a buffer of w x h.
    unsafe {
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..std::mem::zeroed()
        };
        let mut bits = vec![0u32; (w as usize) * (h as usize)];
        (GetDIBits(dc, bitmap, 0, h as u32, bits.as_mut_ptr().cast(), &mut info, 0) != 0).then_some(bits)
    }
}

// The popup's own picture on black, as large as its thumbnail's source and from the same corner (its frame's), or None.
fn print_popup(c: &Cell, w: i32, h: i32) -> Option<Vec<u32>> {
    let win = c.src;
    if is_hung(win) {
        return None;
    }
    let wr = window_rect(win)?;
    let (ww, wh) = (wr.r - wr.l, wr.b - wr.t);
    let ox = 0.max(c.frame.l - wr.l);
    let oy = 0.max(c.frame.t - wr.t);
    if ww < ox + w || wh < oy + h || ww > 8192 || wh > 8192 {
        return None;
    }
    // SAFETY: the device contexts and bitmap are made and freed here.
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, ww, wh);
        let mut bits = None;
        if !dc.is_null() && !bitmap.is_null() {
            let old = SelectObject(dc, bitmap);
            let printed = PrintWindow(hwnd(win), dc, PW_RENDERFULLCONTENT) != 0;
            // GetDIBits wants a bitmap that no device context holds
            SelectObject(dc, old);
            if printed && let Some(all) = read_bits(dc, bitmap, ww, wh) {
                let mut part = vec![0u32; (w as usize) * (h as usize)];
                for y in 0..h as usize {
                    let from = (oy as usize + y) * ww as usize + ox as usize;
                    part[y * w as usize..(y + 1) * w as usize].copy_from_slice(&all[from..from + w as usize]);
                }
                bits = Some(part);
            }
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        ReleaseDC(std::ptr::null_mut(), screen);
        bits
    }
}

fn capture_overlay(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u32>> {
    // SAFETY: as above.
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let mut bits = None;
        if !dc.is_null() && !bitmap.is_null() {
            let old = SelectObject(dc, bitmap);
            let copied = BitBlt(dc, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT) != 0;
            // GetDIBits wants a bitmap that no device context holds
            SelectObject(dc, old);
            if copied {
                bits = read_bits(dc, bitmap, w, h);
            }
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        ReleaseDC(std::ptr::null_mut(), screen);
        bits
    }
}

impl Helper {
    // ================================================================ A popup's pictures
    // A new popup's margins are measured in a spot of its own, on the overlay's dark, and until they are known the host is not
    // told of it. That takes as long as the popup takes to open (0.45 s for a menu of Notepad, measured), and all that time
    // its window's picture showed nothing of it, or a grey form of it that was not ours. So a second picture of the popup, whole,
    // lies over its window's picture meanwhile: where the popup really is, and as far as that picture reaches. It stays a moment
    // longer than the measuring: the first picture moves over the window then, and DWM took the second away a frame before it
    // showed the first there (measured: one picture in about fifty of a menu just opened had no menu in it).
    pub fn preview(&mut self, h: Hwnd) {
        let c = &self.cells[h];
        let meanwhile = if c.in_done { now() < c.pre_until } else { !c.on_site };
        let mut d = Rect::default();
        let mut s = Rect::default();
        let mut want = c.popup && c.shown() && meanwhile;
        if want {
            match self.site_cell(h) {
                None => want = false,
                Some(under) => {
                    let u = &self.cells[under];
                    let bx = 0.max(c.frame.l - c.win.l);
                    let by = 0.max(c.frame.t - c.win.t);
                    let l = u.x + c.frame.l - u.frame.l;
                    let t = u.y + c.frame.t - u.frame.t;
                    d.l = l.max(u.x);
                    d.t = t.max(u.y);
                    d.r = (l + c.src_w - bx).min(u.x + u.cell_w);
                    d.b = (t + c.src_h - by).min(u.y + u.cell_h);
                    s.l = bx + d.l - l;
                    s.t = by + d.t - t;
                    s.r = s.l + d.r - d.l;
                    s.b = s.t + d.b - d.t;
                    want = d.r > d.l && d.b > d.t;
                }
            }
        }
        if !want {
            self.drop_preview(h);
            return;
        }
        if self.cells[h].pre == 0 {
            match register_thumbnail(self.hwnd, self.cells[h].src) {
                Some(pre) => self.cells[h].pre = pre,
                None => return,
            }
        }
        update_thumbnail(self.cells[h].pre, &thumbnail_properties(d, s, true));
    }

    pub fn drop_preview(&mut self, h: Hwnd) {
        let c = &mut self.cells[h];
        if c.pre != 0 {
            unregister_thumbnail(c.pre);
            c.pre = 0;
        }
    }

    // A popup that hid has no picture from that moment. Until the next pass took its picture away, DWM drew in its place what it
    // draws for a window with nothing to show: a grey box with the program's icon (measured, for a frame or two).
    pub fn hide_pictures(&mut self, h: Hwnd) {
        self.drop_preview(h);
        self.unback(h);
        let c = &mut self.cells[h];
        if c.thumb == 0 {
            return;
        }
        // SAFETY: plain values.
        let mut properties: DWM_THUMBNAIL_PROPERTIES = unsafe { std::mem::zeroed() };
        properties.dwFlags = DWM_TNP_VISIBLE;
        properties.fVisible = 0;
        update_thumbnail(c.thumb, &properties);
        // one that shows again before the pass has its picture again
        c.thumb_dirty = true;
    }

    // Finds the margins of the popups whose picture is up. A picture that is not there yet (all black) is tried again shortly.
    // The picture is the popup's own, as DWM has it, on black (PrintPopup): what the popup leaves clear is black in it wherever
    // the popup is shown. Read from the screen it was only so in a spot of its own on the overlay's dark, and a popup with no
    // such spot (a menu of a window nearly as wide as the screen) was shown whole, its shadow's room as part of it, and, pushed
    // in from the screen's edge by that room, beside itself in its window's picture (measured at 1920x1080 and 125 %).
    pub fn measure_insets(&mut self, now: i64) {
        for h in self.cells.keys() {
            let c = &self.cells[h];
            if c.in_done || !c.popup || !c.shown() || c.thumb == 0 || c.thumb_dirty || now < c.in_at {
                continue;
            }
            let (w, height) = (c.src_w, c.src_h);
            let sized = (8..=4096).contains(&w) && (8..=4096).contains(&height);
            let mut px = if sized { print_popup(c, w, height) } else { None };
            if px.is_none() && sized && !c.on_site {
                px = capture_overlay(self.vx + c.x, self.vy + c.y, w, height);
            }
            let unread = px.is_none();
            let blank = px.as_deref().is_none_or(is_blank);
            let c = &mut self.cells[h];
            if blank && c.clear_wait == 0 {
                c.in_tries += 1;
                if c.in_tries < INSET_TRIES_MAX {
                    c.in_at = now + INSET_RETRY_MS;
                    continue;
                }
            }
            // A popup whose picture was read and still has nothing in it shows nothing. File Explorer keeps such a window over
            // its right-click menu, as room for a row of buttons that a click on no file does not have: shown, it covered the
            // menu's upper half with the window beneath it (measured). It gets no cell until something is in it, and is looked
            // at again, more and more rarely.
            if blank && !unread {
                c.clear_wait = if c.clear_wait == 0 {
                    CLEAR_RETRY_MS
                } else {
                    (c.clear_wait * 2).min(CLEAR_RETRY_MAX_MS)
                };
                c.in_at = now + c.clear_wait;
                continue;
            }
            // something is in it now: read as a popup that just came
            if c.clear_wait != 0 {
                c.clear_wait = 0;
                c.in_tries = 0;
                c.have_cand = false;
            }
            let (mut l, mut t, mut r, mut b) = (0, 0, 0, 0);
            if let Some(px) = px.as_deref().filter(|_| !blank) {
                let (ml, mt, mr, mb) = margins_of(px, w, height);
                let all = ml >= 0 && mr >= 0 && mt >= 0 && mb >= 0;
                // A WinUI menu opens with an animation, and its picture is not the final one until that is over. Two readings
                // of the same margins, a beat apart, are taken as the real ones; a menu that never settles is shown whole.
                let same = all
                    && c.have_cand
                    && c.cand_l == ml
                    && c.cand_t == mt
                    && c.cand_r == mr
                    && c.cand_b == mb;
                if !same {
                    c.in_tries += 1;
                    if c.in_tries < INSET_TRIES_MAX {
                        if all {
                            c.have_cand = true;
                            c.cand_l = ml;
                            c.cand_t = mt;
                            c.cand_r = mr;
                            c.cand_b = mb;
                        } else {
                            c.have_cand = false;
                        }
                        c.in_at = now + INSET_RETRY_MS;
                        continue;
                    }
                }
                if same {
                    l = ml;
                    r = mr;
                    t = mt;
                    b = mb;
                }
            }
            if l + r >= w - MIN_CELL_SIDE || t + b >= height - MIN_CELL_SIDE {
                l = 0;
                t = 0;
                r = 0;
                b = 0;
            }
            c.in_l = l;
            c.in_t = t;
            c.in_r = r;
            c.in_b = b;
            c.light = !blank && px.as_deref().is_some_and(|px| reads_light(px, w, height, l, t, r, b));
            c.cell_w = (w - l - r).min(self.ov_w);
            c.cell_h = (height - t - b).min(self.ov_h);
            if c.on_site {
                // the menu alone, still where it really is
                let (x, y) = (self.site_x(&self.cells[h]), self.site_y(&self.cells[h]));
                let c = &mut self.cells[h];
                c.x = x;
                c.y = y;
            } else {
                // its margins known, it may lie wholly over its window
                self.place_inside(h);
            }
            let c = &mut self.cells[h];
            c.in_done = true;
            c.thumb_dirty = true;
            if c.pre != 0 {
                c.pre_until = now + PREVIEW_HOLD_MS;
            }
            self.apply_thumbs();
            // what Back painted is on the screen before the host hears of the popup
            update(self.hwnd);
        }
    }

    // ================================================================ What lies beneath a popup
    // What a popup lets through (the acrylic of a WinUI menu, its round corners) shows what lies under its picture on the overlay.
    // Over its window that is the window (PlaceInside). In a spot of its own it was the overlay's dark: a light menu that hangs
    // out of its window came out grey, with dark wedges at its corners (measured). So a popup that reads light has white beneath
    // it there, as it has over a white window: it is its own colour, and its corners are square in it. A dark one keeps the dark.
    pub fn back(&mut self, h: Hwnd) {
        let c = &self.cells[h];
        let mut want = Rect::default();
        if c.active && c.popup && c.light && c.in_done && c.placed && !c.on_site && !c.hidden {
            // and the pixel beyond (CellGap)
            want = Rect { l: c.x, t: c.y, r: c.x + c.cell_w + 1, b: c.y + c.cell_h + 1 };
        }
        if want == c.backed {
            return;
        }
        self.unback(h);
        self.cells[h].backed = want;
        set_backed(h, want);
        if want.r > want.l {
            invalidate(self.hwnd, want);
        }
    }

    pub fn unback(&mut self, h: Hwnd) {
        let backed = self.cells[h].backed;
        if backed.r > backed.l {
            invalidate(self.hwnd, backed);
        }
        self.cells[h].backed = Rect::default();
        set_backed(h, Rect::default());
    }

    // ================================================================ Popup parents
    // A dialog can move independently of the program that owns it. Attach its
    // menus to the dialog, or to the nearer menu that opened a submenu.
    fn popup_parent(&self, c: &Cell) -> Hwnd {
        let owner = self.owners(c).filter_map(|h| self.cells.get(h)).find(|o| o.active);
        if let Some(o) = owner
            && (o.popup || !c.on_site || !o.shown())
        {
            return o.src;
        }
        if c.on_site {
            return c.site_under;
        }
        // Some toolkits own every menu through a hidden window.
        self.cells
            .values()
            .filter(|b| !b.popup && b.shown() && (!c.stray || b.pid == c.pid || b.app_pid == c.pid))
            .filter_map(|b| {
                let w = i64::from(c.frame.r.min(b.frame.r)) - i64::from(c.frame.l.max(b.frame.l));
                let h = i64::from(c.frame.b.min(b.frame.b)) - i64::from(c.frame.t.max(b.frame.t));
                (w > 0 && h > 0).then(|| ((b.pid == c.pid, w * h, std::cmp::Reverse(b.z)), b.src))
            })
            .max_by_key(|&(score, _)| score)
            .map_or(0, |(_, h)| h)
    }

    pub fn compute_parents(&mut self) {
        for h in self.cells.keys() {
            let c = &self.cells[h];
            if !c.active {
                continue;
            }
            let owner = if c.popup || c.full_screen { 0 } else { self.owner_cell_of(c) };
            let parent = if c.popup { self.popup_parent(c) } else { 0 };
            let rel = self
                .cells
                .get(parent)
                .map(|p| (c.frame.l + c.in_l - p.frame.l - p.in_l, c.frame.t + c.in_t - p.frame.t - p.in_t));
            let c = &mut self.cells[h];
            c.owner_cell = owner;
            c.parent = parent;
            c.has_rel = rel.is_some();
            (c.rel_x, c.rel_y) = rel.unwrap_or_default();
        }
    }
}
