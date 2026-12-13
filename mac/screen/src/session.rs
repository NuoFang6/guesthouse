// SPDX-License-Identifier: GPL-2.0-or-later
//! Live screen viewer session: rmframes subscription, dual zero-blit/Metal presentation, and UI state.

use crate::agent_link::{AgentClient, AgentEvents, open_main_app_or_start};
use crate::chord::send_keys_for_kind;
use crate::cursor::GuestCursorGlyph;
use crate::ffi::{
    CFRelease, CFRetain, DispatchQueueT, GHScreenCallbacks, GHScreenUIPtr, IOSurfaceRef, RMF_HELLO_GPU_SYNC,
    RmfCursorCallbacks, RmfFrameMsg, RmfSubCallbacks, RmfSubPtr, cstr, dispatch_queue_create,
    dispatch_release, gh_screen_app_terminate, gh_screen_detect_surface_format,
    gh_screen_dispatch_after_secs, gh_screen_dispatch_main_async, gh_screen_prefs_bool, gh_screen_prefs_int,
    gh_screen_prefs_set_bool, gh_screen_prefs_string, gh_screen_presenter_clear,
    gh_screen_presenter_clear_slots, gh_screen_presenter_present_layer, gh_screen_presenter_present_metal,
    gh_screen_presenter_set_shared_event, gh_screen_ui_alert, gh_screen_ui_create, gh_screen_ui_destroy,
    gh_screen_ui_enter_fullscreen, gh_screen_ui_query_view_metrics, gh_screen_ui_set_empty,
    gh_screen_ui_set_pointer_note, gh_screen_ui_set_send_keys, gh_screen_ui_set_stats,
    gh_screen_ui_set_title_subtitle, gh_screen_ui_set_viewer_pill, gh_screen_ui_wake_display_link,
    mach_absolute_time, rmf_sub_close, rmf_sub_open_cursor, rmf_sub_release, take_libc_string,
};
use crate::input_bridge::{InputConn, InputState};
mod callbacks;
use crate::pipeline::{
    CommitLatencyStats, FrameSlotRing, FrameSlotToken, GpuSlotTracker, MetalPresentMailbox,
    PendingMetalFrame, PresentLatencyStats, PresentRoute, SurfaceFormat, Timebase, select_present_route,
};
use crate::resources::{self, ResourceMonitor};
use crate::sizing::{ScreenPrefs, WantedScreen};
use crate::status::{
    EmptyAction, MachineStatus, ShareStatus, drop_summary, empty_screen, subtitle, system_name,
};
use callbacks::*;
use guesthouse_core::store;
use libc::{c_char, c_double, c_int, c_void};
use std::collections::HashMap;
use std::ffi::CStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Default)]
struct MetalState {
    mailbox: MetalPresentMailbox,
    gpu_slots: GpuSlotTracker,
    active_generation: u32,
    stop: bool,
}

struct FrameState {
    slots: Vec<IOSurfaceRef>,
    generation: u32,
    format: SurfaceFormat,
    ring: FrameSlotRing,
    showing: bool,
    picture_size: Option<(i32, i32)>,
    shown_count: u64,
    stats_since: Instant,
    skipped_count: u64,
    received_count: u64,
    most_held: usize,
    commit_latency: CommitLatencyStats,
    present_latency: PresentLatencyStats,
    timebase: Timebase,
}

impl Drop for FrameState {
    fn drop(&mut self) {
        for s in self.slots.drain(..) {
            if !s.is_null() {
                unsafe { CFRelease(s) };
            }
        }
    }
}

/// How often a window without the frame event asks the agent for it again.
const SYNC_ASK_EVERY: Duration = Duration::from_secs(1);

