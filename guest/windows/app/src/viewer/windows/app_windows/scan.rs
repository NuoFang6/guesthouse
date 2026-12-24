//! Reading windows and the scan that decides which have cells.

use super::native::*;
use super::state::*;
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetTitleBarInfo, TITLEBARINFO};

// ================================================================ Reading windows
unsafe extern "system" fn enum_collect(h: HWND, list: LPARAM) -> i32 {
    // SAFETY: the list is the one top_windows lent for the call.
    unsafe { (*(list as *mut Vec<Hwnd>)).push(h as Hwnd) };
    1
}

/// The top-level windows, from the top of the z-order.
pub fn top_windows() -> Vec<Hwnd> {
    let mut list: Vec<Hwnd> = Vec::new();
    // SAFETY: the list outlives the call, which is all the callback sees it in.
    unsafe { EnumWindows(Some(enum_collect), (&raw mut list) as LPARAM) };
    list
}

pub fn is_known_popup_class(cls: &str) -> bool {
    let cls = cls.to_lowercase();
    POPUP_CLASS_PARTS.iter().any(|part| cls.contains(&part.to_lowercase()))
}

pub fn fills_monitor(frame: Rect, w: i32, h: i32) -> bool {
    frame.l <= 0 && frame.t <= 0 && frame.r >= w && frame.b >= h
}

// A player can open a separate, owned WS_POPUP for the video.
pub fn window_role(style: i64, ex: i64, known: bool, owned: bool, fills: bool) -> (bool, bool) {
    let caption = (style & WS_CAPTION) == WS_CAPTION;
    let tool = (ex & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) != 0;
    let full_screen = fills && !caption && !known && !tool;
    let popup = known || (!caption && !full_screen && (tool || (owned && (style & WS_POPUP) != 0)));
    (popup, full_screen)
}

/// The size DWM gives the window's picture, or None.
pub fn thumbnail_size(thumb: isize) -> Option<(i32, i32)> {
    let mut size = windows_sys::Win32::Foundation::SIZE { cx: 0, cy: 0 };
    // SAFETY: the size is a local.
    (unsafe { DwmQueryThumbnailSourceSize(thumb, &mut size) } == 0).then_some((size.cx, size.cy))
}

/// A thumbnail of the window on the overlay, or None.
pub fn register_thumbnail(overlay: Hwnd, h: Hwnd) -> Option<isize> {
    let mut thumb = 0isize;
    // SAFETY: the id is written to a local.
    (unsafe { DwmRegisterThumbnail(hwnd(overlay), hwnd(h), &mut thumb) } == 0).then_some(thumb)
}

pub fn unregister_thumbnail(thumb: isize) {
    // SAFETY: a thumbnail this helper registered.
    unsafe { DwmUnregisterThumbnail(thumb) };
}

impl Cell {
    // Keep the window's identity and what must be put back at the end.
    // Neither the spot nor measurements of the old picture carry over.
    pub fn start_role(&mut self, popup: bool, now: i64, ov_w: i32, ov_h: i32) {
        let old = std::mem::take(self);
        *self = Self {
            src: old.src,
            thumb: old.thumb,
            order: old.order,
            stamp: old.stamp,
            has_orig: old.has_orig,
            orig_l: old.orig_l,
            orig_t: old.orig_t,
            was_zoomed: old.was_zoomed,
            maximized: old.maximized,
            pid: old.pid,
            exe: old.exe,
            cls: old.cls,
            app: old.app,
            name: old.name,
            exe_path: old.exe_path,
            app_pid: old.app_pid,
            id_tries: old.id_tries,
            id_settled: old.id_settled,
            id_state: old.id_state,
            dormant_at: old.dormant_at,
            src_w: old.src_w,
            src_h: old.src_h,
            cell_w: old.src_w.min(ov_w),
            cell_h: old.src_h.min(ov_h),
            frame: old.frame,
            win: old.win,
            active: true,
            born_at: now,
            told_at: old.told_at.filter(|_| !old.popup && !popup),
            ever_placed: old.ever_placed && !old.popup && !popup,
            thumb_dirty: true,
            popup,
            in_done: !popup,
            in_at: now + INSET_FIRST_MS,
            ..Self::default()
        };
    }
}

