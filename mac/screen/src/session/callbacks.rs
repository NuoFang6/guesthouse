// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! C callbacks bridging Cocoa/AppKit events and rmframes reader events to `ScreenSession`.

use super::*;
use crate::ffi::gh_screen_presenter_update_slots;
use std::sync::Weak;

pub(super) unsafe fn weak_session(ctx: *mut c_void) -> Option<Arc<ScreenSession>> {
    if ctx.is_null() {
        return None;
    }
    let w = unsafe { &*(ctx as *const Weak<ScreenSession>) };
    w.upgrade()
}

unsafe fn ref_session<'a>(ctx: *mut c_void) -> Option<&'a ScreenSession> {
    if ctx.is_null() {
        return None;
    }
    Some(unsafe { &*(ctx as *const ScreenSession) })
}

pub unsafe extern "C" fn cb_refresh_ui(ctx: *mut c_void) {
    if !ctx.is_null() {
        let s = unsafe { Arc::from_raw(ctx as *const ScreenSession) };
        s.refresh_ui();
    }
}

pub unsafe extern "C" fn cb_retry_attach(ctx: *mut c_void) {
    if !ctx.is_null() {
        let s = unsafe { Arc::from_raw(ctx as *const ScreenSession) };
        s.attach_frames();
    }
}

pub unsafe extern "C" fn cb_open_frames(ctx: *mut c_void) {
    let s = unsafe { Arc::from_raw(ctx as *const ScreenSession) };
    s.open_frames();
}

pub unsafe extern "C" fn cb_sync_event_fetched(ctx: *mut c_void, handle: *mut c_void) {
    let mut request = unsafe { Box::from_raw(ctx as *mut SyncRequest) };
    if handle.is_null() {
        return;
    }
    request.handle = handle;
    let queue = request.session.frames_queue;
    unsafe { crate::ffi::dispatch_async_f(queue, Box::into_raw(request).cast(), cb_import_event) };
}

unsafe extern "C" fn cb_import_event(ctx: *mut c_void) {
    let SyncRequest { session: s, connection, mut handle } =
        *unsafe { Box::from_raw(ctx as *mut SyncRequest) };
    if !s.stopping.load(Ordering::Acquire) {
        s.frames.lock().unwrap().sync.import(connection, || {
            // The shim consumes the retained handle even on a failed import.
            unsafe { gh_screen_presenter_set_shared_event(s.ui, std::mem::take(&mut handle)) }
        });
        s.finish_upgrade();
    }
    if !handle.is_null() {
        unsafe { CFRelease(handle) };
    }
}

pub unsafe extern "C" fn cb_metal_completed(ctx: *mut c_void, generation: u32, slot: u32) {
    if ctx.is_null() {
        return;
    }
    let s = unsafe { Arc::from_raw(ctx as *const ScreenSession) };
    let mut m = s.metal.0.lock().unwrap();
    let rel = m.gpu_slots.finish_gpu_read_at(generation, slot);
    if let Some(r) = rel {
        s.release_slot(r.generation, r.slot);
    }
}

pub unsafe extern "C" fn cb_metal_presented(
    ctx: *mut c_void,
    host_time: u64,
    stream: u64,
    sequence: u64,
    presented_secs: c_double,
) {
    let Some(s) = (unsafe { ref_session(ctx) }) else {
        return;
    };
    let mut f = s.frames.lock().unwrap();
    let tb = f.timebase;
    f.present_latency.record(host_time, presented_secs, tb);
    if s.intervals.is_some() {
        f.presentations.record(stream, sequence, presented_secs);
    }
}

