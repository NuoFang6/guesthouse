//! The monitor the windows are on, and Windows' scale and the screen they need.

use super::json::{Value, num};
use super::link::answer;
use super::native::*;
use super::place::{covers_screen, packs_into};
use super::state::*;
use std::sync::Arc;
use windows_sys::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
};
use windows_sys::Win32::Graphics::Gdi::MonitorFromWindow;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow};

// ================================================================ The monitor the windows are on
// A size the display driver does not list yet makes it take its monitor away and bring it back with the new list. For that
// moment (about a quarter of a second, measured) Windows shows on another monitor, QEMU's own display, at its mode and its
// scale, then comes back at the old size and then at the new one. Taken as real, that moment re-placed and re-measured every
// window at another size and scale, and the host closed and opened its windows. So while Windows shows on a monitor that is
// not the one the windows are laid out on, the helper holds: no layout goes out, nothing is placed, parked or un-maximized,
// and no scale is set. When the monitor comes back, every window is placed again on it. One that does not come back within
// AwayMostMs was really replaced, and the windows go to the new one.
pub const AWAY_MOST_MS: i64 = 3000;
pub const SIZES_WAIT_MS: i64 = 3000;
pub const SIZES_GUARD_MS: i64 = 1500;
// The size is given back without waiting for the window, which takes it when its program next looks (350 ms later, measured
// with Notepad). Until it has it, or PutBackMs is over, the size Windows left it at is not taken as its own (ReadState).
pub const PUT_BACK_MS: i64 = 1500;
pub const PUT_BACK_STEP_MS: i64 = 100;
// a new screen is there within 2 s of the need, and a window that follows it soon after
pub const FOLLOW_WATCH_MS: i64 = 10000;

const DC_MODE_SOURCE: i32 = 1;
const QDC_ONLY_ACTIVE_PATHS: u32 = 2;
const DC_GET_DPI_SCALE: i32 = -3;
const DC_SET_DPI_SCALE: i32 = -4;
pub const DPI_STEPS: [i32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

// Windows has one scale for its one monitor. The host asks for a step ("scale"), and the helper sets it live with the undocumented
// DisplayConfigSetDeviceInfo type -4 (what Settings uses; no rights needed), which takes the step relative to the step Windows
// recommends for the monitor. The recommended step changes with the resolution, so the helper works in percentages and sets the
// percentage again after a change of mode. Only Windows' steps can be set live: a custom percentage takes a sign-out.
#[repr(C)]
struct DpiGet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min: i32,
    cur: i32,
    max: i32,
}

#[repr(C)]
struct DpiSet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    rel: i32,
}

fn header(kind: i32, size: usize, path: &DISPLAYCONFIG_PATH_INFO) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: size as u32,
        adapterId: path.sourceInfo.adapterId,
        id: path.sourceInfo.id,
    }
}

/// The monitor's step range: (min, cur, max), or None when DisplayConfig does not say.
fn dpi_get(path: &DISPLAYCONFIG_PATH_INFO) -> Option<(i32, i32, i32)> {
    let mut get =
        DpiGet { header: header(DC_GET_DPI_SCALE, size_of::<DpiGet>(), path), min: 0, cur: 0, max: 0 };
    // SAFETY: the packet is a local of the size its header says.
    (unsafe { DisplayConfigGetDeviceInfo(&mut get.header) } == 0).then_some((get.min, get.cur, get.max))
}

/// Sets the monitor's relative step: 0 when taken, else DisplayConfig's error.
fn dpi_set(path: &DISPLAYCONFIG_PATH_INFO, rel: i32) -> i32 {
    let set = DpiSet { header: header(DC_SET_DPI_SCALE, size_of::<DpiSet>(), path), rel };
    // SAFETY: as above.
    unsafe { DisplayConfigSetDeviceInfo(&set.header) }
}

// The active path's adapter and target, which name the monitor for as long as Windows has it.
fn monitor_key(path: &DISPLAYCONFIG_PATH_INFO) -> String {
    let target = &path.targetInfo;
    format!("{}:{}:{}", target.adapterId.HighPart, target.adapterId.LowPart, target.id)
}

