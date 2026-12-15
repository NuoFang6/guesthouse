//! Start-up, the overlay and its message loop, the events that wake it, and the input desktop.
//!
//! The C# helper was a WinForms Form; this is a plain Win32 window with the same styles and its own
//! message loop. Everything that touches the helper's state runs on this thread. Windows can call the
//! window procedure or a WinEvent back from inside a call the helper makes (a message sent to a
//! window of another program lets the sender take messages sent to it meanwhile), which C# took as it
//! came; here such a call finds the helper busy and waits in a queue until the outer call is done.

use super::native::*;
use super::state::*;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject,
    EndPaint, FillRect, InvalidateRect, PAINTSTRUCT, SelectObject, UpdateWindow,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

// The timers that were WinForms Timers.
const WORK_TIMER: usize = 1;
const HEARTBEAT_TIMER: usize = 2;
const PENDING_TIMER: usize = 3;
// Work handed over from another thread is waiting (BeginInvoke).
const WM_JOBS: u32 = wm::WM_APP + 1;

/// Work for the helper that came while it was busy, run once it is not.
type Later = Box<dyn FnOnce(&mut Helper)>;

thread_local! {
    static HELPER: RefCell<Option<Helper>> = const { RefCell::new(None) };
    static LATER: RefCell<VecDeque<Later>> = const { RefCell::new(VecDeque::new()) };
    static JOBS: RefCell<Option<Receiver<Job>>> = const { RefCell::new(None) };
    // What the overlay has painted white, by window: kept apart from the helper, as painting can be
    // asked for while the helper is busy (Update).
    static BACKED: RefCell<HashMap<Hwnd, Rect>> = RefCell::new(HashMap::new());
}

/// Runs the work on the helper now, or once the helper is no longer busy. A panic in it is caught,
/// as the C# caught every exception of a pass.
pub fn with_helper(job: impl FnOnce(&mut Helper) + 'static) {
    let mut job: Option<Later> = Some(Box::new(job));
    HELPER.with(|slot| {
        if let Ok(mut helper) = slot.try_borrow_mut()
            && let (Some(helper), Some(job)) = (helper.as_mut(), job.take())
        {
            let _ = catch_unwind(AssertUnwindSafe(|| job(helper)));
        }
    });
    if let Some(job) = job {
        LATER.with(|later| later.borrow_mut().push_back(job));
        return;
    }
    run_later();
}

fn run_later() {
    loop {
        let Some(job) = LATER.with(|later| later.borrow_mut().pop_front()) else { return };
        let mut job = Some(job);
        HELPER.with(|slot| {
            if let Ok(mut helper) = slot.try_borrow_mut()
                && let (Some(helper), Some(job)) = (helper.as_mut(), job.take())
            {
                let _ = catch_unwind(AssertUnwindSafe(|| job(helper)));
            }
        });
        if let Some(job) = job {
            LATER.with(|later| later.borrow_mut().push_front(job));
            return;
        }
    }
}

/// Hands work to the UI thread from another (BeginInvoke).
pub fn begin_invoke(shared: &Shared, job: Job) {
    let sent = shared.jobs.lock().ok().and_then(|jobs| jobs.as_ref().map(|jobs| jobs.send(job).is_ok()));
    if sent == Some(true) {
        post_message(shared.window.load(Ordering::SeqCst), WM_JOBS);
    }
}

// Runs until the overlay closes, which the stop script asks for with the quit file.
pub fn run(key: String, reader: Option<std::io::BufReader<super::serial::Port>>) -> i32 {
    // SAFETY: per-monitor v2, before any window exists.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let (sender, receiver) = channel::<Job>();
    let shared = Arc::new(Shared {
        key,
        links: Mutex::new(Links::default()),
        host_maximizes: AtomicBool::new(false),
        unauthenticated: AtomicI32::new(0),
        window: AtomicIsize::new(0),
        jobs: Mutex::new(Some(sender)),
    });
    let mut helper = Helper::new(shared.clone(), session_id(), std::process::id());
    helper.fit_to_screen_values();
    let Some(window) = create_overlay(&helper) else { return 1 };
    helper.hwnd = window;
    shared.window.store(window, Ordering::SeqCst);
    JOBS.with(|jobs| *jobs.borrow_mut() = Some(receiver));
    HELPER.with(|slot| *slot.borrow_mut() = Some(helper));
    with_helper(|helper| helper.on_handle_created());
    let server = match reader {
        Some(reader) => Some(std::thread::spawn(move || super::serial::serve(&shared, reader))),
        None => {
            std::thread::spawn(move || super::link::listen(&shared));
            None
        }
    };
    // SAFETY: shown without activation, as ShowWithoutActivation said.
    unsafe { wm::ShowWindow(hwnd(window), SW_SHOWNOACTIVATE) };
    // SAFETY: the message loop of this thread, with a message of its own.
    unsafe {
        let mut message: wm::MSG = std::mem::zeroed();
        while wm::GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            wm::TranslateMessage(&message);
            wm::DispatchMessageW(&message);
        }
    }
    // Whatever was left waiting, and the shutdown if WM_CLOSE found the helper busy.
    run_later();
    with_helper(Helper::shutdown);
    if let Some(server) = server {
        let _ = server.join();
    }
    0
}