pub unsafe extern "C" fn cb_on_slots(
    ctx: *mut c_void,
    generation: u32,
    width: u32,
    height: u32,
    count: u32,
    surfaces: *const IOSurfaceRef,
) {
    let Some(s) = (unsafe { ref_session(ctx) }) else {
        return;
    };
    if s.stopping.load(Ordering::Acquire) {
        return;
    }
    let slice = if count > 0 && !surfaces.is_null() {
        unsafe { std::slice::from_raw_parts(surfaces, count as usize) }
    } else {
        &[]
    };
    // The second hello looks the service up again. Its first SLOTS must
    // still name the same pool. If a replacement publisher (or a resize)
    // raced us, start plain and fetch again before accepting any signal.
    {
        let mut f = s.frames.lock().unwrap();
        if std::mem::take(&mut f.verify_slots) {
            let surface_id =
                |p: IOSurfaceRef| if p.is_null() { 0 } else { unsafe { crate::ffi::IOSurfaceGetID(p) } };
            let old = f.slots.first().copied().map(surface_id);
            if old.is_none() || old == Some(0) || old != slice.first().copied().map(surface_id) {
                drop(f);
                unsafe { cb_on_gone(ctx) };
                return;
            }
        }
    }
    let fmt_int =
        unsafe { gh_screen_presenter_update_slots(s.ui, generation, width, height, count, surfaces) };
    let fmt = match fmt_int {
        1 => SurfaceFormat::HdrPq10,
        2 => SurfaceFormat::HdrExtendedLinear16F,
        _ => SurfaceFormat::SdrBgra8,
    };

    {
        let mut m = s.metal.0.lock().unwrap();
        m.active_generation = generation;
        let _ = m.mailbox.clear_pending();
        m.gpu_slots.reset_for_new_generation();
    }

    let mut f = s.frames.lock().unwrap();
    for old in f.slots.drain(..) {
        if !old.is_null() {
            unsafe { CFRelease(old) };
        }
    }
    for &surf in slice {
        if !surf.is_null() {
            unsafe { CFRetain(surf) };
        }
        f.slots.push(surf);
    }
    // A second hello for GPU sync can replay the same pool's newest frame.
    if f.generation != generation {
        f.presentations.restart();
    }
    f.generation = generation;
    f.format = fmt;
    f.ring.reset_for_new_generation();
    *s.refused_reason.lock().unwrap() = None;
}

pub unsafe extern "C" fn cb_on_frame(ctx: *mut c_void, frame_ptr: *const RmfFrameMsg) {
    let Some(s) = (unsafe { ref_session(ctx) }) else {
        return;
    };
    if frame_ptr.is_null() || s.stopping.load(Ordering::Acquire) || *s.sub.lock().unwrap() == 0 {
        return;
    }
    let frame = unsafe { *frame_ptr };
    let mut extra_releases = Vec::new();
    let mut first_showing = false;

    {
        let mut f = s.frames.lock().unwrap();
        if frame.generation != f.generation || (frame.slot as usize) >= f.slots.len() {
            drop(f);
            s.release_slot(frame.generation, frame.slot);
            return;
        }
        f.received_count += 1;
        let token = FrameSlotToken {
            generation: frame.generation,
            slot: frame.slot,
            width: frame.width as i32,
            height: frame.height as i32,
        };
        let fmt = f.format;
        if f.sync.upgrading {
            f.skipped_count += 1;
            drop(f);
            s.release_slot(frame.generation, frame.slot);
            return;
        }
        // A sync reader can still receive a completed frame (the initial
        // replay, for example). Keep it on the pass across that transition.
        let route = if f.sync.imported || s.use_metal.load(Ordering::Acquire) {
            PresentRoute::MetalLayer
        } else {
            select_present_route_for_mode(
                frame.signal_value,
                fmt,
                s.fullscreen.load(Ordering::Acquire),
                s.route_override,
            )
        };

        if route == PresentRoute::MetalLayer {
            s.detach_layer(&mut f);
            let (superseded, start_drain, m_held) = {
                let mut m = s.metal.0.lock().unwrap();
                let (sup, drain) = m.mailbox.enqueue(PendingMetalFrame {
                    token,
                    host_time: frame.host_time,
                    signal_value: frame.signal_value,
                    stream: f.presentations.stream(),
                    sequence: frame.sequence,
                });
                let h = m.gpu_slots.held_count() + usize::from(m.mailbox.has_pending());
                (sup, drain, h)
            };
            if let Some(sup) = superseded {
                extra_releases.push(sup);
                f.skipped_count += 1;
            }
            if !f.showing {
                f.showing = true;
                first_showing = true;
            }
            f.picture_size = Some((token.width, token.height));
            s.fast_input.set_picture_size(f.picture_size);
            let held = m_held + f.ring.held_count();
            f.most_held = f.most_held.max(held);
            drop(f);
            if start_drain {
                s.metal.1.notify_one();
            }
        } else {
            // A frame the Metal route kept while covered is older than this one.
            extra_releases.extend(s.metal.0.lock().unwrap().mailbox.clear_pending());
            // While occluded, leave the current contents alone. Keep only the
            // latest completed replacement, including on an idle desktop.
            let outcome = f.ring.arrived(token, s.visible.load(Ordering::Acquire));
            extra_releases.extend(outcome.release);
            if let Some(present) = outcome.present {
                first_showing = show_layer(s, &mut f, present);
                let tb = f.timebase;
                f.commit_latency.record(frame.host_time, unsafe { mach_absolute_time() }, tb);
            } else if outcome.skipped {
                f.skipped_count += 1;
            }
            let held = f.ring.held_count() + s.metal.0.lock().unwrap().gpu_slots.held_count();
            f.most_held = f.most_held.max(held);
            f.ring.retire(false, Instant::now());
            s.reap_layer(&mut f);
        }
    }

    for r in extra_releases {
        s.release_slot(r.generation, r.slot);
    }
    if first_showing {
        on_became_showing(s);
    }
}