/// The active paths and modes, or None.
fn active_paths() -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    let (mut np, mut nm) = (0u32, 0u32);
    // SAFETY: the counts are locals, and the arrays are as long as they say.
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 || np == 0 {
            return None;
        }
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![std::mem::zeroed(); np as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![std::mem::zeroed(); nm as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            paths.as_mut_ptr(),
            &mut nm,
            modes.as_mut_ptr(),
            std::ptr::null_mut(),
        ) != 0
        {
            return None;
        }
        paths.truncate(np as usize);
        modes.truncate(nm as usize);
        Some((paths, modes))
    }
}

// Even sizes, rounded up: rounded down, a window of an odd height one short of the screen got a screen 1 px short of it,
// and stayed an overflow cell over the others with the need already met (measured: Word 1261 high, 6128x1308).
pub fn need_of(
    sizes: &[(i32, i32)],
    floor: (i32, i32),
    ceiling: (i32, i32),
    taskbar: (i32, i32),
) -> (i32, i32) {
    let tallest = sizes.iter().map(|size| size.1).max().unwrap_or(0);
    let widest = sizes.iter().map(|size| size.0).max().unwrap_or(0);
    let (taskbar_w, taskbar_h) = taskbar;
    let max_w = if ceiling.0 > 0 { ceiling.0 } else { 7680 };
    let max_h = if ceiling.1 > 0 { ceiling.1 } else { 4320 };
    let need_h = (floor.1.max(tallest) + taskbar_h).min(max_h);
    let mut need_w = (floor.0.max(widest) + taskbar_w).min(max_w);
    while need_w < max_w && !packs_into(sizes, need_w - taskbar_w, need_h - taskbar_h) {
        need_w = max_w.min(need_w + 16);
    }
    ((need_w + 1) & !1, (need_h + 1) & !1)
}

pub fn display_line(scale: i32, steps: &[i32], need: Option<(i32, i32)>) -> String {
    let steps: Vec<String> = steps.iter().map(i32::to_string).collect();
    let mut line = format!("{{\"t\":\"display\",\"scale\":{scale},\"steps\":[{}]", steps.join(","));
    if let Some((w, h)) = need {
        line.push_str(&format!(",\"need\":{{\"w\":{w},\"h\":{h}}}"));
    }
    line.push('}');
    line
}

impl Helper {
    // Whether Windows shows on another monitor than the windows' own right now. Looks at Windows each time it is asked.
    pub fn screen_away(&mut self) -> bool {
        let Some((path, source_w, source_h)) = self.first_path() else {
            // no monitor at all: the same moment, as far as the windows go
            if self.away_since < 0 {
                self.away_since = now();
                self.note_sizes();
            }
            return now() - self.away_since < AWAY_MOST_MS;
        };
        let key = monitor_key(&path);
        if self.screen_monitor.is_none() {
            self.screen_monitor = Some(key.clone());
        }
        let now = now();
        // Back on its own monitor, Windows has the mode a moment before the screen's metrics say it (inferred from a layout at the
        // other monitor's 1920x1080 that went out with the path ours again): until both agree, it is still away. The moment can be
        // so short that this is the first look that sees it.
        // the main monitor's
        let (screen_w, screen_h) = (metric(SM_CXSCREEN), metric(SM_CYSCREEN));
        let mut settled = source_w <= 0 || source_h <= 0 || (source_w == screen_w && source_h == screen_h);
        // The work area follows last: it was still the other monitor's 1920x1020 with the screen back at 6216x1300, and every window
        // packed into it hid the others (inferred from host windows closed at each change of mode). The taskbar takes one edge, so
        // a work area that is the screen's in neither direction is not this screen's yet.
        let wa = work_area().unwrap_or_default();
        if settled && wa.r > wa.l && wa.r - wa.l != screen_w && wa.b - wa.t != screen_h {
            settled = false;
        }
        // A screen that never agrees by these rules (bars on two edges, say) is taken as it is once it has stood AwayMostMs, and not
        // held again while it stays so.
        let shape =
            format!("{source_w}x{source_h} {screen_w}x{screen_h} {},{},{},{}", wa.l, wa.t, wa.r, wa.b);
        let ours = self.screen_monitor.as_deref() == Some(key.as_str());
        if !settled && ours && self.taken_shape.as_deref() == Some(shape.as_str()) {
            settled = true;
        }
        if ours && settled {
            if self.away_since >= 0 {
                self.away_since = -1;
                self.back_on_screen();
            }
            return false;
        }
        if self.away_since < 0 {
            self.away_since = now;
            self.note_sizes();
        }
        // The other monitor keeps a scale of its own, and every window was made to follow it there and back (measured: 125 % on
        // QEMU's display, Paint smaller and a dialog larger after each change of mode). Given the windows' scale, which Windows
        // keeps for that monitor too, the next moment there changes no window. DisplayConfig cannot set a monitor that is not shown.
        if !ours && self.wanted_percent > 0 && self.percent_now() != self.wanted_percent {
            let _ = self.set_scale(self.wanted_percent);
        }
        if now - self.away_since < AWAY_MOST_MS {
            return true;
        }
        if ours {
            self.taken_shape = Some(shape);
        }
        // it stayed: this is the windows' monitor now
        self.screen_monitor = Some(key);
        self.away_since = -1;
        self.back_on_screen();
        false
    }