impl Helper {
    // The program's file name, as the host lists it. Cached; the cache is dropped every 30 s so reused process ids are looked up again.
    pub fn exe_of(&mut self, pid: u32) -> String {
        let now = now();
        if now - self.exe_names_at > 30000 {
            self.exe_names.clear();
            self.exe_names_at = now;
        }
        if let Some(name) = self.exe_names.get(&pid) {
            return name.clone();
        }
        let path = full_path_of(pid);
        let name = if path.is_empty() { "?".to_owned() } else { file_name(&path).to_owned() };
        self.exe_names.insert(pid, name.clone());
        name
    }

    // Decides whether a top-level window is one a cell is made for. Cheap tests first.
    fn probe_window(&self, h: Hwnd) -> Option<Probe> {
        let iconic = is_iconic(h);
        if !is_window_visible(h) && !iconic {
            return None;
        }
        let (_, pid) = thread_process(h);
        if pid == self.my_pid {
            return None;
        }
        let cls = class_of(h);
        if ALWAYS_SKIP.contains(&cls.as_str()) {
            return None;
        }
        if cloaked(h) && !iconic {
            return None;
        }

        let st = window_long(h, GWL_STYLE) & MASK32;
        let ex = window_long(h, GWL_EXSTYLE) & MASK32;
        let owner = get_window(h, GW_OWNER);
        let known = is_known_popup_class(&cls);
        let caption = (st & WS_CAPTION) == WS_CAPTION;
        // An unowned tool window is no app window. One that is a captionless WS_POPUP is a program's own drop-down (Word's
        // dialogs have theirs so): a popup, which only a window of its own program may take (see ComputeParents).
        let stray = (ex & WS_EX_TOOLWINDOW) != 0 && owner == 0 && !known;
        if stray && (caption || (st & WS_POPUP) == 0) {
            return None;
        }

        let mut frame = Rect::default();
        if !iconic {
            frame = frame_or_rect(h)?;
            if frame.r - frame.l < MIN_CELL_SIDE || frame.b - frame.t < MIN_CELL_SIDE {
                return None;
            }
        }
        let fills = !self.screen_grows && fills_monitor(frame, self.ov_w, self.ov_h);
        let (popup, full_screen) = window_role(st, ex, known, owner != 0, fills);
        Some(Probe { h, owner, pid, cls, style: st, ex, popup, full_screen, stray, iconic, frame })
    }

    // ================================================================ Scan: which windows have cells
    pub fn scan(&mut self, now: i64) {
        self.last_scan = now;
        self.raise_overlay();
        let list = top_windows();
        let fg = foreground_window();
        let mut seen = std::collections::HashSet::new();
        let mut z = 0;
        for h in list {
            z += 1;
            let Some(p) = self.probe_window(h) else { continue };
            if self.cells.get(h).is_some_and(|c| c.pid != p.pid || c.cls != p.cls) {
                // A reused handle does not own the old styles or original position.
                self.discard(h);
            }
            if !self.cells.contains(h) {
                // a window first seen minimized has no known size yet; it gets its cell when restored
                if p.iconic {
                    continue;
                }
                if !self.new_cell(&p, now) {
                    continue;
                }
            } else if !self.cells[h].active && !self.wake(h, now) {
                // thumbnail could not be registered; stays dormant, tried again next scan
                continue;
            }
            let c = &self.cells[h];
            if !p.iconic && (c.popup != p.popup || c.full_screen != p.full_screen) {
                self.drop_preview(h);
                self.unback(h);
                self.uncure(h);
                self.unsquare(h);
                self.begin_picture(&p, now);
            }
            seen.insert(h);
            {
                let c = &mut self.cells[h];
                c.z = z;
                c.fg = h == fg;
                c.style = p.style;
                c.ex_style = p.ex;
                c.owner = p.owner;
                c.stray = p.stray;
            }
            self.read_state(h, now);
            self.cells[h].loc_dirty = false;
            if now - self.cells[h].title_at >= TITLE_MS {
                let c = &mut self.cells[h];
                c.title = text_of(h);
                c.title_at = now;
                c.name_dirty = false;
            }
            self.maybe_identify(h, now);
            if !self.cells[h].popup && !self.cells[h].full_screen {
                self.keep_cured(h);
                self.unzoom(h);
            }
        }
        // Cells whose window did not qualify this time.
        for h in self.cells.keys() {
            if seen.contains(&h) {
                continue;
            }
            if !is_window(h) {
                self.release(h);
                continue;
            }
            let c = &self.cells[h];
            if c.active {
                self.sleep(h, now);
            } else if now - c.dormant_at >= (if c.popup { POPUP_GRACE_MS } else { GRACE_MS }) {
                self.release(h);
            }
        }
    }