fn show_layer(s: &ScreenSession, f: &mut FrameState, present: FrameSlotToken) -> bool {
    let surf = f.slots[present.slot as usize];
    let surf_fmt = unsafe { gh_screen_detect_surface_format(surf) };
    unsafe { gh_screen_presenter_present_layer(s.ui, surf, surf_fmt) };
    f.shown_count += 1;
    f.picture_size = Some((present.width, present.height));
    s.fast_input.set_picture_size(f.picture_size);
    !std::mem::replace(&mut f.showing, true)
}

pub unsafe extern "C" fn cb_visible(ctx: *mut c_void, visible: bool) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    s.visible.store(visible, Ordering::Release);
    if !visible {
        s.metal.0.lock().unwrap().was_covered = true;
    }
    if visible && !s.stopping.load(Ordering::Acquire) {
        unsafe {
            crate::ffi::dispatch_async_f(s.frames_queue, Arc::into_raw(s).cast_mut().cast(), cb_resume)
        };
    }
}

unsafe extern "C" fn cb_resume(ctx: *mut c_void) {
    let s = unsafe { Arc::from_raw(ctx as *const ScreenSession) };
    if s.stopping.load(Ordering::Acquire) || !s.visible.load(Ordering::Acquire) {
        return;
    }
    let mut f = s.frames.lock().unwrap();
    let (next, released) = f.ring.refresh();
    debug_assert!(released.is_empty()); // retire() always took the previous contents
    {
        // Wake the Metal thread, which slept while covered. It must not draw over a layer's picture.
        let mut m = s.metal.0.lock().unwrap();
        m.uncover(f.ring.shown.is_none());
        s.metal.1.notify_one();
    }
    let Some(next) = next else { return };
    let first = show_layer(&s, &mut f, next);
    f.ring.retire(false, Instant::now());
    s.reap_layer(&mut f);
    drop(f);
    if first {
        on_became_showing(&s);
    }
}

fn on_became_showing(s: &ScreenSession) {
    if s.apps.load(Ordering::Acquire) {
        return;
    }
    *s.last_wanted.lock().unwrap() = None;
    s.refresh_ui();
    let (mut w, mut h, mut hz, mut scale) = (0.0, 0.0, 60, 2.0);
    unsafe { gh_screen_ui_query_view_metrics(s.ui, &mut w, &mut h, &mut hz, &mut scale) };
    send_settled_or_fixed(s, w, h, hz, scale);

    let suite = ScreenPrefs::shared_suite().map(cstr);
    let sp = suite.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let opens_fs = unsafe {
        gh_screen_prefs_bool(sp, cstr(&ScreenPrefs::opens_fullscreen_key(&s.machine.id)).as_ptr(), false)
    };
    if opens_fs && !s.did_auto_fullscreen.swap(true, Ordering::Relaxed) {
        let mon = unsafe {
            take_libc_string(gh_screen_prefs_string(
                sp,
                cstr(ScreenPrefs::FULLSCREEN_MONITOR_KEY).as_ptr(),
                cstr("").as_ptr(),
            ))
        }
        .unwrap_or_default();
        unsafe { gh_screen_ui_enter_fullscreen(s.ui, cstr(&mon).as_ptr()) };
    }
}

pub(super) fn should_send_wanted_screen(
    last: &mut Option<WantedScreen>,
    wanted: &WantedScreen,
    size_not_taken: bool,
) -> bool {
    if !size_not_taken && last.as_ref() == Some(wanted) {
        return false;
    }
    *last = Some(wanted.clone());
    true
}

pub(super) fn record_wanted_result(s: &ScreenSession, wanted: &WantedScreen, not_taken: bool) {
    let mut last = s.last_wanted.lock().unwrap();
    if apply_wanted_result(&mut last, wanted, not_taken) {
        s.size_not_taken.store(not_taken, Ordering::Release);
    }
}

fn apply_wanted_result(last: &mut Option<WantedScreen>, w: &WantedScreen, fail: bool) -> bool {
    if last.as_ref() != Some(w) {
        return false;
    }
    if fail {
        *last = None;
    }
    true
}

