// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! C FFI bindings to `rmframes` and the Cocoa/Metal Objective-C shim.

use libc::{c_char, c_double, c_int, c_void};
use std::ffi::{CStr, CString};

pub type IOSurfaceRef = *mut c_void;
pub type RmfSubPtr = *mut c_void;
pub type DispatchQueueT = *mut c_void;
pub type GHScreenUIPtr = *mut c_void;

pub const RMF_HELLO_GPU_SYNC: u32 = 1 << 0;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MachMsgHeader {
    pub bits: u32,
    pub size: u32,
    pub remote_port: u32,
    pub local_port: u32,
    pub voucher_port: u32,
    pub id: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RmfFrameMsg {
    pub header: MachMsgHeader,
    pub generation: u32,
    pub slot: u32,
    pub width: u32,
    pub height: u32,
    pub sequence: u64,
    pub host_time: u64,
    pub signal_value: u64,
}

#[repr(C)]
pub struct GHScreenPresented {
    pub stream: u64,
    pub sequence: u64,
    pub notify: unsafe extern "C" fn(*mut c_void, u64, u64, u64, c_double),
}

#[repr(C)]
pub struct RmfSubCallbacks {
    pub ctx: *mut c_void,
    pub on_slots: Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, *const IOSurfaceRef)>,
    pub on_frame: Option<unsafe extern "C" fn(*mut c_void, *const RmfFrameMsg)>,
    pub on_gone: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_refused: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
}

#[repr(C)]
pub struct RmfCursorCallbacks {
    pub ctx: *mut c_void,
    pub on_cursor_glyph: Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, *const u8, u32)>,
    pub on_cursor_state: Option<unsafe extern "C" fn(*mut c_void, i32, i32, bool)>,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GHDirectDisplayState {
    pub fullscreen: bool,
    pub metal_active: bool,
    pub opaque: bool,
    pub edr_active: bool,
    pub scale_1to1: bool,
    pub visible_overlays: u32,
    pub drawables: u32,
    pub vsync: bool,
    pub metal_cursor: bool,
    pub ready: bool,
    pub edr_headroom: f32,
    pub edr_potential: f32,
}

impl Default for GHDirectDisplayState {
    fn default() -> Self {
        Self {
            fullscreen: false,
            metal_active: false,
            opaque: false,
            edr_active: false,
            scale_1to1: false,
            visible_overlays: 0,
            drawables: 0,
            vsync: false,
            metal_cursor: false,
            ready: false,
            edr_headroom: 1.0,
            edr_potential: 1.0,
        }
    }
}

#[repr(C)]
pub struct GHScreenCallbacks {
    pub ctx: *mut c_void,
    pub on_mouse_move: Option<unsafe extern "C" fn(*mut c_void, c_double, c_double, c_double, c_double)>,
    pub on_mouse_move_fast: Option<unsafe extern "C" fn(*mut c_void, c_double, c_double, c_double, c_double)>,
    pub on_mouse_button: Option<unsafe extern "C" fn(*mut c_void, c_int, bool)>,
    pub on_mouse_motion: Option<unsafe extern "C" fn(*mut c_void, c_double, c_double)>,
    pub on_scroll: Option<unsafe extern "C" fn(*mut c_void, c_double, c_double, bool, u32)>,
    pub on_key: Option<unsafe extern "C" fn(*mut c_void, u16, bool, bool)>,
    pub on_flags_changed: Option<unsafe extern "C" fn(*mut c_void, u16, u64)>,
    pub on_key_equivalent: Option<unsafe extern "C" fn(*mut c_void, u16, u64, *const c_char) -> bool>,
    pub on_capture_keyboard: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_release_keyboard: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub on_toggle_pointer: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_pointer_inside: Option<unsafe extern "C" fn(*mut c_void, bool, c_double, c_double)>,
    pub on_live_resize: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub on_fullscreen_changed: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub on_window_key_changed: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub on_size_settled: Option<unsafe extern "C" fn(*mut c_void, c_double, c_double, c_int, c_double)>,
    pub on_drop_files: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
    pub on_send_clipboard: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_visible: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub on_release_leaving: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_send_keys_index: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
    pub on_shut_down: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_resources_visible: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub on_toggle_stats: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_start_machine: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_continue_machine: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_report_problem: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_open_preferences: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_capture_device: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub on_volume_panel: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub on_output_gain: Option<unsafe extern "C" fn(*mut c_void, c_int, bool)>,
    pub on_output_retry: Option<unsafe extern "C" fn(*mut c_void)>,
    pub on_will_terminate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub app_pins: Option<unsafe extern "C" fn(*const c_char) -> *mut c_char>,
    pub on_app_targets: Option<unsafe extern "C" fn(*mut c_void, bool)>,
}