pub struct ScreenSession {
    media: crate::media::MediaControls,
    machine: store::Machine,
    print_stats: bool,
    resources: Mutex<ResourceMonitor>,
    pid_file: Mutex<Option<PathBuf>>,
    ui: GHScreenUIPtr,
    frames_queue: DispatchQueueT,
    sub: Mutex<usize>,
    frames: Mutex<FrameState>,
    metal: Arc<(Mutex<MetalState>, Condvar)>,
    ticker_stop: Arc<(Mutex<bool>, Condvar)>,
    present_thread: Mutex<Option<thread::JoinHandle<()>>>,
    ticker_thread: Mutex<Option<thread::JoinHandle<()>>>,
    input: Mutex<InputState>,
    agent: Arc<AgentClient>,
    status: Mutex<MachineStatus>,
    share: Mutex<ShareStatus>,
    refused_reason: Mutex<Option<String>>,
    settled: Mutex<Option<(f64, f64, i32, f64)>>,
    size_not_taken: AtomicBool,
    was_alive: AtomicBool,
    did_auto_fullscreen: AtomicBool,
    secs_no_pic: Mutex<u64>,
    stopping: AtomicBool,
    /// The agent gave this window the graphics process's frame event.
    pub(crate) has_sync_event: AtomicBool,
    /// When the window last asked the agent for it.
    sync_asked: Mutex<Option<Instant>>,
}

unsafe impl Send for ScreenSession {}
unsafe impl Sync for ScreenSession {}

impl ScreenSession {
    pub fn start(machine: store::Machine, pid_file: Option<PathBuf>, print_stats: bool) -> Arc<Self> {
        let frames_queue =
            unsafe { dispatch_queue_create(cstr("com.ruxn.guesthouse.frames").as_ptr(), std::ptr::null()) };
        let initial_sub = subtitle(MachineStatus::off().title(), None, false);
        let input_conn = machine.qmp.as_deref().map(|p| InputConn::open(PathBuf::from(p)));

        let session = Arc::new_cyclic(|weak| {
            let ui_cb = GHScreenCallbacks {
                ctx: Box::into_raw(Box::new(weak.clone())) as *mut c_void,
                on_mouse_move: Some(cb_mouse_move),
                on_mouse_button: Some(cb_mouse_button),
                on_mouse_motion: Some(cb_mouse_motion),
                on_scroll: Some(cb_scroll),
                on_key: Some(cb_key),
                on_flags_changed: Some(cb_flags_changed),
                on_key_equivalent: Some(cb_key_equivalent),
                on_capture_keyboard: Some(cb_capture_keyboard),
                on_release_keyboard: Some(cb_release_keyboard),
                on_toggle_pointer: Some(cb_toggle_pointer),
                on_pointer_inside: Some(cb_pointer_inside),
                on_live_resize: Some(cb_live_resize),
                on_window_key_changed: Some(cb_window_key_changed),
                on_size_settled: Some(cb_size_settled),
                on_drop_files: Some(cb_drop_files),
                on_release_leaving: Some(cb_release_leaving),
                on_send_keys_index: Some(cb_send_keys_index),
                on_shut_down: Some(cb_shut_down),
                on_resources_visible: Some(cb_resources_visible),
                on_toggle_stats: Some(cb_toggle_stats),
                on_start_machine: Some(cb_start_machine),
                on_report_problem: Some(cb_report_problem),
                on_open_preferences: None,
                on_capture_device: Some(cb_capture_device),
                on_volume_panel: Some(cb_volume_panel),
                on_output_gain: Some(cb_output_gain),
                on_output_retry: Some(cb_output_retry),
                on_will_terminate: Some(cb_will_terminate),
            };
            let suite = ScreenPrefs::shared_suite().map(cstr);
            let ui = unsafe {
                gh_screen_ui_create(
                    cstr(&machine.name).as_ptr(),
                    cstr(&initial_sub).as_ptr(),
                    suite.as_ref().map_or(std::ptr::null(), |name| name.as_ptr()),
                    ui_cb,
                )
            };
            let sk_titles: String = send_keys_for_kind(&machine.kind)
                .into_iter()
                .map(|i| format!("{}  {}", i.title, i.symbols))
                .collect::<Vec<_>>()
                .join("\n");
            unsafe { gh_screen_ui_set_send_keys(ui, cstr(&sk_titles).as_ptr()) };

            let events: Arc<dyn AgentEvents> = Arc::new(SessionAgentEvents { weak: weak.clone() });
            let agent = AgentClient::new(events);

            Self {
                print_stats,
                resources: Mutex::new(ResourceMonitor::new(&machine)),
                pid_file: Mutex::new(pid_file),
                ui,
                frames_queue,
                sub: Mutex::new(0),
                frames: Mutex::new(FrameState {
                    slots: Vec::new(),
                    generation: 0,
                    format: SurfaceFormat::SdrBgra8,
                    ring: FrameSlotRing::default(),
                    showing: false,
                    picture_size: None,
                    shown_count: 0,
                    stats_since: Instant::now(),
                    skipped_count: 0,
                    received_count: 0,
                    most_held: 0,
                    commit_latency: CommitLatencyStats::default(),
                    present_latency: PresentLatencyStats::default(),
                    timebase: Timebase::host(),
                }),
                metal: Arc::new((Mutex::new(MetalState::default()), Condvar::new())),
                ticker_stop: Arc::new((Mutex::new(false), Condvar::new())),
                present_thread: Mutex::new(None),
                ticker_thread: Mutex::new(None),
                input: Mutex::new(InputState {
                    conn: input_conn,
                    clipboard: None,
                    pasteboard_seen: None,
                    captured: false,
                    pointer_taken: false,
                    pointer_inside: false,
                    live_resizing: false,
                    key_window: true,
                    cursor_glyph: None,
                    cursor_shown: true,
                    release_chord: Default::default(),
                    last_pointer_xy: (-1.0, -1.0),
                    machine_kind: machine.kind.clone(),
                    machine_name: machine.name.clone(),
                    system_name: system_name(&machine.kind).to_string(),
                    note_seq: 0,
                }),
                media: crate::media::MediaControls::new(&machine.id, ui),
                machine,
                agent,
                status: Mutex::new(MachineStatus::off()),
                share: Mutex::new(ShareStatus::default()),
                refused_reason: Mutex::new(None),
                settled: Mutex::new(None),
                size_not_taken: AtomicBool::new(false),
                was_alive: AtomicBool::new(false),
                did_auto_fullscreen: AtomicBool::new(false),
                secs_no_pic: Mutex::new(0),
                stopping: AtomicBool::new(false),
                has_sync_event: AtomicBool::new(false),
                sync_asked: Mutex::new(None),
            }
        });

        session.start_present_thread();
        session.attach_frames();
        session.start_ticker();
        session.refresh_ui();
        session
    }