fn send_settled_or_fixed(s: &ScreenSession, w: f64, h: f64, hz: i32, scale: f64) {
    if s.apps.load(Ordering::Acquire) {
        return;
    }
    if w > 0.0 && h > 0.0 {
        *s.settled.lock().unwrap() = Some((w, h, hz, scale));
    }
    let suite = ScreenPrefs::shared_suite().map(cstr);
    let sp = suite.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let follows =
        unsafe { gh_screen_prefs_bool(sp, cstr(&ScreenPrefs::follows_key(&s.machine.id)).as_ptr(), true) };
    let sharp =
        unsafe { gh_screen_prefs_bool(sp, cstr(&ScreenPrefs::sharp_key(&s.machine.id)).as_ptr(), true) };
    let retina = scale >= 2.0;

    let wanted = if follows && w > 0.0 && h > 0.0 {
        Some(WantedScreen::wanted(w, h, sharp && retina, hz))
    } else if !follows {
        let res = unsafe {
            take_libc_string(gh_screen_prefs_string(
                sp,
                cstr(&ScreenPrefs::fixed_resolution_key(&s.machine.id)).as_ptr(),
                cstr(WantedScreen::DEFAULT_RESOLUTION).as_ptr(),
            ))
        }
        .unwrap_or_else(|| WantedScreen::DEFAULT_RESOLUTION.to_string());
        let fixed_hz = unsafe {
            gh_screen_prefs_int(
                sp,
                cstr(&ScreenPrefs::fixed_refresh_hz_key(&s.machine.id)).as_ptr(),
                WantedScreen::DEFAULT_REFRESH_HZ,
            )
        };
        WantedScreen::fixed(&res, fixed_hz, sharp && retina)
    } else {
        None
    };

    if let Some(wanted) = wanted {
        let mut last = s.last_wanted.lock().unwrap();
        if !should_send_wanted_screen(&mut last, &wanted, s.size_not_taken.load(Ordering::Acquire)) {
            return;
        }
        drop(last);
        let arc_s = unsafe { Arc::from_raw(s as *const ScreenSession) };
        let cloned = Arc::clone(&arc_s);
        std::mem::forget(arc_s);
        cloned.send_wanted_screen(wanted);
    }
}

fn clear_to_waiting(s: &ScreenSession) {
    *s.last_wanted.lock().unwrap() = None;
    let mut extra = Vec::new();
    {
        let mut m = s.metal.0.lock().unwrap();
        let _ = m.mailbox.clear_pending();
        extra.extend(m.gpu_slots.drain_all());
    }
    {
        let mut f = s.frames.lock().unwrap();
        // The reader is already gone. Its slots cannot be released to a new one.
        f.ring.reset_for_new_generation();
        for old in f.slots.drain(..) {
            if !old.is_null() {
                unsafe { CFRelease(old) };
            }
        }
        f.showing = false;
        f.picture_size = None;
        s.fast_input.set_picture_size(None);
    }
    for r in extra {
        s.release_slot(r.generation, r.slot);
    }
    unsafe {
        gh_screen_presenter_clear_slots(s.ui);
        gh_screen_presenter_clear(s.ui);
    }
    s.close_sub();
    s.reset_sync();
    s.refresh_ui();
}

pub unsafe extern "C" fn cb_on_gone(ctx: *mut c_void) {
    let Some(s) = (unsafe { ref_session(ctx) }) else { return };
    if s.stopping.load(Ordering::Acquire) {
        return;
    }
    clear_to_waiting(s);
    let me = unsafe {
        let a = Arc::from_raw(s as *const ScreenSession);
        let c = Arc::clone(&a);
        std::mem::forget(a);
        c
    };
    unsafe { gh_screen_dispatch_after_secs(1.0, Some(cb_retry_attach), Arc::into_raw(me) as *mut c_void) };
}

pub unsafe extern "C" fn cb_on_refused(ctx: *mut c_void, reason: *const c_char) {
    let Some(s) = (unsafe { ref_session(ctx) }) else { return };
    if s.stopping.load(Ordering::Acquire) {
        return;
    }
    let text =
        if !reason.is_null() { unsafe { CStr::from_ptr(reason) }.to_str().unwrap_or("").trim() } else { "" };
    let msg = if !text.is_empty() && !text.contains("already has") {
        text.to_string()
    } else {
        "Four programs are already showing this machine's screen.".to_string()
    };
    *s.refused_reason.lock().unwrap() = Some(msg);
    clear_to_waiting(s);
    let me = unsafe {
        let a = Arc::from_raw(s as *const ScreenSession);
        let c = Arc::clone(&a);
        std::mem::forget(a);
        c
    };
    unsafe { gh_screen_dispatch_after_secs(5.0, Some(cb_retry_attach), Arc::into_raw(me) as *mut c_void) };
}