unsafe extern "C" {
    pub fn CFRetain(cf: *const c_void) -> *const c_void;
    pub fn CFRelease(cf: *const c_void);
    pub fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> DispatchQueueT;
    pub fn IOSurfaceGetID(surface: IOSurfaceRef) -> u32;
    pub fn IOSurfaceIsInUse(surface: IOSurfaceRef) -> bool;
    pub fn dispatch_time(when: u64, delta: i64) -> u64;
    pub fn dispatch_after_f(
        when: u64,
        queue: DispatchQueueT,
        ctx: *mut c_void,
        f: unsafe extern "C" fn(*mut c_void),
    );
    pub fn dispatch_async_f(queue: DispatchQueueT, ctx: *mut c_void, f: unsafe extern "C" fn(*mut c_void));
    pub fn dispatch_sync_f(queue: DispatchQueueT, ctx: *mut c_void, f: unsafe extern "C" fn(*mut c_void));
    pub fn dispatch_release(object: *mut c_void);
    pub fn mach_absolute_time() -> u64;

    pub fn rmf_sub_open_cursor(
        service: *const c_char,
        queue: DispatchQueueT,
        callbacks: RmfSubCallbacks,
        cursor_callbacks: RmfCursorCallbacks,
        hello_flags: u32,
        err: *mut c_char,
        err_len: usize,
    ) -> RmfSubPtr;
    pub fn rmf_sub_release(sub: RmfSubPtr, generation: u32, slot: u32);
    pub fn rmf_sub_close(sub: RmfSubPtr);

    pub fn gh_screen_app_run(
        quit_after_secs: c_double,
        on_ready: Option<unsafe extern "C" fn(*mut c_void)>,
        ctx: *mut c_void,
    );
    pub fn gh_screen_app_terminate();

    pub fn gh_screen_ui_create(
        title: *const c_char,
        subtitle: *const c_char,
        defaults_suite: *const c_char,
        cb: GHScreenCallbacks,
        hidden: bool,
    ) -> GHScreenUIPtr;
    pub fn gh_screen_ui_destroy(ui: GHScreenUIPtr);
    pub fn gh_screen_ui_set_media_state(
        ui: GHScreenUIPtr,
        camera: bool,
        enabled: bool,
        pending: bool,
        notice: *const c_char,
    );
    pub fn gh_screen_ui_set_volume(ui: GHScreenUIPtr, level: c_int, muted: bool, notice: *const c_char);
    pub fn gh_screen_ui_set_title_subtitle(ui: GHScreenUIPtr, title: *const c_char, subtitle: *const c_char);
    pub fn gh_screen_ui_set_empty(
        ui: GHScreenUIPtr,
        show_empty: bool,
        msg: *const c_char,
        action_kind: c_int,
        action_enabled: bool,
    );
    pub fn gh_screen_ui_set_capture_badge(
        ui: GHScreenUIPtr,
        captured: bool,
        pointer_taken: bool,
        system_name: *const c_char,
    );
    pub fn gh_screen_ui_set_pointer_note(ui: GHScreenUIPtr, note_or_null: *const c_char);
    pub fn gh_screen_ui_set_viewer_pill(ui: GHScreenUIPtr, text_or_null: *const c_char);
    pub fn gh_screen_ui_set_stats(ui: GHScreenUIPtr, visible: bool, text_or_empty: *const c_char);
    pub fn gh_screen_ui_set_resource_readings(
        ui: GHScreenUIPtr,
        mac_gpu: *const c_char,
        guest_gpu: *const c_char,
        mac_cpu: *const c_char,
        guest_cpu: *const c_char,
        mac_ram: *const c_char,
        guest_ram: *const c_char,
        fps: c_int,
    );
    pub fn gh_screen_ui_set_toolbar_state(
        ui: GHScreenUIPtr,
        has_input: bool,
        pointer_taken: bool,
        running: bool,
        stats_on: bool,
        sound: bool,
    );
    pub fn gh_screen_ui_set_send_keys(ui: GHScreenUIPtr, titles_tsv: *const c_char);
    pub fn gh_screen_ui_query_view_metrics(
        ui: GHScreenUIPtr,
        width: *mut c_double,
        height: *mut c_double,
        refresh_hz: *mut c_int,
        scale: *mut c_double,
    );
    pub fn gh_screen_ui_enter_fullscreen(ui: GHScreenUIPtr, monitor_name: *const c_char);
    pub fn gh_screen_ui_alert(ui: GHScreenUIPtr, title: *const c_char, message: *const c_char);
    pub fn gh_screen_ui_capture_pointer(ui: GHScreenUIPtr, take: bool);
    pub fn gh_screen_ui_set_cursor(
        ui: GHScreenUIPtr,
        appearance: c_int,
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        point_scale: c_double,
        bgra_or_null: *const u8,
        bgra_len: usize,
    );
    pub fn gh_screen_ui_make_first_responder(ui: GHScreenUIPtr, capture: bool);
    pub fn gh_screen_ui_direct_display_state(
        ui: GHScreenUIPtr,
        pic_w: u32,
        pic_h: u32,
        out: *mut GHDirectDisplayState,
    );
    pub fn gh_screen_presenter_set_metal_cursor(ui: GHScreenUIPtr, enabled: bool);
    pub fn gh_screen_presenter_set_cursor_glyph(
        ui: GHScreenUIPtr,
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        bgra: *const u8,
        len: usize,
    );
    pub fn gh_screen_presenter_set_cursor_state(ui: GHScreenUIPtr, x: i32, y: i32, shown: bool);

    pub fn gh_screen_detect_surface_format(surface: IOSurfaceRef) -> c_int;
    pub fn gh_screen_presenter_set_shared_event(
        ui: GHScreenUIPtr,
        retained_shared_event: *mut c_void,
    ) -> bool;
    pub fn gh_screen_presenter_update_slots(
        ui: GHScreenUIPtr,
        generation: u32,
        width: u32,
        height: u32,
        count: u32,
        surfaces: *const IOSurfaceRef,
    ) -> c_int;
    pub fn gh_screen_presenter_clear_slots(ui: GHScreenUIPtr);
    pub fn gh_screen_presenter_clear(ui: GHScreenUIPtr);
    pub fn gh_screen_presenter_present_layer(ui: GHScreenUIPtr, surface: IOSurfaceRef, format: c_int)
    -> bool;
    pub fn gh_screen_presenter_present_metal(
        ui: GHScreenUIPtr,
        generation: u32,
        slot: u32,
        wait_value: u64,
        missing_event: *mut bool,
        host_time: u64,
        on_completed: Option<unsafe extern "C" fn(*mut c_void, u32, u32)>,
        on_presented: *const GHScreenPresented,
        cb_ctx: *mut c_void,
    ) -> bool;

    pub fn gh_screen_xpc_open(
        on_line: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
        on_close: Option<unsafe extern "C" fn(*mut c_void)>,
        ctx: *mut c_void,
    ) -> *mut c_void;
    pub fn gh_screen_xpc_send(xpc: *mut c_void, line: *const c_char);
    pub fn gh_screen_xpc_fetch_sync_event(
        xpc: *mut c_void,
        service: *const c_char,
        cb: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
        ctx: *mut c_void,
    );
    pub fn gh_screen_xpc_close(xpc: *mut c_void);

    pub fn gh_screen_is_signed_build() -> bool;
    pub fn gh_screen_activate_pid(pid: i32, bundle_id: *const c_char) -> bool;
    pub fn gh_screen_open_main_app(app_bundle_path: *const c_char) -> bool;
    pub fn gh_screen_dispatch_main_async(f: Option<unsafe extern "C" fn(*mut c_void)>, ctx: *mut c_void);
    pub fn gh_screen_dispatch_after_secs(
        secs: c_double,
        f: Option<unsafe extern "C" fn(*mut c_void)>,
        ctx: *mut c_void,
    );

    pub fn gh_screen_prefs_bool(suite_or_null: *const c_char, key: *const c_char, fallback: bool) -> bool;
    pub fn gh_screen_prefs_set_bool(suite_or_null: *const c_char, key: *const c_char, value: bool);
    pub fn gh_screen_prefs_int(suite_or_null: *const c_char, key: *const c_char, fallback: c_int) -> c_int;
    pub fn gh_screen_prefs_string(
        suite_or_null: *const c_char,
        key: *const c_char,
        fallback: *const c_char,
    ) -> *mut c_char;

    pub fn gh_screen_pasteboard_change_count() -> i64;
    pub fn gh_screen_board_formats() -> u32;
    pub fn gh_screen_read_item(
        rich: bool,
        images: bool,
        image_only: bool,
        kind: *mut c_int,
        len: *mut usize,
    ) -> *mut u8;
    pub fn gh_screen_put_item(kind: c_int, bytes: *const u8, len: usize) -> bool;
    pub fn gh_screen_confirm_files(ui: GHScreenUIPtr, change: i64);
    pub fn gh_screen_drag_id(ui: GHScreenUIPtr) -> u64;
    pub fn gh_screen_drag_outside(ui: GHScreenUIPtr, drag: u64) -> bool;
    pub fn gh_screen_receive_files(ui: GHScreenUIPtr, json: *const c_char, drag: u64) -> bool;
    #[cfg(test)]
    pub fn gh_screen_test_pasteboard() -> c_int;
    #[cfg(test)]
    pub fn gh_screen_test_fast_input() -> c_int;
    pub fn gh_screen_pasteboard_set_string(text: *const c_char) -> bool;

    pub fn guesthouse_agent_socket_path() -> *mut c_char;
    pub fn guesthouse_connection_open(path: *const c_char) -> *mut c_void;
    pub fn guesthouse_connection_send(conn: *mut c_void, line: *const c_char) -> bool;
    pub fn guesthouse_connection_receive(
        conn: *mut c_void,
        timeout_ms: i32,
        hung_up: *mut bool,
    ) -> *mut c_char;
    pub fn guesthouse_connection_close(conn: *mut c_void);
    pub fn guesthouse_string_free(text: *mut c_char);
}

pub fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new(s.replace('\0', "")).expect("sanitized"))
}

pub unsafe fn take_libc_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let out = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { libc::free(ptr.cast()) };
    Some(out)
}

pub unsafe fn take_core_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let out = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { guesthouse_string_free(ptr) };
    Some(out)
}