    // Windows fits every window into the other monitor for that moment and puts them back about, not exactly: Word came back 1 px
    // taller than the work area and became an overflow cell that hid the others, until the screen grew for it (measured). So
    // the size each window had before is noted, and given back to a window Windows left at another size. Parking does the place.
    // One still owed its size from the change before keeps that one: two changes can follow each other within half a second.
    //
    // A size belongs to the scale Windows was at: at another scale every program gives its window another size, and that one
    // is the window's own. The size from before a change of scale, given back, left every window a fifth larger than it had
    // been (measured: a helper that started with Windows at 150 % and was asked for 125 %; Notepad stayed 1906x1069 for 1586x893).
    // So a size is given back only at the scale it was read at. At the scale the host asked for it is dropped; at one Windows
    // took by itself for a moment (Work) it waits for the scale to be back, SizesWaitMs at most.
    //
    // A scale Windows took by itself and was put back from (KeepScale) reaches each program twice, there and back, when the
    // program next looks, and a window can take only the way back: a dialog the host had just heard of had its size, then
    // 150/175 of it (measured: 1755x909 to 1506x779 as the screen grew to 2880 wide; its host window closed and opened). So
    // for SizesGuardMs after such a scale is put back, a window the host knows keeps its size noted though it has it, and is
    // given it again whenever it is found at another.
    pub fn note_sizes(&mut self) {
        let read_percent = self.read_percent;
        for c in self.cells.values_mut() {
            if c.away_w > 0 || c.popup || c.full_screen || !c.active || c.iconic || is_zoomed(c.src) {
                continue;
            }
            c.away_w = c.win.r - c.win.l;
            c.away_h = c.win.b - c.win.t;
            c.away_until = i64::MAX;
            c.away_percent = read_percent;
        }
    }