pub unsafe extern "C" fn cb_on_cursor_glyph(
    ctx: *mut c_void,
    w: u32,
    h: u32,
    hx: u32,
    hy: u32,
    pixels: *const u8,
    bytes: u32,
) {
    let Some(s) = (unsafe { ref_session(ctx) }) else { return };
    if pixels.is_null() || bytes == 0 {
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts(pixels, bytes as usize) };
    let glyph = GuestCursorGlyph {
        width: w as i32,
        height: h as i32,
        hot_x: hx as i32,
        hot_y: hy as i32,
        bgra: slice.to_vec(),
    }
    .legible();
    unsafe {
        gh_screen_presenter_set_cursor_glyph(
            s.ui,
            glyph.width as u32,
            glyph.height as u32,
            glyph.hot_x as u32,
            glyph.hot_y as u32,
            glyph.bgra.as_ptr(),
            glyph.bgra.len(),
        )
    };
    let (showing, pic) = {
        let f = s.frames.lock().unwrap();
        (f.showing, f.picture_size)
    };
    let redraw = {
        let mut inp = s.input.lock().unwrap();
        inp.cursor_glyph = Some(glyph);
        inp.update_cursor(s.ui, showing, pic);
        showing && inp.metal_cursor_active && inp.cursor_shown
    };
    if redraw {
        s.request_cursor_redraw();
    }
}

pub unsafe extern "C" fn cb_on_cursor_state(ctx: *mut c_void, x: i32, y: i32, shown: bool) {
    let Some(s) = (unsafe { ref_session(ctx) }) else { return };
    unsafe { gh_screen_presenter_set_cursor_state(s.ui, x, y, shown) };
    let (showing, pic) = {
        let f = s.frames.lock().unwrap();
        (f.showing, f.picture_size)
    };
    let redraw = {
        let mut inp = s.input.lock().unwrap();
        inp.cursor_shown = shown;
        inp.update_cursor(s.ui, showing, pic);
        showing && inp.metal_cursor_active
    };
    if redraw {
        s.request_cursor_redraw();
    }
}

// A held guest cannot take input. The window and its Continue button stay responsive.
unsafe fn input_session(ctx: *mut c_void) -> Option<Arc<ScreenSession>> {
    unsafe { weak_session(ctx) }.filter(|s| s.status.lock().unwrap().state != "paused")
}

pub unsafe extern "C" fn cb_mouse_move(
    ctx: *mut c_void,
    x: c_double,
    y: c_double,
    vw: c_double,
    vh: c_double,
) {
    let Some(s) = (unsafe { input_session(ctx) }) else { return };
    let (showing, pic) = {
        let f = s.frames.lock().unwrap();
        (f.showing, f.picture_size)
    };
    let mut inp = s.input.lock().unwrap();
    inp.last_pointer_xy = (x, y);
    inp.update_cursor(s.ui, showing, pic);
    if !inp.pointer_taken
        && !s.fast_input.tap_recently_handled_abs()
        && let Some((pw, ph)) = pic
        && let Some(conn) = inp.conn.as_mut()
        && let Some((px, py)) = conn.pointer(x, y, vw, vh, pw, ph)
    {
        s.fast_input.record_appkit_abs(px, py);
    }
}

pub unsafe extern "C" fn cb_mouse_move_fast(
    ctx: *mut c_void,
    x: c_double,
    y: c_double,
    vw: c_double,
    vh: c_double,
) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        s.fast_input.send_abs_fast(x, y, vw, vh);
    }
}

pub unsafe extern "C" fn cb_mouse_button(ctx: *mut c_void, btn: c_int, down: bool) {
    if let Some(s) = unsafe { input_session(ctx) } {
        s.input.lock().unwrap().on_button(btn, down);
    }
}

pub unsafe extern "C" fn cb_mouse_motion(ctx: *mut c_void, dx: c_double, dy: c_double) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        s.fast_input.send_motion(dx, dy);
    }
}

pub unsafe extern "C" fn cb_scroll(
    ctx: *mut c_void,
    dx: c_double,
    dy: c_double,
    precise: bool,
    gesture: u32,
) {
    if let Some(s) = unsafe { input_session(ctx) } {
        s.input.lock().unwrap().on_scroll(dx, dy, precise, gesture);
    }
}