    fn new_cell(&mut self, p: &Probe, now: i64) -> bool {
        let Some(thumb) = register_thumbnail(self.hwnd, p.h) else { return false };
        let (mut sw, mut sh) = (p.frame.r - p.frame.l, p.frame.b - p.frame.t);
        if let Some((w, h)) = thumbnail_size(thumb).filter(|&(w, h)| w > 0 && h > 0) {
            sw = w;
            sh = h;
        }
        if sw <= 0 || sh <= 0 {
            unregister_thumbnail(thumb);
            return false;
        }
        self.order_counter += 1;
        let exe = self.exe_of(p.pid);
        let c = Cell {
            src: p.h,
            thumb,
            order: self.order_counter,
            stamp: self.order_counter,
            pid: p.pid,
            cls: p.cls.clone(),
            src_w: sw,
            src_h: sh,
            exe,
            ..Cell::default()
        };
        self.cells.insert(c);
        self.begin_picture(p, now);
        true
    }

    fn begin_picture(&mut self, p: &Probe, now: i64) {
        let c = &mut self.cells[p.h];
        c.start_role(p.popup, now, self.ov_w, self.ov_h);
        c.full_screen = p.full_screen;
        c.title = text_of(p.h);
        c.title_at = now;
        c.style = p.style;
        c.ex_style = p.ex;
        c.owner = p.owner;
        c.stray = p.stray;
        c.frame = p.frame;
        c.win = p.frame;
        if !c.popup && !c.full_screen {
            self.read_caption(p.h);
            self.cut_to_monitor(p.h);
            // "when it first appears": before it can be covered
            self.cure(p.h);
            self.square(p.h);
        }
    }

    fn wake(&mut self, h: Hwnd, now: i64) -> bool {
        let Some(thumb) = register_thumbnail(self.hwnd, self.cells[h].src) else { return false };
        let c = &mut self.cells[h];
        c.thumb = thumb;
        c.active = true;
        c.thumb_dirty = true;
        // shown anew, it may have something in it
        if c.clear_wait != 0 {
            c.clear_wait = 0;
            c.in_tries = 0;
            c.in_at = now + INSET_FIRST_MS;
        }
        // its place was given to another meanwhile: it is placed again
        let (popup, placed, x, y, w, height) = (c.popup, c.placed, c.x, c.y, c.cell_w, c.cell_h);
        if popup && placed && self.collides(h, popup, x, y, w, height) {
            self.cells[h].placed = false;
        }
        true
    }

    // The window stopped qualifying (hidden, cloaked, filtered) but still exists: keep its place for a grace period.
    fn sleep(&mut self, h: Hwnd, now: i64) {
        self.drop_preview(h);
        self.unback(h);
        let c = &mut self.cells[h];
        if c.thumb != 0 {
            unregister_thumbnail(c.thumb);
            c.thumb = 0;
        }
        c.active = false;
        c.dormant_at = now;
    }

    pub fn release(&mut self, h: Hwnd) {
        self.uncure(h);
        self.unsquare(h);
        self.discard(h);
    }

    fn discard(&mut self, h: Hwnd) {
        self.sleep(h, 0);
        self.cells.remove(h);
    }