    fn start_present_thread(self: &Arc<Self>) {
        let me = Arc::clone(self);
        if let Ok(handle) =
            thread::Builder::new().name("guesthouse-screen-present".into()).spawn(move || me.present_loop())
        {
            *self.present_thread.lock().unwrap() = Some(handle);
        }
    }

    fn present_loop(self: &Arc<Self>) {
        let (lock, cv) = &*self.metal;
        loop {
            let step = {
                let mut m = lock.lock().unwrap();
                loop {
                    if m.stop || self.stopping.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(frame) = m.mailbox.take_next() {
                        if frame.token.generation != m.active_generation {
                            continue;
                        }
                        m.gpu_slots.begin_presenting(frame.token);
                        m.gpu_slots.add_gpu_read(frame.token);
                        break frame;
                    }
                    m = cv.wait(m).unwrap();
                }
            };
            let ctx = Arc::into_raw(Arc::clone(self)) as *mut c_void;
            let ok = unsafe {
                gh_screen_presenter_present_metal(
                    self.ui,
                    step.token.generation,
                    step.token.slot,
                    step.signal_value,
                    step.host_time,
                    Some(cb_metal_completed),
                    Some(cb_metal_presented),
                    ctx,
                )
            };
            if !ok {
                let rel = lock.lock().unwrap().gpu_slots.finish_gpu_read(step.token);
                if let Some(r) = rel {
                    self.release_slot(r.generation, r.slot);
                }
                unsafe { drop(Arc::from_raw(ctx as *const ScreenSession)) };
            }
            let rels = {
                let mut m = lock.lock().unwrap();
                m.gpu_slots.finish_presenting(step.token, ok)
            };
            for r in rels {
                self.release_slot(r.generation, r.slot);
            }
            let mut f = self.frames.lock().unwrap();
            let tb = f.timebase;
            if ok {
                f.commit_latency.record(step.host_time, unsafe { mach_absolute_time() }, tb);
                f.shown_count += 1;
            } else {
                f.skipped_count += 1;
            }
        }
    }