pub unsafe extern "C" fn cb_key(ctx: *mut c_void, code: u16, down: bool, is_repeat: bool) {
    if let Some(s) = unsafe { input_session(ctx) } {
        s.input.lock().unwrap().on_key(code, down, is_repeat);
    }
}

pub unsafe extern "C" fn cb_flags_changed(ctx: *mut c_void, code: u16, flags: u64) {
    if let Some(s) = unsafe { input_session(ctx) } {
        let was_taken = {
            let mut inp = s.input.lock().unwrap();
            let before = inp.pointer_taken;
            inp.on_flags_changed(s.ui, code, flags);
            s.fast_input.set_pointer_taken(inp.pointer_taken);
            before && !inp.pointer_taken
        };
        if was_taken {
            s.sync_metal_cursor();
        }
    }
}

pub unsafe extern "C" fn cb_key_equivalent(
    ctx: *mut c_void,
    code: u16,
    flags: u64,
    key: *const c_char,
) -> bool {
    let Some(s) = (unsafe { input_session(ctx) }) else { return false };
    let k = if key.is_null() { "" } else { unsafe { CStr::from_ptr(key) }.to_str().unwrap_or("") };
    s.input.lock().unwrap().on_key_equivalent(code, flags, k)
}

pub unsafe extern "C" fn cb_capture_keyboard(ctx: *mut c_void) {
    if let Some(s) = unsafe { input_session(ctx) } {
        s.input.lock().unwrap().handle_capture(s.ui);
    }
}

pub unsafe extern "C" fn cb_release_keyboard(ctx: *mut c_void, resigning: bool) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        let was_taken = {
            let mut inp = s.input.lock().unwrap();
            let before = inp.pointer_taken;
            inp.handle_release(s.ui, resigning);
            s.fast_input.set_pointer_taken(inp.pointer_taken);
            before && !inp.pointer_taken
        };
        if was_taken {
            s.sync_metal_cursor();
        }
    }
}

pub unsafe extern "C" fn cb_toggle_pointer(ctx: *mut c_void) {
    let Some(s) = (unsafe { input_session(ctx) }) else { return };
    {
        let mut inp = s.input.lock().unwrap();
        if inp.pointer_taken {
            inp.give_pointer_back(s.ui);
            s.fast_input.set_pointer_taken(false);
        } else if let Some(note) = inp.take_pointer(s.ui) {
            s.fast_input.set_pointer_taken(inp.pointer_taken);
            unsafe { gh_screen_ui_set_pointer_note(s.ui, cstr(&note).as_ptr()) };
            inp.note_seq += 1;
            let seq = inp.note_seq;
            let clone = Arc::clone(&s);
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(5));
                let inp = clone.input.lock().unwrap();
                if inp.note_seq == seq {
                    unsafe { gh_screen_ui_set_pointer_note(clone.ui, std::ptr::null()) };
                }
            });
        }
        inp.sync_toolbar(s.ui, s.status.lock().unwrap().state == "running", s.machine.sound);
    }
    s.sync_metal_cursor();
}

pub unsafe extern "C" fn cb_pointer_inside(ctx: *mut c_void, inside: bool, x: c_double, y: c_double) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    let (showing, pic) = {
        let f = s.frames.lock().unwrap();
        (f.showing, f.picture_size)
    };
    let mut inp = s.input.lock().unwrap();
    if inp.apps_active {
        inp.apps_cursor_inside = inside;
        if inside && x.is_finite() && x > 0.0 {
            inp.apps_cursor_scale = x;
        }
    } else {
        inp.pointer_inside = inside;
        inp.last_pointer_xy = (x, y);
    }
    inp.update_cursor(s.ui, showing, pic);
}

pub unsafe extern "C" fn cb_live_resize(ctx: *mut c_void, resizing: bool) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    let (showing, pic) = {
        let f = s.frames.lock().unwrap();
        (f.showing, f.picture_size)
    };
    let mut inp = s.input.lock().unwrap();
    inp.live_resizing = resizing;
    inp.update_cursor(s.ui, showing, pic);
}

pub unsafe extern "C" fn cb_fullscreen_changed(ctx: *mut c_void, fullscreen: bool) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    s.fullscreen.store(fullscreen, Ordering::Release);
    s.sync_metal_cursor();
}

pub unsafe extern "C" fn cb_window_key_changed(ctx: *mut c_void, is_key: bool) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    let (showing, pic) = {
        let f = s.frames.lock().unwrap();
        (f.showing, f.picture_size)
    };
    let mut inp = s.input.lock().unwrap();
    inp.key_window = is_key;
    if !is_key {
        inp.transfers.cancel();
    }
    inp.sync_clipboard(s.ui, &s.machine.folder, s.machine.clipboard.as_deref());
    inp.update_cursor(s.ui, showing, pic);
}