    pub fn release_all(&mut self) {
        for h in self.cells.keys() {
            self.release(h);
        }
    }

    // Reads the window's real rectangles, minimized state and picture size.
    pub fn read_state(&mut self, h: Hwnd, now: i64) {
        let sizes_guard_until = self.sizes_guard_until;
        let c = &mut self.cells[h];
        c.iconic = is_iconic(h);
        c.cloaked = cloaked(h);
        // GetWindowRect says -32000 and the thumbnail size means nothing: keep the last values
        if c.iconic {
            return;
        }
        let read = window_rect(h);
        if let Some(w) = read.filter(|_| c.away_w > 0) {
            // Its size from before the screen changed is on its way back to it (PutSizesBack). Until it has it, the size Windows
            // left it at is not taken, only its place: taken, its host window followed it down and up again.
            if (w.r - w.l != c.away_w || w.b - w.t != c.away_h) && !is_zoomed(h) {
                let (dx, dy) = (w.l - c.win.l, w.t - c.win.t);
                c.win.l += dx;
                c.win.r += dx;
                c.win.t += dy;
                c.win.b += dy;
                c.frame.l += dx;
                c.frame.r += dx;
                c.frame.t += dy;
                c.frame.b += dy;
                return;
            }
            // kept a while after a scale of Windows' own
            if !(c.told_at.is_some() && now < sizes_guard_until) {
                c.away_w = 0;
                c.away_h = 0;
            }
        }
        if let Some(w) = read {
            c.win = w;
        }
        c.frame = dwm_rect(h, DWMWA_EXTENDED_FRAME_BOUNDS).unwrap_or(c.win);
        let (mut sw, mut sh) = (0, 0);
        if c.thumb != 0
            && let Some((w, height)) = thumbnail_size(c.thumb)
        {
            sw = w;
            sh = height;
        }
        if sw <= 0 || sh <= 0 {
            sw = c.frame.r - c.frame.l;
            sh = c.frame.b - c.frame.t;
        }
        if sw > 0 && sh > 0 && (sw != c.src_w || sh != c.src_h) {
            self.on_src_size(h, sw, sh, now);
        }
    }

    // The title bar as Windows reports it for this window: its height down from the top of the frame, and the width of the
    // caption buttons at its right end. A window that has no title bar, or reports none, gets 0. Read when the window is
    // first seen and when its size changes, which is when a title bar changes.
    pub fn read_caption(&mut self, h: Hwnd) {
        let c = &mut self.cells[h];
        let (mut height, mut buttons) = (0, 0);
        // SAFETY: the info is a local of the size it says.
        let mut info: TITLEBARINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<TITLEBARINFO>() as u32;
        if (c.style & WS_CAPTION) == WS_CAPTION
            // SAFETY: as above.
            && unsafe { GetTitleBarInfo(hwnd(c.src), &mut info) } != 0
            && (info.rgstate[0] & (STATE_SYSTEM_INVISIBLE | STATE_SYSTEM_OFFSCREEN)) == 0
        {
            height = 0.max(info.rcTitleBar.bottom - c.frame.t);
            if let Some(b) = dwm_rect(c.src, DWMWA_CAPTION_BUTTON_BOUNDS) {
                buttons = 0.max(b.r - b.l);
            }
            // Store apps (Calculator, Settings) draw their title bar in a frame window that reports no button bounds. Without a width the
            // host's drag strip would cover the buttons, so the width is worked out from the style, as Windows' own buttons are 46 px
            // (at 100%) wide, and a little more is left for the border at the right.
            if buttons == 0 && (c.style & WS_SYSMENU) != 0 {
                let count = 1 + if (c.style & (WS_MINIMIZEBOX | WS_MAXIMIZEBOX)) != 0 { 2 } else { 0 };
                // SAFETY: a plain query.
                let dpi = unsafe { GetDpiForWindow(hwnd(c.src)) } as i32;
                buttons = (count * 46 + 8) * dpi / 96;
            }
        }
        c.caption_h = height;
        c.buttons_w = buttons;
    }
}