    fn attach_frames(self: &Arc<Self>) {
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        let Some(service) = self.machine.frames.as_deref() else {
            return;
        };
        self.close_sub();
        let ctx = Arc::as_ptr(self) as *mut c_void;
        let sub_cb = RmfSubCallbacks {
            ctx,
            on_slots: Some(cb_on_slots),
            on_frame: Some(cb_on_frame),
            on_gone: Some(cb_on_gone),
            on_refused: Some(cb_on_refused),
        };
        let cur_cb = RmfCursorCallbacks {
            ctx,
            on_cursor_glyph: Some(cb_on_cursor_glyph),
            on_cursor_state: Some(cb_on_cursor_state),
        };
        let mut err = [0 as c_char; 256];
        let sub = unsafe {
            rmf_sub_open_cursor(
                cstr(service).as_ptr(),
                self.frames_queue,
                sub_cb,
                cur_cb,
                RMF_HELLO_GPU_SYNC,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if sub.is_null() {
            let me = Arc::into_raw(Arc::clone(self)) as *mut c_void;
            unsafe { gh_screen_dispatch_after_secs(1.0, Some(cb_retry_attach), me) };
            return;
        }
        *self.sub.lock().unwrap() = sub as usize;
        self.ask_sync_event();
    }

    /// Asks the agent for the frame event. Frames come with sync values only while the graphics
    /// process has registered it, and the agent may have had none when the window opened, so a
    /// window without it asks again when such frames come, at most once a second.
    pub(crate) fn ask_sync_event_if_missing(&self) {
        if self.has_sync_event.load(Ordering::Acquire) {
            return;
        }
        {
            let mut asked = self.sync_asked.lock().unwrap();
            if asked.is_some_and(|at| at.elapsed() < SYNC_ASK_EVERY) {
                return;
            }
            *asked = Some(Instant::now());
        }
        self.ask_sync_event();
    }

    fn ask_sync_event(&self) {
        let Some(service) = self.machine.frames.as_deref() else {
            return;
        };
        *self.sync_asked.lock().unwrap() = Some(Instant::now());
        let me = self as *const ScreenSession;
        // SAFETY: a session lives in an `Arc` from `start` on; the count taken here is the one
        // `cb_sync_event_fetched` gives back.
        unsafe { Arc::increment_strong_count(me) };
        self.agent.fetch_frame_sync_event(service, cb_sync_event_fetched, me as *mut c_void);
    }

    fn close_sub(&self) {
        let addr = std::mem::replace(&mut *self.sub.lock().unwrap(), 0);
        if addr != 0 {
            unsafe { rmf_sub_close(addr as RmfSubPtr) };
        }
    }

    fn release_slot(&self, generation: u32, slot: u32) {
        let addr = *self.sub.lock().unwrap();
        if addr != 0 {
            unsafe { rmf_sub_release(addr as RmfSubPtr, generation, slot) };
        }
    }

    fn start_ticker(self: &Arc<Self>) {
        let me = Arc::clone(self);
        if let Ok(handle) = thread::Builder::new().name("guesthouse-screen-ticker".into()).spawn(move || {
            let mut tick = 0u64;
            let (stop_lock, stop_cv) = &*me.ticker_stop;
            while !me.stopping.load(Ordering::Acquire) {
                if !me.agent.is_connected() {
                    me.agent.connect_once();
                }
                if me.stopping.load(Ordering::Acquire) {
                    break;
                }
                {
                    let mut inp = me.input.lock().unwrap();
                    inp.sync_clipboard(me.ui, &me.machine.folder, me.machine.clipboard.as_deref());
                    if inp.pointer_taken && !inp.conn.as_ref().is_some_and(|c| c.link.has_mouse()) {
                        inp.give_pointer_back(me.ui);
                    }
                }
                me.media.update_captures(me.ui);
                if tick.is_multiple_of(2) && !me.stopping.load(Ordering::Acquire) {
                    let fps = me.on_second_tick();
                    resources::refresh(&me.resources, me.ui, fps);
                }
                tick += 1;
                let guard = stop_lock.lock().unwrap();
                if *guard {
                    break;
                }
                let _ = stop_cv.wait_timeout(guard, Duration::from_millis(500));
            }
        }) {
            *self.ticker_thread.lock().unwrap() = Some(handle);
        }
    }

    fn on_second_tick(&self) -> c_int {
        let (line, stats_text, show_stats, empty_due, fps) = {
            let mut f = self.frames.lock().unwrap();
            let held_metal = self.metal.0.lock().unwrap().gpu_slots.held_count();
            let held_now = f.ring.held_count() + held_metal;
            let stats = (f.shown_count, f.skipped_count, f.received_count, f.most_held.max(held_now));
            let latency = f.commit_latency.take_summary();
            let present = f.present_latency.take_summary();
            let size = f.picture_size;
            let showing = f.showing;
            f.shown_count = 0;
            f.skipped_count = 0;
            f.received_count = 0;
            f.most_held = held_now;

            let line = if self.print_stats {
                let sz = size.map_or_else(|| "none".to_string(), |(w, h)| format!("{w}x{h}"));
                let st = if showing { "showing" } else { "waiting" };
                let l_str = latency.map_or_else(String::new, |s| format!(" {s}"));
                let p_str = present.map_or_else(String::new, |s| format!(" {s}"));
                Some(format!(
                    "screen {}: size {} received {} shown {} skipped {} most held {} state {}{}{}",
                    self.machine.name, sz, stats.2, stats.0, stats.1, stats.3, st, l_str, p_str
                ))
            } else {
                None
            };
            let mut st_txt = format!("{} frames a second", stats.0);
            if stats.1 > 0 {
                st_txt.push_str(&format!("\n{} skipped a second", stats.1));
            }
            if let Some((w, h)) = size {
                st_txt.push_str(&format!("\n{w} × {h}"));
            } else {
                st_txt.push_str("\nNo picture");
            }
            let suite = ScreenPrefs::shared_suite().map(cstr);
            let sp = suite.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
            let show_stats =
                unsafe { gh_screen_prefs_bool(sp, cstr(ScreenPrefs::SHOW_STATISTICS_KEY).as_ptr(), false) };
            let mut secs = self.secs_no_pic.lock().unwrap();
            if showing {
                *secs = 0;
            } else {
                *secs += 1;
            }
            let now = Instant::now();
            let elapsed = now.duration_since(f.stats_since).as_secs_f64();
            f.stats_since = now;
            let fps = if showing && elapsed > 0.0 { (stats.0 as f64 / elapsed).round() as c_int } else { -1 };
            (line, st_txt, show_stats, !showing, fps)
        };
        if let Some(l) = line {
            println!("{l}");
        }
        unsafe { gh_screen_ui_set_stats(self.ui, show_stats, cstr(&stats_text).as_ptr()) };
        if empty_due {
            self.refresh_ui();
        }
        fps
    }

    fn refresh_ui(&self) {
        let st = self.status.lock().unwrap().clone();
        let sh = self.share.lock().unwrap().clone();
        let refused = self.refused_reason.lock().unwrap().clone();
        let showing = self.frames.lock().unwrap().showing;
        let secs = *self.secs_no_pic.lock().unwrap();
        let settled = *self.settled.lock().unwrap();
        let not_taken = self.size_not_taken.load(Ordering::Relaxed);

        let sub = subtitle(st.title(), settled.map(|(w, h, _, _)| (w as i32, h as i32)), not_taken);
        unsafe {
            gh_screen_ui_set_title_subtitle(self.ui, cstr(&self.machine.name).as_ptr(), cstr(&sub).as_ptr())
        };

        let emp = empty_screen(&self.machine.name, &st, refused.as_deref(), secs);
        let act = match emp.action {
            Some(EmptyAction::Start) => 1,
            Some(EmptyAction::ReportProblem) => 2,
            None => 0,
        };
        let enabled = match emp.action {
            Some(EmptyAction::Start) => {
                self.machine.startable && self.agent.is_connected() && st.state == "off"
            }
            Some(EmptyAction::ReportProblem) => true,
            None => false,
        };
        unsafe { gh_screen_ui_set_empty(self.ui, !showing, cstr(&emp.message).as_ptr(), act, enabled) };

        if sh.state == "listening"
            && let Some(viewer) = sh.viewer.as_deref()
        {
            let msg = format!("{viewer} is viewing");
            unsafe { gh_screen_ui_set_viewer_pill(self.ui, cstr(&msg).as_ptr()) };
        } else {
            unsafe { gh_screen_ui_set_viewer_pill(self.ui, std::ptr::null()) };
        }
        self.input.lock().unwrap().sync_toolbar(self.ui, st.state == "running", self.machine.sound);
    }

    fn send_wanted_screen(self: &Arc<Self>, wanted: WantedScreen) {
        let id = self.machine.id.clone();
        let me = Arc::clone(self);
        thread::spawn(move || {
            let core_w = guesthouse_core::screen_size::Wanted {
                width_px: wanted.pixels_width as u32,
                height_px: wanted.pixels_height as u32,
                scaling_percent: wanted.scaling_percent as u32,
                refresh_hz: guesthouse_core::screen_size::clamp_refresh_hz(wanted.refresh_hz as u32),
            };
            let _ = guesthouse_core::screen_size::record(&id, core_w);
            // Sent, and once taken kept as the size the machine starts in next time.
            let not_taken = match store::default_folder().and_then(|m| store::find(&m, &id).ok()) {
                Some(m) => guesthouse_core::screen_size::tell(&m, core_w).is_err(),
                None => false,
            };
            me.size_not_taken.store(not_taken, Ordering::Relaxed);
            let ctx = Arc::into_raw(Arc::clone(&me)) as *mut c_void;
            unsafe { gh_screen_dispatch_main_async(Some(cb_refresh_ui), ctx) };
        });
    }

    fn shutdown(&self) {
        if self.stopping.swap(true, Ordering::AcqRel) {
            return;
        }
        self.resources.lock().unwrap().stop();
        {
            let mut s = self.ticker_stop.0.lock().unwrap();
            *s = true;
            self.ticker_stop.1.notify_all();
        }
        {
            let mut m = self.metal.0.lock().unwrap();
            m.stop = true;
            let _ = m.mailbox.clear_pending();
            let rel = m.gpu_slots.drain_all();
            drop(m);
            for r in rel {
                self.release_slot(r.generation, r.slot);
            }
            self.metal.1.notify_all();
        }
        if let Some(h) = self.present_thread.lock().unwrap().take() {
            let _ = h.join();
        }
        if let Some(h) = self.ticker_thread.lock().unwrap().take() {
            let _ = h.join();
        }
        self.media.shutdown();
        let ring_rels = self.frames.lock().unwrap().ring.drain_all();
        for r in ring_rels {
            self.release_slot(r.generation, r.slot);
        }
        self.close_sub();
        self.agent.close();
        self.input.lock().unwrap().handle_release(self.ui, false);
        if let Some(path) = self.pid_file.lock().unwrap().take() {
            let _ = std::fs::remove_file(path);
        }
        unsafe { dispatch_release(self.frames_queue) };
    }
}

struct SessionAgentEvents {
    weak: std::sync::Weak<ScreenSession>,
}

impl AgentEvents for SessionAgentEvents {
    fn on_list_applied(
        &self,
        statuses: HashMap<String, MachineStatus>,
        shares: HashMap<String, ShareStatus>,
    ) {
        let Some(s) = self.weak.upgrade() else { return };
        let st = statuses.get(&s.machine.id).cloned().unwrap_or_else(MachineStatus::off);
        if st.is_alive() {
            s.was_alive.store(true, Ordering::Relaxed);
        }
        *s.status.lock().unwrap() = st;
        *s.share.lock().unwrap() = shares.get(&s.machine.id).cloned().unwrap_or_default();
        s.refresh_ui();
    }

    fn on_state_changed(&self, machine: String, status: MachineStatus) {
        let Some(s) = self.weak.upgrade() else { return };
        if machine != s.machine.id {
            return;
        }
        if status.is_alive() {
            s.was_alive.store(true, Ordering::Relaxed);
        } else if s.was_alive.load(Ordering::Relaxed) {
            unsafe { gh_screen_app_terminate() };
        }
        *s.status.lock().unwrap() = status;
        s.refresh_ui();
    }

    fn on_share_changed(&self, machine: String, share: ShareStatus) {
        let Some(s) = self.weak.upgrade() else { return };
        if machine != s.machine.id {
            return;
        }
        *s.share.lock().unwrap() = share;
        s.refresh_ui();
    }

    fn on_disconnected(&self) {
        if let Some(s) = self.weak.upgrade() {
            s.refresh_ui();
        }
    }
}