pub unsafe extern "C" fn cb_size_settled(
    ctx: *mut c_void,
    w: c_double,
    h: c_double,
    hz: c_int,
    scale: c_double,
) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        send_settled_or_fixed(&s, w, h, hz, scale);
    }
}

pub unsafe extern "C" fn cb_send_clipboard(ctx: *mut c_void) {
    let Some(s) = (unsafe { input_session(ctx) }) else { return };
    let mut input = s.input.lock().unwrap();
    if !input.transfers.can_start(input.key_window) {
        return;
    }
    let Some(bridge) = input.shared_clipboard(&s.machine.folder, s.machine.clipboard.as_deref()) else {
        input.transfers.note(s.ui, "Enable Clipboard in Sharing for this machine");
        return;
    };
    match bridge.send_mac(s.ui) {
        Ok(Some(job)) => input.transfers.start(s.ui, job),
        Ok(None) => {}
        Err(msg) => input.transfers.note(s.ui, &msg),
    }
}

pub(crate) fn osmose_drop_uses_desktop(
    apps: bool,
    copy: bool,
    cells: &[guesthouse_window_cells_core::Cell],
    explorers: &HashSet<String>,
) -> bool {
    if !apps || copy {
        return false;
    }
    cells.iter().find(|c| c.focus).is_some_and(|c| !explorers.contains(&c.id))
}

pub unsafe extern "C" fn cb_drop_files(ctx: *mut c_void, paths_json: *const c_char) {
    let Some(s) = (unsafe { input_session(ctx) }) else { return };
    if paths_json.is_null() {
        return;
    }
    let Ok(raw) = unsafe { CStr::from_ptr(paths_json) }.to_str() else { return };
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Selection {
        Drop(Vec<PathBuf>),
        Copy { clipboard: Vec<PathBuf>, change: i64 },
    }
    let Ok(selection) = serde_json::from_str::<Selection>(raw) else { return };
    let (paths, copy) = match selection {
        Selection::Drop(paths) => (paths, None),
        Selection::Copy { clipboard, change } => (clipboard, Some(change)),
    };
    let (to_desktop, drop_target) = {
        let apps = s.apps.load(Ordering::Acquire);
        let model = s.cells.lock().unwrap();
        let explorers = s.explorer_cells.lock().unwrap();
        let to_desktop = osmose_drop_uses_desktop(apps, copy.is_some(), model.cells(), &explorers);
        let target = if apps && copy.is_none() {
            model.cells().iter().find(|c| c.focus).map(|c| (c.id.clone(), c.pid))
        } else {
            None
        };
        (to_desktop, target)
    };
    let mut input = s.input.lock().unwrap();
    if !input.transfers.can_start(input.key_window) {
        return;
    }
    let settings = PathBuf::from(&s.machine.folder).join(guesthouse_core::store::MACHINE_FILE);
    let policy = guesthouse_core::clipboard::policy(&settings);
    if !policy.sends(if copy.is_some() {
        guesthouse_core::clipboard::FILES
    } else {
        guesthouse_core::clipboard::DROP
    }) {
        input.transfers.note(s.ui, "File sharing in this direction is off");
        return;
    }
    let windows = input.machine_kind == "windows";
    let bridge = input.shared_clipboard(&s.machine.folder, s.machine.clipboard.as_deref());
    let session_weak = Arc::downgrade(&s);
    let same_target = move || {
        let Some((ref want_id, want_pid)) = drop_target else {
            return true;
        };
        let Some(s) = session_weak.upgrade() else {
            return false;
        };
        if !s.apps.load(Ordering::Acquire) {
            return false;
        }
        let model = s.cells.lock().unwrap();
        model.cells().iter().find(|c| c.focus).is_some_and(|c| c.id == *want_id && c.pid == want_pid)
    };
    let job = match bridge {
        Some(b) if windows && b.negotiating() => {
            Err("Clipboard is connecting. Drop the files again when ready.".into())
        }
        Some(b) if copy.is_some() || b.supports_drop() => b.prepare(paths, copy, to_desktop, same_target),
        _ if copy.is_some() => Err("Clipboard sharing unavailable".into()),
        _ => {
            let sock = s.machine.guest_agent.as_deref().map(PathBuf::from);
            Ok(crate::pasteboard::Job::desktop(move |cancelled| {
                let path = sock.ok_or("Guest file transfer is unavailable")?;
                let report = guesthouse_core::guest_files::send_files_while(&path, &paths, || {
                    !cancelled() && guesthouse_core::clipboard::policy(&settings) == policy
                })?;
                Ok(drop_summary(&report.sent, report.bytes))
            }))
        }
    };
    match job {
        Ok(job) => input.transfers.start(s.ui, job),
        Err(msg) => input.transfers.note(s.ui, &msg),
    }
}