    pub fn put_sizes_back(&mut self) {
        let now = now();
        let percent = self.percent_now();
        let (mut waits, guard) = (false, now < self.sizes_guard_until);
        let (wanted, wait_since, guard_until) =
            (self.wanted_percent, self.sizes_wait_since, self.sizes_guard_until);
        for c in self.cells.values_mut() {
            if c.away_w <= 0 {
                continue;
            }
            if c.away_percent != 0 && c.away_percent != percent {
                let settled = percent == wanted
                    || wanted == 0
                    || (wait_since >= 0 && now - wait_since >= SIZES_WAIT_MS);
                if settled {
                    c.away_w = 0;
                    c.away_h = 0;
                } else {
                    waits = true;
                }
                continue;
            }
            let h = c.src;
            let owed = !c.popup
                && is_window(h)
                && !is_iconic(h)
                && !is_zoomed(h)
                && !is_hung(h)
                && window_rect(h).is_some_and(|w| w.r - w.l != c.away_w || w.b - w.t != c.away_h);
            if !owed {
                if guard && c.told_at.is_some() {
                    c.away_until = guard_until;
                } else {
                    c.away_w = 0;
                    c.away_h = 0;
                }
                continue;
            }
            set_window_pos(
                h,
                0,
                0,
                0,
                c.away_w,
                c.away_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
            c.away_until = now + PUT_BACK_MS;
        }
        if !waits {
            self.sizes_wait_since = -1;
        } else if self.sizes_wait_since < 0 {
            self.sizes_wait_since = now;
        }
    }

    // Windows sizes windows at a change of mode on their own monitor as well, with no moment on another. One that reaches
    // past the new screen is cut to the work area less a pixel on each side, and a window as wide as the host's monitor
    // always does, by its invisible borders (measured: 2560x1440 was 2548x1433 after a second program closed and the screen
    // shrank; other times it was given a size it had had before). Windows has done so before WM_DISPLAYCHANGE is here, and
    // a pass can run before the message (16 ms before, measured). So whoever first sees a screen of another size, the
    // message or a pass, gives the sizes last read back, before any is read again. The work area counts as the screen
    // here: it is what Windows fits the windows into, and the taskbar can settle after the change of mode.
    pub fn keep_sizes(&mut self) {
        let first = self.seen_w == 0;
        if !self.new_screen() || first {
            return;
        }
        self.note_sizes();
        self.put_sizes_back();
    }

    // Whether the screen or its work area is another than at the last call.
    fn new_screen(&mut self) -> bool {
        let (w, h) = (metric(SM_CXSCREEN), metric(SM_CYSCREEN));
        let wa = work_area().unwrap_or(self.seen_work);
        if w == self.seen_w && h == self.seen_h && wa == self.seen_work {
            return false;
        }
        self.seen_w = w;
        self.seen_h = h;
        self.seen_work = wa;
        true
    }

    // Windows shows on the windows' monitor again, at whatever it is now: the overlay, the scale and every cell follow it.
    // Windows moved windows onto the other monitor meanwhile; parking puts each back under its cell.
    fn back_on_screen(&mut self) {
        self.new_screen();
        self.put_sizes_back();
        self.fit_to_screen();
        self.keep_scale();
        self.scale_watch_until = now() + SCALE_WATCH_MS;
        // Windows can maximize again a window that opened maximized when the monitor comes back (measured: Paint 7468x1309 at -1,-8
        // right after one). That is not the window insisting, so it does not count towards giving up (Unzoom).
        for h in self.cells.keys() {
            let c = &mut self.cells[h];
            c.park_tries = 0;
            c.park_after = 0;
            c.unzoom_tries = 0;
            if !c.popup {
                self.read_caption(h);
            }
        }
        self.place_again();
    }

    // What the helper changed in Windows, undone as far as it can be: each window it moved that is still there and is neither minimized
    // nor maximized goes back to where it was, and the scale goes back to the one before the host first asked for another.
    fn put_back(&mut self) {
        for c in self.cells.values() {
            let h = c.src;
            if c.held_zoomed && is_zoomed(h) && !is_hung(h) {
                show_window_async(h, SW_RESTORE);
                show_window_async(h, SW_MAXIMIZE);
                continue;
            }
            if c.popup || !is_window(h) || is_iconic(h) || is_zoomed(h) || is_hung(h) {
                continue;
            }
            if c.was_zoomed {
                show_window_async(h, SW_MAXIMIZE);
                continue;
            }
            if !c.has_orig {
                continue;
            }
            set_window_pos(
                h,
                0,
                c.orig_l,
                c.orig_t,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
        self.wanted_percent = 0;
        if self.original_percent > 0 && self.percent_now() != self.original_percent {
            let _ = self.set_scale(self.original_percent);
        }
        self.put_steps_back();
        // What the user has it at, and not what this helper found: one before it may have been ended with no time to put it back.
        if user_wants_windows_to_move() {
            set_windows_move(true);
        }
    }

    pub fn shutdown(&mut self) {
        if self.shut_down {
            return;
        }
        self.shut_down = true;
        self.stop_timers_and_hooks();
        // the windows to where they were, and Windows' scale to what it was
        self.put_back();
        // unregisters thumbnails and undoes the layered cure
        self.release_all();
        let link = self.shared.links().current.take();
        if let Some(link) = link {
            link.close();
        }
    }

    // ================================================================ Windows' scale and the screen the windows need
    // The active path of the windows' monitor when Windows shows on it, else the first active path, with the size of its source
    // mode (0 when DisplayConfig does not say).
    fn first_path(&self) -> Option<(DISPLAYCONFIG_PATH_INFO, i32, i32)> {
        let (paths, modes) = active_paths()?;
        let mut path = *paths.first()?;
        if let Some(found) = paths.iter().find(|one| Some(monitor_key(one)) == self.screen_monitor) {
            path = *found;
        }
        let (mut source_w, mut source_h) = (0, 0);
        // SAFETY: the union is read as DisplayConfig fills it for a path without virtual modes, and a mode as its type says.
        unsafe {
            let m = path.sourceInfo.Anonymous.modeInfoIdx as usize;
            if m < modes.len() && modes[m].infoType == DC_MODE_SOURCE {
                source_w = modes[m].Anonymous.sourceMode.width as i32;
                source_h = modes[m].Anonymous.sourceMode.height as i32;
            }
        }
        Some((path, source_w, source_h))
    }

    // Windows' percentage now, from the monitor (the helper is per-monitor aware). GetDpiForSystem keeps the one of sign-in, and the
    // overlay's own DPI follows a change only once its WM_DPICHANGED has come.
    pub fn percent_now(&self) -> i32 {
        let (mut x, mut y) = (0u32, 0u32);
        // SAFETY: the dpi is written to locals.
        unsafe {
            if GetDpiForMonitor(MonitorFromWindow(hwnd(self.hwnd), 1), 0, &mut x, &mut y) != 0 {
                x = GetDpiForWindow(hwnd(self.hwnd));
            }
        }
        (f64::from(x) * 100.0 / 96.0).round_ties_even() as i32
    }

    // The steps Windows offers now, from the smallest, and the index of the one it recommends; empty when DisplayConfig does not say.
    fn offered_steps(&self) -> (Vec<i32>, i32) {
        let Some((path, _, _)) = self.first_path() else { return (Vec::new(), -1) };
        let Some((min, _, max)) = dpi_get(&path) else { return (Vec::new(), -1) };
        offered_from(min, max)
    }

    // Sets Windows' scale to a step it offers. None when it took it, else why not.
    pub fn set_scale(&mut self, percent: i32) -> Option<String> {
        let (offered, recommended) = self.offered_steps();
        if !offered.contains(&percent) {
            let list: Vec<String> = offered.iter().map(i32::to_string).collect();
            return Some(format!(
                "Windows does not offer {percent} % at this resolution (it offers {})",
                list.join(",")
            ));
        }
        // the smallest is written again as the lowest step
        if self.percent_now() == percent && percent != DPI_STEPS[0] {
            return None;
        }
        let Some((path, _, _)) = self.first_path() else { return Some("no display path".to_owned()) };
        let index = DPI_STEPS.iter().position(|&step| step == percent).map_or(-1, |at| at as i32);
        let mut rel = index - recommended;
        // Windows keeps the step relative to the one it recommends, which grows with the resolution: 100 % kept as "two below" became
        // 150 % on a wider screen, by itself, and every window was scaled up and back (measured, 6128x1300). It takes a step below the
        // smallest it offers and shows the smallest (measured: cur -10 with min -4, at 100 %), so the smallest is kept as the lowest
        // step there is, which stays 100 % at every resolution.
        if percent == DPI_STEPS[0] {
            rel = -(DPI_STEPS.len() as i32 - 1);
        }
        let key = monitor_key(&path);
        if !self.original_steps.contains_key(&key)
            && let Some((_, cur, _)) = dpi_get(&path)
        {
            self.original_steps.insert(key, cur);
        }
        let result = dpi_set(&path, rel);
        (result != 0).then(|| format!("Windows refused the scale, error {result}"))
    }

    // Writes back each shown monitor's relative step from before the helper set one.
    fn put_steps_back(&self) {
        let Some((paths, _)) = active_paths() else { return };
        for path in &paths {
            if let Some(&rel) = self.original_steps.get(&monitor_key(path)) {
                dpi_set(path, rel);
            }
        }
    }

    // The smallest screen, within the host's floor and ceiling, that holds every window at its own size with none overflowing,
    // packed as the helper packs them after a change of mode (every cell placed again, in order). The height is the floor's, or
    // the tallest window's; the width grows from the floor in steps of 16 until all fit. None until the host has said its floor.
    // The taskbar's strip is on top of that, so that the room left for windows is a monitor's worth: a window the host sized
    // to its monitor (maximized there, or tiled) then fits as it is. With the taskbar inside the floor, a window as tall as
    // the monitor cost a new screen 48 px taller and one back after (measured with a tile), and Windows gives a window back
    // about its size after a new screen, not exactly.
    pub fn need(&mut self) -> Option<(i32, i32)> {
        if self.floor_w <= 0 || self.floor_h <= 0 {
            return None;
        }
        let taskbar_h = 0.max(self.ov_h - (self.pack_b - self.pack_t));
        let taskbar_w = 0.max(self.ov_w - (self.pack_r - self.pack_l));
        let mut order: Vec<(i32, i32, i32)> = Vec::new();
        for h in self.cells.keys() {
            let c = &self.cells[h];
            if !c.active || c.popup || c.iconic {
                continue;
            }
            // A maximized window, and one that follows the screen's size, takes the screen it is given, and the floor is a
            // monitor's worth: counting it would make the screen grow to the ceiling and stay there.
            if (is_zoomed(h) && !c.held_zoomed) || self.follows_screen(h, now()) {
                continue;
            }
            let c = &self.cells[h];
            let (cw, ch) = (c.src_w - c.in_l - c.in_r, c.src_h - c.in_t - c.in_b);
            if cw <= 0 || ch <= 0 {
                continue;
            }
            order.push((c.order, cw, ch));
        }
        order.sort_by_key(|one| one.0);
        let sizes: Vec<(i32, i32)> = order.iter().map(|one| (one.1, one.2)).collect();
        Some(need_of(
            &sizes,
            (self.floor_w, self.floor_h),
            (self.ceil_w, self.ceil_h),
            (taskbar_w, taskbar_h),
        ))
    }

    // Whether a window is as large as the screen because it follows the screen, as a game in borderless full screen does, and
    // not because it was sized so. The host sizes a window to its monitor when it is maximized there with no panel in the way,
    // and in a guest whose taskbar hides itself that is the whole screen. Such a window has a title bar and keeps its size.
    // Left out of the need, the need is met without it and the next program never gets room beside it (measured before the
    // taskbar's strip was added to the need: a program started then was never seen). Counted, the screen grows to hold the
    // next window beside it. One with a title bar that covers the screen again after the screen grew has followed it after
    // all, and is left out from then on (measured with a test window: one step up, one back, then still).
    // A window that sets its own bounds to the screen's has a frame narrower than the screen by its unseen borders, and
    // follows the screen as much as one whose frame covers it (measured with a test window: 42 px taller every 1.5 s, on and on).
    fn follows_screen(&mut self, h: Hwnd, now: i64) -> bool {
        let (w, height) = (metric(SM_CXSCREEN), metric(SM_CYSCREEN));
        let c = &mut self.cells[h];
        // By its outer rectangle, which is what such a window sets: its picture is narrower than that by the unseen borders, so
        // by its picture it was never as large as the screen, and the screen grew to the largest there is (measured).
        let covers = covers_screen(c);
        if !covers && (c.win.r - c.win.l < w || c.win.b - c.win.t < height) {
            return false;
        }
        if c.follows || (covers && (c.style & WS_CAPTION) != WS_CAPTION) {
            return true;
        }
        if c.cover_w == 0 || now - c.cover_at > FOLLOW_WATCH_MS {
            c.cover_w = w;
            c.cover_h = height;
            c.cover_at = now;
        } else if w > c.cover_w || height > c.cover_h {
            c.follows = true;
        }
        c.follows
    }

    pub fn display_line(&mut self) -> String {
        let (offered, _) = self.offered_steps();
        // While a scale settles the windows are not at the sizes they will have, and the screen they need is not said: said
        // as a link came up with Windows at 150 %, it was the largest there is, and the host set it (measured).
        let need = if now() < self.hold_until { None } else { self.need() };
        display_line(self.percent_now(), &offered, need)
    }

    // Sends the display line when anything in it changed, after each layout.
    pub fn display_step(&mut self, always: bool) {
        // a scale Windows took by itself is not said (KeepScale)
        self.keep_scale();
        // a scale is settling: the host hears of it with the windows (Held)
        if !always && now() < self.hold_until {
            return;
        }
        let line = self.display_line();
        if line == self.last_display && !always {
            return;
        }
        self.last_display = line.clone();
        if let Some(link) = self.current().filter(|link| link.greeted()) {
            link.send(line);
        }
    }

    // A change of mode can change the step Windows recommends, and with it the percentage a relative step means. Windows may
    // apply that after WM_DISPLAYCHANGE, so this runs at WM_DPICHANGED too; the host's own asks set wantedPercent first.
    // It runs before anything is said to the host as well (Held, DisplayStep): Windows can be at its own scale in the middle
    // of a pass, before either message has come. Told of 150 % for that moment, the host asked a maximized window to be
    // 2304x1296 on a screen 1140 high, and the window closed and opened again (measured: a second program started beside it).
    // A step Windows does not offer, or has not taken after ScaleWatchMs, is left: the host hears what Windows has and asks anew.
    pub fn keep_scale(&mut self) {
        if self.wanted_percent <= 0 || self.percent_now() == self.wanted_percent {
            self.strayed_at = -1;
            return;
        }
        let now = now();
        if self.strayed_at < 0 {
            self.strayed_at = now;
        }
        if now - self.strayed_at > SCALE_WATCH_MS || self.set_scale(self.wanted_percent).is_some() {
            return;
        }
        // the host is not told of the moment between (Held)
        self.hold(now + SCALE_SETTLE_MS);
        // as last read at the scale that is back (PutSizesBack)
        if self.read_percent == self.wanted_percent {
            self.note_sizes();
        }
        self.sizes_guard_until = now + SCALE_SETTLE_MS + SIZES_GUARD_MS;
    }

    pub fn on_scale_request(&mut self, link: &Arc<Link>, n: i64, r: &Value) {
        let percent = num(r, "percent", 0) as i32;
        if self.screen_away() {
            answer(link, n, false, "Windows shows on another monitor for a moment");
            return;
        }
        if self.original_percent == 0 {
            self.original_percent = self.percent_now();
        }
        // Wanted first: Windows may send WM_DPICHANGED while the scale is set, and KeepScale there would set the old one back.
        let (before, had) = (self.wanted_percent, self.percent_now());
        self.wanted_percent = percent;
        let why = self.set_scale(percent);
        if why.is_some() {
            self.wanted_percent = before;
        }
        answer(link, n, why.is_none(), why.as_deref().unwrap_or(""));
        self.scan_due = true;
        self.kick();
        let now = now();
        // Every program lays itself out at a new scale: the host hears of the scale and of the windows together, once they
        // have (Held). A host that asks for the scale Windows has is waited for no longer.
        // At a larger scale the windows need a larger screen, and until it is there one of them has no place: told of that
        // moment, the host closed its window and opened it again two seconds later (measured, 125 to 150 % with two windows).
        // So the host hears of the windows once the screen has grown for them, as at its link's start.
        if why.is_none() && self.percent_now() != had {
            self.greeting = true;
            self.greet_at = now;
            self.hold(now + SCALE_SETTLE_MS);
            return;
        }
        if self.greeting && self.hold_until > now {
            self.hold_until = now;
        }
        self.display_step(true);
    }

    pub fn on_screen_request(&mut self, link: &Arc<Link>, n: i64, r: &Value) {
        let floor = r.get("floor").filter(|value| value.is_object());
        let ceiling = r.get("ceiling").filter(|value| value.is_object());
        let Some(floor) = floor else {
            answer(link, n, false, "screen needs a floor");
            return;
        };
        self.floor_w = num(floor, "w", 0) as i32;
        self.floor_h = num(floor, "h", 0) as i32;
        self.ceil_w = ceiling.map_or(0, |ceiling| num(ceiling, "w", 0) as i32);
        self.ceil_h = ceiling.map_or(0, |ceiling| num(ceiling, "h", 0) as i32);
        answer(link, n, true, "");
        // else the next pass after the monitor is back says it
        if !self.screen_away() {
            self.display_step(true);
        }
    }
}

/// The steps Windows offers for a relative range, and the index of the one it recommends.
// The steps count from the one Windows recommends, and the smallest it offers is always 100 %, so the recommended one is
// as many steps above 100 % as the smallest lies below it. Cur is no base: Windows keeps the step it was last set to and
// clamps it (measured: cur -3 with min 0, at 100 %), so "the percentage now minus cur" offered 175 % and up at 100 %.
pub fn offered_from(min: i32, max: i32) -> (Vec<i32>, i32) {
    let recommended = -min;
    if recommended < 0 || recommended >= DPI_STEPS.len() as i32 {
        return (Vec::new(), -1);
    }
    let offered = (min..=max)
        .map(|rel| recommended + rel)
        .filter(|&i| i >= 0 && i < DPI_STEPS.len() as i32)
        .map(|i| DPI_STEPS[i as usize])
        .collect();
    (offered, recommended)
}