/// A new session id: 32 hex digits, as Guid.NewGuid().ToString("N") gives, of version 4.
fn session_id() -> String {
    let mut id: Vec<char> =
        crate::viewer::windows::nonce().unwrap_or_else(|| "0".repeat(32)).chars().collect();
    id[12] = '4';
    id[16] = ['8', '9', 'a', 'b'][id[16].to_digit(16).unwrap_or(0) as usize % 4];
    id.into_iter().collect()
}

fn create_overlay(helper: &Helper) -> Option<Hwnd> {
    let class = wide("GuesthouseAppWindows");
    // SAFETY: the class and window take strings that live through the calls.
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let mut description: wm::WNDCLASSEXW = std::mem::zeroed();
        description.cbSize = std::mem::size_of::<wm::WNDCLASSEXW>() as u32;
        description.lpfnWndProc = Some(window_procedure);
        description.hInstance = instance;
        description.hCursor = wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW);
        description.lpszClassName = class.as_ptr();
        // The serial helper can open several successive overlays in this process.
        if wm::RegisterClassExW(&description) == 0
            && windows_sys::Win32::Foundation::GetLastError()
                != windows_sys::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS
        {
            return None;
        }
        let ex =
            (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST) as u32;
        let style = wm::WS_POPUP | wm::WS_CLIPCHILDREN | wm::WS_CLIPSIBLINGS;
        let window = wm::CreateWindowExW(
            ex,
            class.as_ptr(),
            class.as_ptr(),
            style,
            helper.vx,
            helper.vy,
            helper.ov_w,
            helper.ov_h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        (!window.is_null()).then_some(window as Hwnd)
    }
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        wm::WM_PAINT => {
            paint(window as Hwnd);
            return 0;
        }
        wm::WM_ERASEBKGND => return 1,
        wm::WM_TIMER => {
            match wparam {
                WORK_TIMER => with_helper(Helper::on_work_tick),
                HEARTBEAT_TIMER => with_helper(Helper::on_heartbeat),
                PENDING_TIMER => with_helper(Helper::on_pending_tick),
                _ => {}
            }
            return 0;
        }
        WM_JOBS => {
            take_jobs();
            return 0;
        }
        WM_DPICHANGED => {
            with_helper(Helper::on_dpi_changed);
            return 0;
        }
        WM_DISPLAYCHANGE => with_helper(Helper::on_display_change),
        WM_SETTINGCHANGE => with_helper(Helper::on_work_area_change),
        WM_WTSSESSION_CHANGE => with_helper(move |helper| helper.on_session_change(wparam)),
        wm::WM_CLOSE => {
            with_helper(Helper::shutdown);
            // SAFETY: the overlay is this thread's own.
            unsafe { wm::DestroyWindow(window) };
            return 0;
        }
        wm::WM_ENDSESSION if wparam != 0 => with_helper(Helper::shutdown),
        wm::WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { wm::PostQuitMessage(0) };
            return 0;
        }
        _ => {}
    }
    // SAFETY: the message as it came.
    unsafe { wm::DefWindowProcW(window, message, wparam, lparam) }
}

fn take_jobs() {
    loop {
        let Some(job) = JOBS.with(|jobs| jobs.borrow().as_ref().and_then(|jobs| jobs.try_recv().ok())) else {
            return;
        };
        with_helper(move |helper| job(helper));
    }
}