pub unsafe extern "C" fn cb_detach_layer(ctx: *mut c_void) {
    let Some(s) = (unsafe { ref_session(ctx) }) else { return };
    s.detach_layer(&mut s.frames.lock().unwrap());
}

pub unsafe extern "C" fn cb_recheck_layer(ctx: *mut c_void) {
    let s = unsafe { Arc::from_raw(ctx as *const ScreenSession) };
    let mut f = s.frames.lock().unwrap();
    f.recheck_pending = false;
    s.reap_layer(&mut f);
    drop(f);
    s.finish_upgrade();
}

pub unsafe extern "C" fn cb_release_leaving(ctx: *mut c_void) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    let rel = s.frames.lock().unwrap().ring.release_leaving();
    if let Some(r) = rel {
        s.release_slot(r.generation, r.slot);
    }
}

pub unsafe extern "C" fn cb_send_keys_index(ctx: *mut c_void, idx: c_int) {
    if let Some(s) = unsafe { input_session(ctx) } {
        s.input.lock().unwrap().on_send_keys_index(idx);
    }
}

pub unsafe extern "C" fn cb_continue_machine(ctx: *mut c_void) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        ask_power(s, "continue");
    }
}

pub unsafe extern "C" fn cb_shut_down(ctx: *mut c_void) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    ask_power(s, "shutdown");
}

fn ask_power(s: Arc<ScreenSession>, op: &'static str) {
    let id = s.machine.id.clone();
    thread::spawn(move || {
        let reply = s.agent.ask(serde_json::json!({ "op": op, "machine": id }), Duration::from_secs(5));
        if let Some(err) = reply.get("error").and_then(serde_json::Value::as_str) {
            unsafe { gh_screen_ui_alert(s.ui, cstr("Could Not Do That").as_ptr(), cstr(err).as_ptr()) };
        }
    });
}

pub unsafe extern "C" fn cb_resources_visible(ctx: *mut c_void, visible: bool) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        s.resources.lock().unwrap().set_visible(visible);
    }
}

pub unsafe extern "C" fn cb_toggle_stats(ctx: *mut c_void) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    let suite = ScreenPrefs::shared_suite().map(cstr);
    let sp = suite.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let key = cstr(ScreenPrefs::SHOW_STATISTICS_KEY);
    let next = !unsafe { gh_screen_prefs_bool(sp, key.as_ptr(), false) };
    unsafe { gh_screen_prefs_set_bool(sp, key.as_ptr(), next) };
    s.on_second_tick();
    s.refresh_ui();
}

pub unsafe extern "C" fn cb_start_machine(ctx: *mut c_void) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    let id = s.machine.id.clone();
    thread::spawn(move || {
        if let Some(err) = open_main_app_or_start(&s.agent, &id) {
            unsafe { gh_screen_ui_alert(s.ui, cstr("Could Not Do That").as_ptr(), cstr(&err).as_ptr()) };
        }
    });
}

pub unsafe extern "C" fn cb_report_problem(ctx: *mut c_void) {
    let Some(s) = (unsafe { weak_session(ctx) }) else { return };
    let _ = open_main_app_or_start(&s.agent, &s.machine.id);
}

pub unsafe extern "C" fn cb_capture_device(ctx: *mut c_void, camera: bool) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        s.media.toggle_capture(camera, s.ui);
    }
}

pub unsafe extern "C" fn cb_volume_panel(ctx: *mut c_void, visible: bool) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        s.media.panel(visible);
    }
}

pub unsafe extern "C" fn cb_output_gain(ctx: *mut c_void, level: c_int, muted: bool) {
    if let Some(s) = unsafe { weak_session(ctx) }
        && let Ok(gain) = u8::try_from(level)
    {
        s.media.set_gain(gain, muted);
    }
}

pub unsafe extern "C" fn cb_output_retry(ctx: *mut c_void) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        s.media.panel(true);
    }
}

pub unsafe extern "C" fn cb_will_terminate(ctx: *mut c_void) {
    if let Some(s) = unsafe { weak_session(ctx) } {
        s.shutdown();
        unsafe { gh_screen_ui_destroy(s.ui) };
    }
}

#[cfg(test)]
mod tests;