// The overlay is its dark all over, but for the white beneath a light popup in a spot of its own (Back).
fn paint(window: Hwnd) {
    // SAFETY: painting of the overlay, with objects made and freed here.
    unsafe {
        let mut paint: PAINTSTRUCT = std::mem::zeroed();
        let screen = BeginPaint(hwnd(window), &mut paint);
        if screen.is_null() {
            return;
        }
        let area = Rect::from_win32(paint.rcPaint);
        let (w, h) = (area.r - area.l, area.b - area.t);
        if w > 0 && h > 0 {
            // Drawn off screen first, as the form was double buffered.
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(dc, bitmap);
            let dark = CreateSolidBrush(rgb(40, 40, 48));
            let white = CreateSolidBrush(rgb(255, 255, 255));
            FillRect(dc, &Rect { l: 0, t: 0, r: w, b: h }.win32(), dark);
            BACKED.with(|backed| {
                for rect in backed.borrow().values() {
                    if rect.r > rect.l {
                        let moved = Rect {
                            l: rect.l - area.l,
                            t: rect.t - area.t,
                            r: rect.r - area.l,
                            b: rect.b - area.t,
                        };
                        FillRect(dc, &moved.win32(), white);
                    }
                }
            });
            BitBlt(screen, area.l, area.t, w, h, dc, 0, 0, SRCCOPY);
            DeleteObject(dark);
            DeleteObject(white);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
        }
        EndPaint(hwnd(window), &paint);
    }
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

/// Notes what the overlay paints white beneath a window's popup.
pub fn set_backed(cell: Hwnd, rect: Rect) {
    BACKED.with(|backed| {
        let mut backed = backed.borrow_mut();
        if rect.r > rect.l {
            backed.insert(cell, rect);
        } else {
            backed.remove(&cell);
        }
    });
}

pub fn invalidate(window: Hwnd, rect: Rect) {
    // SAFETY: the rectangle is a local.
    unsafe { InvalidateRect(hwnd(window), &rect.win32(), 0) };
}

pub fn update(window: Hwnd) {
    // SAFETY: the overlay is this thread's own.
    unsafe { UpdateWindow(hwnd(window)) };
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    let window = window as Hwnd;
    with_helper(move |helper| helper.on_win_event(event, window, object, child));
}

impl Helper {
    /// The overlay's place and the pack area, before the overlay exists.
    pub fn fit_to_screen_values(&mut self) {
        self.vx = metric(SM_XVIRTUALSCREEN);
        self.vy = metric(SM_YVIRTUALSCREEN);
        self.ov_w = metric(SM_CXVIRTUALSCREEN);
        self.ov_h = metric(SM_CYVIRTUALSCREEN);
        self.fit_pack_area();
    }

    pub fn fit_to_screen(&mut self) {
        self.fit_to_screen_values();
        // The form's Bounds.
        set_window_pos(self.hwnd, 0, self.vx, self.vy, self.ov_w, self.ov_h, SWP_NOZORDER | SWP_NOACTIVATE);
    }

    // Windows pack inside the work area, so that a click at the bottom of a cell is not a click at the taskbar, which lies above everything.
    pub fn fit_pack_area(&mut self) {
        self.pack_l = 0;
        self.pack_t = 0;
        self.pack_r = self.ov_w;
        self.pack_b = self.ov_h;
        if let Some(wa) = work_area() {
            self.pack_l = 0.max(wa.l - self.vx);
            self.pack_t = 0.max(wa.t - self.vy);
            self.pack_r = self.ov_w.min(wa.r - self.vx);
            self.pack_b = self.ov_h.min(wa.b - self.vy);
        }
    }

    fn on_handle_created(&mut self) {
        // Fully opaque; only here so that WS_EX_LAYERED + WS_EX_TRANSPARENT makes the overlay click-through.
        set_layered_alpha(self.hwnd, 255);
        // SAFETY: the overlay is this thread's own.
        unsafe { WTSRegisterSessionNotification(hwnd(self.hwnd), 0) };
        let _ = std::fs::remove_file(QUIT_FILE);
        self.install_hooks();
        // SAFETY: as above.
        unsafe { wm::SetTimer(hwnd(self.hwnd), HEARTBEAT_TIMER, HEARTBEAT_MS as u32, None) };
        self.scan_due = true;
        self.kick();
    }

    fn on_dpi_changed(&mut self) {
        // The overlay keeps covering the screen in physical pixels: Windows' suggested rectangle is not taken.
        if self.screen_away() {
            return;
        }
        self.fit_to_screen();
        self.keep_scale();
        self.scale_watch_until = now() + SCALE_WATCH_MS;
        for key in self.cells.keys() {
            self.cells[key].thumb_dirty = true;
            if !self.cells[key].popup {
                self.read_caption(key);
            }
        }
        self.scan_due = true;
        self.kick();
    }

    fn on_session_change(&mut self, what: usize) {
        if what == WTS_SESSION_LOCK {
            self.session_locked = true;
        } else if what == WTS_SESSION_UNLOCK {
            self.session_locked = false;
        }
        self.check_desktop();
    }

    // The screen size changed: the overlay follows, and cells that no longer fit are placed again (the one time cells may jump).
    fn on_display_change(&mut self) {
        if self.screen_away() {
            return;
        }
        self.keep_sizes();
        self.fit_to_screen();
        self.keep_scale();
        self.scale_watch_until = now() + SCALE_WATCH_MS;
        self.place_again();
    }

    // The taskbar settles on a new screen after the change of mode, so the work area the windows were packed in just now was
    // the old screen's: a window that did not fit in it stayed an overflow cell over the others on a screen grown for it.
    fn on_work_area_change(&mut self) {
        if self.screen_away() {
            return;
        }
        self.keep_sizes();
        let (l, t, r, b) = (self.pack_l, self.pack_t, self.pack_r, self.pack_b);
        self.fit_pack_area();
        if l != self.pack_l || t != self.pack_t || r != self.pack_r || b != self.pack_b {
            self.place_again();
        }
    }

    pub fn place_again(&mut self) {
        let (ov_w, ov_h, pack_r, pack_b) = (self.ov_w, self.ov_h, self.pack_r, self.pack_b);
        for c in self.cells.values_mut() {
            // A larger screen may have room for an overflow cell, and a window cut to the old screen gets its whole size back.
            c.cell_w = (if c.src_w > 0 { c.src_w - c.in_l - c.in_r } else { c.cell_w }).min(ov_w);
            c.cell_h = (if c.src_h > 0 { c.src_h - c.in_t - c.in_b } else { c.cell_h }).min(ov_h);
            // Every window is placed again, in order, so the packing is the one the need was worked out for.
            if !c.popup {
                c.placed = false;
            }
            if c.placed && (c.x + c.cell_w > pack_r || c.y + c.cell_h > pack_b) {
                c.placed = false;
            }
            c.thumb_dirty = true;
        }
        self.scan_due = true;
        self.kick();
    }

    // ================================================================ Events
    fn install_hooks(&mut self) {
        // Narrow ranges only: one wide range would deliver every focus, state and value change in the system.
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let ranges = [
            (EV_FOREGROUND, EV_FOREGROUND),
            (EV_MOVESIZESTART, EV_MOVESIZEEND),
            (EV_MINIMIZESTART, EV_MINIMIZEEND),
            (EV_DESTROY, EV_HIDE),
            (EV_LOCATION, EV_NAME),
            (EV_CLOAKED, EV_UNCLOAKED),
        ];
        for (low, high) in ranges {
            // SAFETY: the procedure lives as long as the program.
            let hook =
                unsafe { SetWinEventHook(low, high, std::ptr::null_mut(), Some(on_win_event), 0, 0, flags) };
            if !hook.is_null() {
                self.hooks.push(hook as isize);
            }
        }
    }

    // Runs on the UI thread. Cheap on purpose: it only sets flags and arms the timer.
    fn on_win_event(&mut self, event: u32, h: Hwnd, object: i32, child: i32) {
        if self.shut_down || h == 0 {
            return;
        }
        // caret, cursor, children: the cursor alone fires LOCATIONCHANGE on every move
        if object != 0 || child != 0 {
            return;
        }
        match event {
            // The end of a move or size is when a window the user dragged away is put back.
            EV_LOCATION | EV_MOVESIZESTART | EV_MOVESIZEEND => {
                if let Some(c) = self.cells.get_mut(h) {
                    c.loc_dirty = true;
                    self.kick();
                }
            }
            EV_NAME => {
                if let Some(c) = self.cells.get_mut(h) {
                    // A title that changes every frame must not wake the pass every frame: wait out TitleMs.
                    c.name_dirty = true;
                    let since = now() - c.title_at;
                    self.arm_work(if since >= TITLE_MS { DEBOUNCE_MS } else { TITLE_MS - since });
                }
            }
            // foreground only changes the "focus" flag, found by the next pass
            EV_FOREGROUND => self.kick(),
            EV_DESTROY => {
                if self.cells.contains(h) {
                    self.scan_due = true;
                    self.kick();
                }
            }
            // show, hide, cloak, uncloak, minimize, restore
            _ => {
                if (event == EV_HIDE || event == EV_CLOAKED)
                    && self.cells.get(h).is_some_and(|c| c.popup && c.active)
                {
                    self.hide_pictures(h);
                }
                if get_ancestor(h, GA_PARENT) == desktop_window() {
                    self.scan_due = true;
                    self.kick();
                }
            }
        }
    }

    // Arm the work timer to fire in DebounceMs, unless it already fires sooner.
    pub fn kick(&mut self) {
        self.arm_work(DEBOUNCE_MS);
    }

    pub fn arm_work(&mut self, ms: i64) {
        if self.shut_down {
            return;
        }
        let ms = ms.clamp(1, i64::from(i32::MAX));
        let due = now() + ms;
        if self.work_enabled && self.work_due <= due {
            return;
        }
        self.work_due = due;
        self.work_enabled = true;
        // SAFETY: the overlay is this thread's own; setting the timer again replaces it.
        unsafe { wm::SetTimer(hwnd(self.hwnd), WORK_TIMER, ms as u32, None) };
    }

    fn stop_work(&mut self) {
        self.work_enabled = false;
        // SAFETY: as above.
        unsafe { wm::KillTimer(hwnd(self.hwnd), WORK_TIMER) };
    }

    fn on_work_tick(&mut self) {
        self.stop_work();
        self.work();
    }

    // Only a slow safety net. Hooks can miss windows of higher integrity and windows that change without an event.
    fn on_heartbeat(&mut self) {
        let now = now();
        if std::path::Path::new(QUIT_FILE).exists() {
            self.quitting = true;
        }
        if self.quitting {
            self.shutdown();
            post_message(self.hwnd, WM_CLOSE);
            return;
        }
        self.check_desktop();
        if now - self.last_top >= 1000 {
            self.last_top = now;
            self.raise_overlay();
        }
        if now - self.last_scan >= SCAN_MS {
            self.scan_due = true;
        }
        // lets dormant cells expire
        if self.cells.values().any(|c| !c.active) {
            self.scan_due = true;
        }
        if self.scan_due {
            self.kick();
        }
    }

    pub fn start_pending_timer(&mut self) {
        if self.pending_enabled {
            return;
        }
        self.pending_enabled = true;
        // SAFETY: the overlay is this thread's own.
        unsafe { wm::SetTimer(hwnd(self.hwnd), PENDING_TIMER, PENDING_STEP_MS, None) };
    }

    pub fn stop_pending_timer(&mut self) {
        self.pending_enabled = false;
        // SAFETY: as above.
        unsafe { wm::KillTimer(hwnd(self.hwnd), PENDING_TIMER) };
    }

    fn on_pending_tick(&mut self) {
        self.check_pending();
    }

    pub fn raise_overlay(&self) {
        // Menus and tips are topmost too; putting the overlay back on top keeps real windows out of the picture.
        set_window_pos(self.hwnd, -1, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }

    pub fn stop_timers_and_hooks(&mut self) {
        self.stop_work();
        // SAFETY: the overlay is this thread's own.
        unsafe { wm::KillTimer(hwnd(self.hwnd), HEARTBEAT_TIMER) };
        self.stop_pending_timer();
        for hook in self.hooks.drain(..) {
            // SAFETY: a hook this thread set.
            unsafe { UnhookWinEvent(hook as HWINEVENTHOOK) };
        }
        // SAFETY: as above.
        unsafe { WTSUnRegisterSessionNotification(hwnd(self.hwnd)) };
    }

    // ================================================================ The input desktop
    // While the secure desktop (UAC) or the lock screen has the input, no window of this session can be seen or moved.
    pub fn check_desktop(&mut self) {
        let mut kind = "normal";
        // SAFETY: the desktop is closed below; the name is read into a buffer of the size given.
        unsafe {
            let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
            if desktop.is_null() {
                kind = if self.session_locked { "locked" } else { "secure" };
            } else {
                let mut name = [0u16; 256];
                let mut needed = 0u32;
                if GetUserObjectInformationW(desktop, UOI_NAME, name.as_mut_ptr().cast(), 512, &mut needed)
                    != 0
                    && !from_wide(&name).eq_ignore_ascii_case("Default")
                {
                    kind = if self.session_locked { "locked" } else { "secure" };
                }
                CloseDesktop(desktop);
            }
        }
        // The lock screen itself (LockApp) runs on the user's own desktop, which stays the input desktop until a key is
        // pressed: the session's lock is what says it, not the desktop's name.
        if self.session_locked {
            kind = "locked";
        }
        if kind == self.desktop_kind {
            return;
        }
        self.desktop_kind = kind;
        if let Some(link) = self.current() {
            link.send(desktop_line(self.desktop_kind));
        }
        if kind == "normal" {
            self.scan_due = true;
            self.kick();
        }
    }
}

pub fn desktop_line(kind: &str) -> String {
    format!("{{\"t\":\"desktop\",\"kind\":\"{kind}\"}}")
}
